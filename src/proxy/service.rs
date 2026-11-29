//! The proxy service as the rest of the browser sees it.
//!
//! Owns the router, the gateways (one per network context that needs one),
//! the network runtime and the supervisor that drives scheduled rotation and
//! re-checks proxies that went down. Nothing here runs unless a proxy
//! feature is in use: in direct mode no thread is started and the engine
//! talks to the network itself.

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, RwLock, Weak},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tokio::{sync::mpsc, task::JoinHandle};

use super::{
    config::{ProxyEngine, ProxyMode, RotationSettings},
    gateway::{self, Gateway, GatewayOptions, PeerCheck},
    model::{security_notes, CheckResult, CheckStatus, ProxyProfile},
    router::{self, Decision, Router, RouterEvent, Scope, SwitchReason, Via, Why},
    rules::{self, SiteRule},
    store::{self, Unusable},
    tester,
    upstream::{TlsSettings, Upstream},
};
use crate::{
    security::SecretVault,
    settings::Settings,
    storage::Db,
    tabs::{Tab, DEFAULT_CONTEXT},
    webview::args::NetworkMode,
};

/// Notifications from the proxy machinery to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum ProxyEvent {
    /// The proxy used for the default route changed by itself (rotation,
    /// failover, recovery).
    RouteChanged {
        reason: String,
        from: Option<String>,
        to: Option<String>,
    },
    /// No usable proxy is left: traffic is blocked, or direct if `direct`.
    Down { name: String, direct: bool },
    /// A proxy check finished.
    Checked {
        proxy_id: i64,
        result: Box<CheckResult>,
    },
    /// Health or routing changed; indicators should refresh.
    Changed,
}

pub type Notifier = Arc<dyn Fn(ProxyEvent) + Send + Sync>;

/// How a host is reached, for display.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RouteSummary {
    pub label: String,
    pub via_proxy: bool,
    /// Why the last connection to the host failed in the gateway, if it did.
    pub last_error: Option<String>,
}

/// Everything loaded from the database, ready to be applied on the UI
/// thread.
pub struct ProxyData {
    profiles: Vec<ProxyProfile>,
    upstreams: HashMap<i64, Arc<Upstream>>,
    unusable: HashSet<i64>,
    rules: Vec<SiteRule>,
}

/// Reads proxies and rules. Runs on the database thread.
pub fn load(
    conn: &rusqlite::Connection,
    vault: &dyn SecretVault,
) -> crate::storage::Result<ProxyData> {
    let mut data = ProxyData {
        profiles: Vec::new(),
        upstreams: HashMap::new(),
        unusable: HashSet::new(),
        rules: store::list_rules(conn)?,
    };
    for (profile, usable) in store::upstreams(conn, vault)? {
        match usable {
            Ok(upstream) => {
                data.upstreams.insert(profile.id, Arc::new(upstream));
            }
            Err(Unusable::SecretUnavailable) => {
                data.unusable.insert(profile.id);
            }
        }
        data.profiles.push(profile);
    }
    Ok(data)
}

/// Loopback port where nothing listens. Used as the proxy address when a
/// gateway is required but could not be started: the engine then fails every
/// connection instead of going direct.
const BLACKHOLE_PORT: u16 = 9;

/// Time allowed for one proxy check.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(15);
/// Proxy checks running at the same time.
const PARALLEL_CHECKS: usize = 8;

struct Shared {
    router: Arc<Router>,
    tls: TlsSettings,
    db: Mutex<Option<Db>>,
    notifier: RwLock<Option<Notifier>>,
    rotation: RwLock<(ProxyMode, RotationSettings)>,
    check_url: RwLock<String>,
    names: RwLock<HashMap<i64, String>>,
    upstreams: RwLock<HashMap<i64, Arc<Upstream>>>,
    /// Name of the proxy that most recently went down.
    last_down: Mutex<Option<String>>,
    checks: tokio::sync::Semaphore,
    /// Proxies to verify right away (a failover just moved onto them).
    verify: Mutex<Option<mpsc::UnboundedSender<i64>>>,
}

impl Shared {
    fn notify(&self, event: ProxyEvent) {
        let notifier = self.notifier.read().ok().and_then(|slot| slot.clone());
        if let Some(notifier) = notifier {
            notifier(event);
        }
    }

    fn name(&self, id: Option<i64>) -> Option<String> {
        let names = self.names.read().ok()?;
        id.and_then(|id| names.get(&id).cloned())
    }

    /// Checks one proxy, records the result everywhere it matters and
    /// reports it.
    async fn check_proxy(self: Arc<Self>, id: i64) {
        let upstream = self
            .upstreams
            .read()
            .ok()
            .and_then(|upstreams| upstreams.get(&id).cloned());
        let url = self
            .check_url
            .read()
            .map(|url| url.clone())
            .unwrap_or_default();
        let result = match upstream {
            Some(upstream) => {
                let _permit = self.checks.acquire().await;
                tester::check(Some(&upstream), &url, &self.tls, CHECK_TIMEOUT).await
            }
            None => CheckResult::failed(
                CheckStatus::SecretUnavailable,
                "the stored password cannot be read on this device; enter it again",
                0,
            ),
        };
        self.router
            .mark_checked(id, result.ok, result.error.as_deref().unwrap_or(""));
        let db = self.db.lock().ok().and_then(|db| db.clone());
        if let Some(db) = db {
            let stored = result.clone();
            db.execute("store proxy check", move |conn| {
                store::record_check(conn, id, &stored)
            });
        }
        self.notify(ProxyEvent::Checked {
            proxy_id: id,
            result: Box::new(result),
        });
    }
}

fn switch_reason(reason: SwitchReason) -> &'static str {
    match reason {
        SwitchReason::Failure => "failover",
        SwitchReason::Recovered => "recovered",
        SwitchReason::Interval | SwitchReason::Schedule | SwitchReason::Connections => "rotation",
        SwitchReason::Manual => "manual",
        SwitchReason::Config => "config",
    }
}

/// Minute of the local day, for scheduled rotation.
fn local_minute_of_day() -> u32 {
    #[cfg(windows)]
    {
        // SAFETY: GetLocalTime has no preconditions.
        let now = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        u32::from(now.wHour) * 60 + u32::from(now.wMinute)
    }
    #[cfg(not(windows))]
    {
        // The development shell has no local-time source without extra
        // dependencies; schedules are evaluated in UTC there.
        ((crate::storage::now_ms() / 60_000) % 1440) as u32
    }
}

/// Drives everything time-based: scheduled rotation and re-checks.
async fn supervise(shared: Arc<Shared>, mut verify: mpsc::UnboundedReceiver<i64>) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut fired_minute: Option<u32> = None;
    loop {
        tokio::select! {
            _ = tick.tick() => {}
            Some(id) = verify.recv() => {
                tokio::spawn(shared.clone().check_proxy(id));
                continue;
            }
        }
        let (mode, rotation) = shared
            .rotation
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_default();
        if mode == ProxyMode::Rotation {
            if rotation.interval_secs > 0
                && shared.router.since_last_switch()
                    >= Duration::from_secs(u64::from(rotation.interval_secs))
            {
                shared.router.rotate(SwitchReason::Interval);
            }
            let minute = local_minute_of_day();
            if fired_minute != Some(minute) {
                fired_minute = None;
                let scheduled = rotation
                    .schedule
                    .iter()
                    .filter_map(|entry| super::config::parse_schedule_time(entry))
                    .any(|at| at == minute);
                if scheduled {
                    fired_minute = Some(minute);
                    shared.router.rotate(SwitchReason::Schedule);
                }
            }
        }
        for id in shared.router.due_for_retest() {
            tokio::spawn(shared.clone().check_proxy(id));
        }
    }
}

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

pub struct ProxyService {
    shared: Arc<Shared>,
    runtime: Option<tokio::runtime::Runtime>,
    background: Vec<JoinHandle<()>>,
    /// Gateways by network context name. `None`: could not be started.
    gateways: HashMap<String, Option<Gateway>>,
    vault: Option<Arc<dyn SecretVault>>,
    profiles: Vec<ProxyProfile>,
    unusable: HashSet<i64>,
    rules: Vec<SiteRule>,
    /// Makes gateway ports stable per profile.
    seed: String,
    peer_check: Option<PeerCheck>,
    /// Proxies with a check in flight.
    checking: HashSet<i64>,
}

impl Default for ProxyService {
    fn default() -> Self {
        Self::new()
    }
}

impl ProxyService {
    pub fn new() -> ProxyService {
        let tls = TlsSettings::platform().unwrap_or_else(|err| {
            // HTTPS proxies and checks then fail closed with a TLS error.
            tracing::error!(%err, "the system certificate verifier is unavailable");
            TlsSettings::with_roots(rustls::RootCertStore::empty())
                .expect("an empty root store is always valid")
        });
        ProxyService::with_tls(tls)
    }

    /// A service verifying TLS against explicit roots (tests, self-test).
    pub fn with_tls(tls: TlsSettings) -> ProxyService {
        let shared = Arc::new(Shared {
            router: Router::new(),
            tls,
            db: Mutex::new(None),
            notifier: RwLock::new(None),
            rotation: RwLock::new((ProxyMode::Direct, RotationSettings::default())),
            check_url: RwLock::new(crate::settings::DEFAULT_CHECK_URL.to_string()),
            names: RwLock::new(HashMap::new()),
            upstreams: RwLock::new(HashMap::new()),
            last_down: Mutex::new(None),
            checks: tokio::sync::Semaphore::new(PARALLEL_CHECKS),
            verify: Mutex::new(None),
        });
        let weak: Weak<Shared> = Arc::downgrade(&shared);
        shared.router.set_listener(Arc::new(move |event| {
            let Some(shared) = weak.upgrade() else {
                return;
            };
            match event {
                RouterEvent::Switched { from, to, reason } => {
                    if reason == SwitchReason::Failure {
                        // "Check the backups": verify the proxy the failover
                        // moved onto instead of trusting it blindly.
                        if let (Some(to), Ok(verify)) = (to, shared.verify.lock()) {
                            if let Some(verify) = verify.as_ref() {
                                let _ = verify.send(to);
                            }
                        }
                    }
                    if reason == SwitchReason::Config || reason == SwitchReason::Manual {
                        shared.notify(ProxyEvent::Changed);
                    } else {
                        shared.notify(ProxyEvent::RouteChanged {
                            reason: switch_reason(reason).to_string(),
                            from: shared.name(from),
                            to: shared.name(to),
                        });
                    }
                }
                RouterEvent::ProxyDown { proxy, .. } => {
                    if let Ok(mut last) = shared.last_down.lock() {
                        *last = shared.name(Some(proxy));
                    }
                    shared.notify(ProxyEvent::Changed);
                }
                RouterEvent::ProxyUp { .. } => shared.notify(ProxyEvent::Changed),
                RouterEvent::Exhausted { direct } => {
                    let name = shared
                        .last_down
                        .lock()
                        .ok()
                        .and_then(|last| last.clone())
                        .unwrap_or_default();
                    shared.notify(ProxyEvent::Down { name, direct });
                }
                RouterEvent::RetestWanted { proxies } => {
                    if let Ok(verify) = shared.verify.lock() {
                        if let Some(verify) = verify.as_ref() {
                            for proxy in proxies {
                                let _ = verify.send(proxy);
                            }
                        }
                    }
                }
            }
        }));
        ProxyService {
            shared,
            runtime: None,
            background: Vec::new(),
            gateways: HashMap::new(),
            vault: None,
            profiles: Vec::new(),
            unusable: HashSet::new(),
            rules: Vec::new(),
            seed: String::new(),
            // Where the owner of a connection can be determined, the
            // gateways serve this browser only.
            #[cfg(windows)]
            peer_check: Some(super::peer::browser_only()),
            #[cfg(not(windows))]
            peer_check: None,
            checking: HashSet::new(),
        }
    }

    /// Restricts the gateways to clients accepted by `check`.
    pub fn set_peer_check(&mut self, check: PeerCheck) {
        self.peer_check = Some(check);
    }

    /// Loads the configuration and starts the default gateway if the mode
    /// needs one. `seed` identifies the profile (it only makes port numbers
    /// stable).
    pub fn start(
        &mut self,
        db: &Db,
        settings: &Settings,
        vault: Arc<dyn SecretVault>,
        notifier: Notifier,
        seed: &str,
    ) {
        self.seed = seed.to_string();
        if let Ok(mut slot) = self.shared.db.lock() {
            *slot = Some(db.clone());
        }
        if let Ok(mut slot) = self.shared.notifier.write() {
            *slot = Some(notifier);
        }
        let loader = vault.clone();
        self.vault = Some(vault);
        match db.call(move |conn| load(conn, loader.as_ref())) {
            Ok(data) => self.set_data(data, settings),
            Err(err) => {
                tracing::error!(%err, "cannot load the proxy configuration");
                self.apply_settings(settings);
            }
        }
        if self.wants_gateway(settings) {
            self.ensure_gateway(DEFAULT_CONTEXT);
        }
    }

    /// Applies proxies and rules loaded by [`load`].
    pub fn set_data(&mut self, data: ProxyData, settings: &Settings) {
        self.profiles = data.profiles;
        self.unusable = data.unusable;
        self.rules = data.rules;
        if let Ok(mut names) = self.shared.names.write() {
            *names = self
                .profiles
                .iter()
                .map(|p| (p.id, p.name.clone()))
                .collect();
        }
        if let Ok(mut upstreams) = self.shared.upstreams.write() {
            *upstreams = data.upstreams;
        }
        self.checking
            .retain(|id| self.profiles.iter().any(|p| p.id == *id));
        self.apply_settings(settings);
    }

    /// Re-reads proxy settings (mode, selection, kill switch, rotation,
    /// failover). Takes effect for new connections at once.
    pub fn apply_settings(&mut self, settings: &Settings) {
        if let Ok(mut rotation) = self.shared.rotation.write() {
            *rotation = (settings.proxy_mode, settings.proxy_rotation.clone());
        }
        if let Ok(mut url) = self.shared.check_url.write() {
            *url = settings.proxy_check_url.clone();
        }
        let upstreams = self
            .shared
            .upstreams
            .read()
            .map(|upstreams| upstreams.clone())
            .unwrap_or_default();
        let config = router::Config {
            mode: settings.proxy_mode,
            selected: settings.proxy_active_id,
            kill_switch: settings.proxy_kill_switch,
            bypass_local: settings.proxy_bypass_lan,
            rules: rules::compile(&self.rules),
            order: self.profiles.iter().map(|p| p.id).collect(),
            groups: self
                .profiles
                .iter()
                .map(|p| (p.id, p.group.clone()))
                .collect(),
            favorites: self
                .profiles
                .iter()
                .filter(|p| p.favorite)
                .map(|p| p.id)
                .collect(),
            latency: self
                .profiles
                .iter()
                .filter_map(|p| {
                    let check = p.last_check.as_ref().filter(|c| c.ok)?;
                    Some((p.id, check.latency_ms?))
                })
                .collect(),
            proxies: upstreams,
            rotation: settings.proxy_rotation.clone(),
            failover: settings.proxy_failover.clone(),
        };
        self.shared.router.configure(config);
    }

    /// Does this configuration route the default context through the
    /// gateway?
    pub fn wants_gateway(&self, settings: &Settings) -> bool {
        match settings.proxy_mode {
            ProxyMode::Fixed | ProxyMode::Rotation => true,
            // Per-site rules need the gateway even when the default is a
            // direct connection.
            ProxyMode::Direct => {
                settings.proxy_engine == ProxyEngine::Always
                    || self.rules.iter().any(|rule| rule.enabled)
            }
            // The engine handles these itself; rules do not apply.
            ProxyMode::System | ProxyMode::Pac => false,
        }
    }

    fn runtime(&mut self) -> Option<&tokio::runtime::Runtime> {
        if self.runtime.is_none() {
            let built = tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .thread_name("velocity-net")
                .enable_all()
                .build();
            match built {
                Ok(runtime) => {
                    let (tx, rx) = mpsc::unbounded_channel();
                    if let Ok(mut verify) = self.shared.verify.lock() {
                        *verify = Some(tx);
                    }
                    let _enter = runtime.enter();
                    self.background
                        .push(tokio::spawn(supervise(self.shared.clone(), rx)));
                    self.background.push(gateway::spawn_reaper(
                        self.shared.router.clone(),
                        gateway::STALE_IDLE,
                    ));
                    drop(_enter);
                    self.runtime = Some(runtime);
                }
                Err(err) => tracing::error!(%err, "cannot start the network runtime"),
            }
        }
        self.runtime.as_ref()
    }

    /// Handle to the network runtime (starting it if necessary).
    pub fn runtime_handle(&mut self) -> Option<tokio::runtime::Handle> {
        self.runtime().map(|runtime| runtime.handle().clone())
    }

    fn preferred_port(&self, context: &str) -> u16 {
        // 20000..59999: outside the well-known and the default ephemeral
        // range of Windows (49152+) for most of its span.
        20_000 + (fnv(&format!("{}|{context}", self.seed)) % 40_000) as u16
    }

    fn scope_of(context: &str) -> Scope {
        match context
            .strip_prefix("proxy:")
            .and_then(|id| id.parse().ok())
        {
            Some(id) => Scope::Pinned(id),
            None => Scope::Default,
        }
    }

    /// Makes sure the gateway of a context is running. Returns its port, or
    /// `None` if it could not be started.
    fn ensure_gateway(&mut self, context: &str) -> Option<u16> {
        if let Some(existing) = self.gateways.get(context) {
            return existing.as_ref().map(Gateway::port);
        }
        let preferred = self.preferred_port(context);
        let mut options = GatewayOptions::new(Self::scope_of(context));
        options.peer_check = self.peer_check.clone();
        let router = self.shared.router.clone();
        let tls = self.shared.tls.clone();
        let started = Gateway::bind(Some(preferred)).and_then(|listener| {
            let runtime = self
                .runtime()
                .ok_or_else(|| std::io::Error::other("no network runtime"))?;
            let _enter = runtime.enter();
            Gateway::serve(listener, router, tls, options)
        });
        let gateway = match started {
            Ok(gateway) => {
                tracing::info!(context, port = gateway.port(), "proxy gateway started");
                Some(gateway)
            }
            Err(err) => {
                tracing::error!(%err, context, "cannot start the proxy gateway");
                None
            }
        };
        let port = gateway.as_ref().map(Gateway::port);
        self.gateways.insert(context.to_string(), gateway);
        port
    }

    /// Network mode of the profile's default context: for the running
    /// gateway if there is one, otherwise what the settings ask for (which
    /// then takes effect at the next start).
    pub fn default_network(&self, settings: &Settings) -> NetworkMode {
        match settings.proxy_mode {
            ProxyMode::System => NetworkMode::System,
            ProxyMode::Pac if !settings.proxy_pac_url.is_empty() => {
                NetworkMode::PacUrl(settings.proxy_pac_url.clone())
            }
            _ if self.wants_gateway(settings) => match self.gateways.get(DEFAULT_CONTEXT) {
                Some(Some(gateway)) => NetworkMode::Gateway {
                    port: gateway.port(),
                },
                // Required but not startable: fail closed.
                Some(None) => NetworkMode::Gateway {
                    port: BLACKHOLE_PORT,
                },
                None => NetworkMode::Gateway {
                    port: self.preferred_port(DEFAULT_CONTEXT),
                },
            },
            _ => NetworkMode::Direct,
        }
    }

    /// Is the default gateway of this run serving the default context?
    pub fn default_gateway_port(&self) -> Option<u16> {
        self.gateways
            .get(DEFAULT_CONTEXT)
            .and_then(|gateway| gateway.as_ref().map(Gateway::port))
    }

    /// Network mode of a per-tab proxy context. Always a gateway: a tab
    /// bound to a proxy must never be able to connect any other way.
    pub fn context_network(&mut self, context: &str) -> NetworkMode {
        NetworkMode::Gateway {
            port: self.ensure_gateway(context).unwrap_or(BLACKHOLE_PORT),
        }
    }

    /// The UI thread has no timers of its own for the proxy machinery.
    pub fn next_deadline(&self) -> Option<Instant> {
        None
    }

    pub fn shutdown(&mut self) {
        self.shared.router.close_all_tunnels();
        for task in self.background.drain(..) {
            task.abort();
        }
        self.gateways.clear();
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_timeout(Duration::from_millis(300));
        }
    }

    pub fn exists(&self, id: i64) -> bool {
        self.profiles.iter().any(|p| p.id == id)
    }

    pub fn profile(&self, id: i64) -> Option<&ProxyProfile> {
        self.profiles.iter().find(|p| p.id == id)
    }

    pub fn profiles(&self) -> &[ProxyProfile] {
        &self.profiles
    }

    pub fn rules(&self) -> &[SiteRule] {
        &self.rules
    }

    pub fn router(&self) -> &Arc<Router> {
        &self.shared.router
    }

    pub fn tls(&self) -> &TlsSettings {
        &self.shared.tls
    }

    /// Connection details of a proxy, for exporting with passwords.
    pub fn upstream(&self, id: i64) -> Option<Arc<Upstream>> {
        self.shared
            .upstreams
            .read()
            .ok()
            .and_then(|upstreams| upstreams.get(&id).cloned())
    }

    /// Moves the rotation on. Returns the name of the new proxy.
    pub fn rotate_now(&mut self) -> Option<String> {
        let next = self.shared.router.rotate(SwitchReason::Manual)?;
        self.shared.name(Some(next))
    }

    /// Starts checks of the given proxies. Results arrive as
    /// [`ProxyEvent::Checked`]. Returns the ids actually started.
    pub fn check(&mut self, ids: &[i64]) -> Vec<i64> {
        let wanted: Vec<i64> = ids
            .iter()
            .copied()
            .filter(|id| self.exists(*id) && !self.checking.contains(id))
            .collect();
        let Some(handle) = self.runtime_handle() else {
            return Vec::new();
        };
        for id in &wanted {
            self.checking.insert(*id);
            handle.spawn(self.shared.clone().check_proxy(*id));
        }
        wanted
    }

    /// Records a finished check in the cached list.
    pub fn on_checked(&mut self, id: i64, result: &CheckResult) {
        self.checking.remove(&id);
        if let Some(profile) = self.profiles.iter_mut().find(|p| p.id == id) {
            profile.reliability.total =
                (profile.reliability.total + 1).min(store::RELIABILITY_WINDOW as u32);
            if result.ok {
                profile.reliability.ok =
                    (profile.reliability.ok + 1).min(profile.reliability.total);
            } else if profile.reliability.ok == profile.reliability.total + 1 {
                profile.reliability.ok = profile.reliability.total;
            }
            profile.reliability.ok = profile.reliability.ok.min(profile.reliability.total);
            profile.last_check = Some(result.clone());
        }
    }

    /// Checks an arbitrary route (an unsaved proxy, or the direct connection
    /// when `upstream` is `None`) and hands the result to `done`.
    pub fn check_route(
        &mut self,
        upstream: Option<Upstream>,
        done: impl FnOnce(CheckResult) + Send + 'static,
    ) {
        let Some(handle) = self.runtime_handle() else {
            done(CheckResult::failed(
                CheckStatus::ProtocolError,
                "the network runtime is not available",
                0,
            ));
            return;
        };
        let shared = self.shared.clone();
        handle.spawn(async move {
            let url = shared
                .check_url
                .read()
                .map(|url| url.clone())
                .unwrap_or_default();
            let _permit = shared.checks.acquire().await;
            done(tester::check(upstream.as_ref(), &url, &shared.tls, CHECK_TIMEOUT).await);
        });
    }

    fn gateway_running(&self) -> bool {
        self.default_gateway_port().is_some()
    }

    /// Short description of the default route as it is right now.
    fn default_label(&self, settings: &Settings) -> (String, &'static str) {
        let status = self.shared.router.status();
        match settings.proxy_mode {
            ProxyMode::Direct => (String::new(), "ok"),
            ProxyMode::System => ("System".into(), "ok"),
            ProxyMode::Pac => ("PAC".into(), "ok"),
            ProxyMode::Fixed | ProxyMode::Rotation => {
                if !self.gateway_running() {
                    // The mode was chosen during this run; the engine still
                    // uses the network settings it started with.
                    return (
                        self.shared
                            .name(settings.proxy_active_id)
                            .unwrap_or_default(),
                        "restart",
                    );
                }
                if status.blocked {
                    return ("Blocked".into(), "blocked");
                }
                if status.direct_fallback {
                    return ("Direct".into(), "fallback");
                }
                let sticky = settings.proxy_mode == ProxyMode::Rotation
                    && settings.proxy_rotation.sticky_per_site;
                let name = if sticky {
                    format!("{} proxies", status.pool.len())
                } else {
                    self.shared.name(status.current).unwrap_or_default()
                };
                (name, if status.failed_over { "failover" } else { "ok" })
            }
        }
    }

    /// The route chip of the toolbar.
    pub fn chip(&self, settings: &Settings, active: Option<&Tab>) -> Value {
        let tab_proxy = active.and_then(Tab::proxy_id);
        let (label, status, proxied, country) = match tab_proxy {
            Some(id) => {
                let profile = self.profile(id);
                let down = self.shared.router.status().down.contains(&id);
                (
                    profile.map(|p| p.name.clone()).unwrap_or_default(),
                    if profile.is_none() || self.unusable.contains(&id) {
                        "blocked"
                    } else if down {
                        "down"
                    } else {
                        "ok"
                    },
                    true,
                    profile.and_then(reported_country),
                )
            }
            None => {
                let (label, status) = self.default_label(settings);
                let current = self.shared.router.status().current;
                (
                    label,
                    status,
                    settings.proxy_mode.is_proxied(),
                    current
                        .and_then(|id| self.profile(id))
                        .and_then(reported_country),
                )
            }
        };
        json!({
            "label": label,
            "mode": settings.proxy_mode,
            "proxied": proxied,
            "status": status,
            "kill_switch": settings.proxy_is_mandatory(),
            "country": country,
            "tab_proxy": tab_proxy.is_some(),
        })
    }

    /// How `host` is reached from `tab`, for the site information popup and
    /// the error page.
    pub fn route_summary(
        &self,
        settings: &Settings,
        host: &str,
        tab: Option<&Tab>,
    ) -> RouteSummary {
        let host = rules::normalize_destination(host);
        let last_error = self
            .shared
            .router
            .problem_for(&host)
            .map(|problem| problem.message);
        let scope = match tab.and_then(Tab::proxy_id) {
            Some(id) => Scope::Pinned(id),
            None => Scope::Default,
        };
        let through_gateway = scope != Scope::Default || self.gateway_running();
        if !through_gateway {
            let label = match settings.proxy_mode {
                ProxyMode::System => "System proxy settings",
                ProxyMode::Pac => "PAC script",
                _ => "Direct",
            };
            return RouteSummary {
                label: label.to_string(),
                via_proxy: settings.proxy_mode == ProxyMode::Pac,
                last_error,
            };
        }
        match self.shared.router.peek(scope, &host) {
            Decision::Direct { why } => RouteSummary {
                label: match why {
                    Why::Rule(_) => "Direct (site rule)".into(),
                    Why::Local => "Direct (local address)".into(),
                    Why::DirectFallback => "Direct (no proxy available)".into(),
                    _ => "Direct".into(),
                },
                via_proxy: false,
                last_error,
            },
            Decision::Proxy { upstream, why } => RouteSummary {
                label: match why {
                    Why::Rule(_) => format!("{} (site rule)", upstream.name),
                    Why::Failover => format!("{} (backup)", upstream.name),
                    Why::Pinned => format!("{} (this tab)", upstream.name),
                    _ => upstream.name.clone(),
                },
                via_proxy: true,
                last_error,
            },
            Decision::Block { why } => RouteSummary {
                label: "Blocked".into(),
                via_proxy: false,
                last_error: last_error.or_else(|| Some(why.message().to_string())),
            },
        }
    }

    /// Explains the route of `host` for the route inspector of the Proxy
    /// Manager: the decision, and the rule that made it if one did.
    pub fn explain(&self, host: &str) -> Value {
        let normalized = rules::normalize_destination(host);
        let decision = self.shared.router.peek(Scope::Default, &normalized);
        let (kind, proxy, why, rule) = match &decision {
            Decision::Direct { why } => ("direct", None, why_code(*why), why_rule(*why)),
            Decision::Proxy { upstream, why } => (
                "proxy",
                Some(json!({ "id": upstream.id, "name": upstream.name })),
                why_code(*why),
                why_rule(*why),
            ),
            Decision::Block { why } => (
                "block",
                None,
                why.code(),
                match why {
                    router::BlockWhy::Rule(id) | router::BlockWhy::RuleProxyUnavailable(id) => {
                        Some(*id)
                    }
                    _ => None,
                },
            ),
        };
        json!({
            "host": normalized,
            "route": kind,
            "proxy": proxy,
            "why": why,
            "rule_id": rule,
        })
    }

    /// State for the proxy popup and the Proxy Manager page. Contains no
    /// credentials: user names are included (they are shown in the list),
    /// passwords never leave the vault path.
    pub fn state(&self, settings: &Settings) -> Value {
        let status = self.shared.router.status();
        let traffic = self.shared.router.traffic();
        let (label, state) = self.default_label(settings);
        let proxies: Vec<Value> = self
            .profiles
            .iter()
            .map(|profile| {
                let mut value = serde_json::to_value(profile).unwrap_or(Value::Null);
                let totals = traffic
                    .get(&Via::Proxy(profile.id))
                    .copied()
                    .unwrap_or_default();
                if let Some(object) = value.as_object_mut() {
                    object.insert("down".into(), status.down.contains(&profile.id).into());
                    object.insert(
                        "error".into(),
                        self.shared.router.proxy_error(profile.id).into(),
                    );
                    object.insert(
                        "password_unreadable".into(),
                        self.unusable.contains(&profile.id).into(),
                    );
                    object.insert(
                        "checking".into(),
                        self.checking.contains(&profile.id).into(),
                    );
                    object.insert(
                        "notes".into(),
                        json!(security_notes(profile.kind, profile.has_auth())),
                    );
                    object.insert("traffic".into(), json!(totals));
                    object.insert(
                        "reliability_percent".into(),
                        json!(profile.reliability.percent()),
                    );
                }
                value
            })
            .collect();
        let mut groups: Vec<&str> = self
            .profiles
            .iter()
            .map(|p| p.group.as_str())
            .filter(|g| !g.is_empty())
            .collect();
        groups.sort_unstable();
        groups.dedup();
        json!({
            "mode": settings.proxy_mode,
            "active_id": settings.proxy_active_id,
            "current_id": status.current,
            "kill_switch": settings.proxy_kill_switch,
            "engine": settings.proxy_engine,
            "bypass_lan": settings.proxy_bypass_lan,
            "pac_url": settings.proxy_pac_url,
            "check_url": settings.proxy_check_url,
            "rotation": settings.proxy_rotation,
            "failover": settings.proxy_failover,
            "label": label,
            "status": state,
            "failed_over": status.failed_over,
            "blocked": status.blocked,
            "direct_fallback": status.direct_fallback,
            "pool": status.pool,
            "open_connections": status.open_tunnels,
            "direct_traffic": traffic.get(&Via::Direct).copied().unwrap_or_default(),
            "gateway": {
                "running": self.gateway_running(),
                "wanted": self.wants_gateway(settings),
                "port": self.default_gateway_port(),
            },
            "proxies": proxies,
            "groups": groups,
            "rules": self.rules,
        })
    }
}

impl Drop for ProxyService {
    fn drop(&mut self) {
        self.shutdown();
    }
}

fn reported_country(profile: &ProxyProfile) -> Option<String> {
    profile
        .last_check
        .as_ref()
        .filter(|check| check.ok)
        .and_then(|check| check.country.clone())
}

fn why_code(why: Why) -> &'static str {
    match why {
        Why::Rule(_) => "rule",
        Why::Local => "local",
        Why::DirectMode => "direct_mode",
        Why::Selected => "selected",
        Why::Rotation => "rotation",
        Why::Failover => "failover",
        Why::DirectFallback => "direct_fallback",
        Why::Pinned => "tab",
    }
}

fn why_rule(why: Why) -> Option<i64> {
    match why {
        Why::Rule(id) => Some(id),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        proxy::{
            model::{ProxyInput, ProxyKind},
            rules::RuleAction,
            store::RuleInput,
            testkit::{self, HttpOrigin, MockProxy, OriginBehavior, ProxyBehavior},
            upstream::{read_head, MAX_HEAD_BYTES},
        },
        security::vault::MemoryVault,
        storage::PROFILE_SCHEMA,
    };
    use std::sync::mpsc as std_mpsc;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const PASSWORD: &str = "Zx9-very-secret-passphrase";

    struct Fixture {
        service: ProxyService,
        db: Db,
        vault: Arc<dyn SecretVault>,
        settings: Settings,
        events: std_mpsc::Receiver<ProxyEvent>,
    }

    fn fixture() -> Fixture {
        let db = Db::open_in_memory(&PROFILE_SCHEMA).unwrap();
        let vault: Arc<dyn SecretVault> = Arc::new(MemoryVault::new());
        let tls = TlsSettings::with_roots(rustls::RootCertStore::empty()).unwrap();
        let mut settings = Settings {
            // The tests reach loopback servers; the bypass would route
            // around the proxies under test.
            proxy_bypass_lan: false,
            ..Settings::default()
        };
        settings.proxy_failover.failure_threshold = 1;
        let (_tx, events) = std_mpsc::channel();
        Fixture {
            service: ProxyService::with_tls(tls),
            db,
            vault,
            settings,
            events,
        }
    }

    impl Fixture {
        fn add_proxy(&self, kind: ProxyKind, port: u16, credentials: Option<(&str, &str)>) -> i64 {
            let draft = ProxyInput {
                name: format!("proxy-{port}"),
                kind: Some(kind),
                host: "127.0.0.1".into(),
                port: u32::from(port),
                username: credentials.map(|c| c.0.to_string()).unwrap_or_default(),
                password: Some(credentials.map(|c| c.1.to_string()).unwrap_or_default()),
                ..ProxyInput::default()
            }
            .validate()
            .unwrap();
            let vault = self.vault.clone();
            self.db
                .call(move |conn| store::insert(conn, vault.as_ref(), &draft))
                .unwrap()
        }

        fn start(&mut self) {
            let (tx, rx) = std_mpsc::channel();
            self.events = rx;
            let tx = Mutex::new(tx);
            let notifier: Notifier = Arc::new(move |event| {
                let _ = tx.lock().unwrap().send(event);
            });
            self.service.start(
                &self.db,
                &self.settings,
                self.vault.clone(),
                notifier,
                "test",
            );
        }

        fn reload(&mut self) {
            let vault = self.vault.clone();
            let data = self
                .db
                .call(move |conn| load(conn, vault.as_ref()))
                .unwrap();
            self.service.set_data(data, &self.settings);
        }

        fn block_on<F: std::future::Future>(&mut self, future: F) -> F::Output {
            self.service.runtime_handle().unwrap().block_on(future)
        }

        fn wait_for(&self, mut matches: impl FnMut(&ProxyEvent) -> bool) -> ProxyEvent {
            let deadline = Instant::now() + Duration::from_secs(25);
            loop {
                let left = deadline.saturating_duration_since(Instant::now());
                let event = self
                    .events
                    .recv_timeout(left)
                    .expect("the expected proxy event arrives");
                if matches(&event) {
                    return event;
                }
            }
        }
    }

    /// Sends a CONNECT through a gateway port and echoes `message`.
    async fn connect_and_echo(port: u16, authority: &str, message: &[u8]) -> Result<(), String> {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| e.to_string())?;
        stream
            .write_all(
                format!("CONNECT {authority} HTTP/1.1\r\nHost: {authority}\r\n\r\n").as_bytes(),
            )
            .await
            .map_err(|e| e.to_string())?;
        let (head, _) = read_head(&mut stream, MAX_HEAD_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        let head = String::from_utf8_lossy(&head).into_owned();
        if !head.starts_with("HTTP/1.1 200 ") {
            return Err(head);
        }
        stream.write_all(message).await.map_err(|e| e.to_string())?;
        let mut reply = vec![0u8; message.len()];
        tokio::time::timeout(Duration::from_secs(5), stream.read_exact(&mut reply))
            .await
            .map_err(|_| "echo timed out".to_string())?
            .map_err(|e| e.to_string())?;
        (reply == message)
            .then_some(())
            .ok_or_else(|| "echo mismatch".to_string())
    }

    /// Sends a plain-HTTP request through a gateway port. `Ok(body)` for a
    /// 200 answer, otherwise `Err(head)`.
    async fn plain_get(port: u16, url: &str) -> Result<String, String> {
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| e.to_string())?;
        let host = url::Url::parse(url)
            .unwrap()
            .host_str()
            .unwrap()
            .to_string();
        stream
            .write_all(format!("GET {url} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes())
            .await
            .map_err(|e| e.to_string())?;
        let (head, mut body) = read_head(&mut stream, MAX_HEAD_BYTES)
            .await
            .map_err(|e| e.to_string())?;
        let head = String::from_utf8_lossy(&head).into_owned();
        if !head.starts_with("HTTP/1.1 200 ") {
            return Err(head);
        }
        let _ = tokio::time::timeout(Duration::from_secs(5), stream.read_to_end(&mut body)).await;
        Ok(String::from_utf8_lossy(&body).into_owned())
    }

    #[test]
    fn direct_mode_starts_nothing() {
        let mut fx = fixture();
        fx.start();
        assert_eq!(
            fx.service.default_network(&fx.settings),
            NetworkMode::Direct
        );
        assert!(
            fx.service.runtime.is_none(),
            "no network threads in direct mode"
        );
        assert!(!fx.service.wants_gateway(&fx.settings));
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["proxied"], false);
        assert_eq!(chip["status"], "ok");
    }

    #[test]
    fn native_modes_bypass_the_gateway() {
        let mut fx = fixture();
        fx.settings.proxy_mode = ProxyMode::System;
        fx.start();
        assert_eq!(
            fx.service.default_network(&fx.settings),
            NetworkMode::System
        );
        fx.settings.proxy_mode = ProxyMode::Pac;
        fx.settings.proxy_pac_url = "https://config.example/proxy.pac".into();
        assert_eq!(
            fx.service.default_network(&fx.settings),
            NetworkMode::PacUrl("https://config.example/proxy.pac".into())
        );
    }

    #[test]
    fn fixed_mode_routes_through_the_gateway_with_stored_credentials() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (echo, proxy) = fx.block_on(async {
            let echo = testkit::echo_server().await;
            let proxy = MockProxy::socks5(ProxyBehavior {
                credentials: Some(("alice".into(), PASSWORD.into())),
                map_all_to: Some(echo.port()),
                ..ProxyBehavior::default()
            })
            .await;
            (echo, proxy)
        });
        let id = fx.add_proxy(ProxyKind::Socks5, proxy.port(), Some(("alice", PASSWORD)));
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.start();

        let NetworkMode::Gateway { port } = fx.service.default_network(&fx.settings) else {
            panic!("fixed mode must use the gateway");
        };
        assert_eq!(Some(port), fx.service.default_gateway_port());
        fx.block_on(connect_and_echo(
            port,
            "example.invalid:443",
            b"via the service",
        ))
        .unwrap();
        let seen = proxy.requests();
        assert_eq!(seen[0].target, "example.invalid:443");
        // The password came out of the vault and went only to the proxy.
        assert_eq!(seen[0].authorization, Some(format!("alice:{PASSWORD}")));

        let state = fx.service.state(&fx.settings);
        assert_eq!(state["gateway"]["running"], true);
        assert_eq!(state["current_id"], id);
        assert_eq!(state["proxies"][0]["username"], "alice");
        assert_eq!(state["proxies"][0]["has_password"], true);
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["label"], format!("proxy-{}", proxy.port()));
        assert_eq!(chip["proxied"], true);
        // Nothing the UI can see contains the password.
        for value in [&state, &chip, &fx.service.explain("example.invalid")] {
            assert!(!value.to_string().contains(PASSWORD));
        }
        drop(echo);
    }

    #[test]
    fn gateway_ports_are_stable_per_profile_and_context() {
        let fx = fixture();
        let mut a = ProxyService::with_tls(fx.service.tls().clone());
        a.seed = "profile-a".into();
        let mut b = ProxyService::with_tls(fx.service.tls().clone());
        b.seed = "profile-b".into();
        assert_eq!(a.preferred_port("default"), a.preferred_port("default"));
        assert_ne!(a.preferred_port("default"), a.preferred_port("proxy:1"));
        assert_ne!(a.preferred_port("default"), b.preferred_port("default"));
        for context in ["default", "proxy:1", "proxy:99"] {
            assert!((20_000..60_000).contains(&a.preferred_port(context)));
        }
    }

    #[test]
    fn switching_to_a_proxy_mode_while_running_is_reported_as_needing_a_restart() {
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.start();
        let before = fx.service.default_network(&fx.settings);
        assert_eq!(before, NetworkMode::Direct);
        // The user picks a proxy during the run.
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.service.apply_settings(&fx.settings);
        let after = fx.service.default_network(&fx.settings);
        assert!(matches!(after, NetworkMode::Gateway { .. }));
        assert_ne!(before, after);
        assert_eq!(fx.service.chip(&fx.settings, None)["status"], "restart");
        assert_eq!(fx.service.state(&fx.settings)["gateway"]["running"], false);
    }

    #[test]
    fn rules_require_the_gateway_even_in_direct_mode() {
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.db
            .call(move |conn| {
                Ok(store::insert_rule(
                    conn,
                    &RuleInput {
                        pattern: "work.example".into(),
                        action: RuleAction::Proxy,
                        proxy_id: Some(id),
                        enabled: true,
                        note: String::new(),
                    },
                )?
                .unwrap())
            })
            .unwrap();
        fx.start();
        assert!(fx.service.wants_gateway(&fx.settings));
        assert!(matches!(
            fx.service.default_network(&fx.settings),
            NetworkMode::Gateway { .. }
        ));
        let explained = fx.service.explain("https.work.example");
        assert_eq!(explained["route"], "proxy");
        assert_eq!(explained["why"], "rule");
        assert_eq!(explained["proxy"]["id"], id);
        assert_eq!(fx.service.explain("other.example")["route"], "direct");
        let summary = fx
            .service
            .route_summary(&fx.settings, "git.work.example", None);
        assert!(summary.via_proxy);
        assert!(summary.label.contains("site rule"));
    }

    #[test]
    fn a_dying_proxy_blocks_and_notifies_then_recovers() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (origin, proxy) = fx.block_on(async {
            let origin = HttpOrigin::start(OriginBehavior::text("ip=203.0.113.20\n")).await;
            let proxy = MockProxy::http(ProxyBehavior {
                map_all_to: Some(origin.port()),
                ..ProxyBehavior::default()
            })
            .await;
            (origin, proxy)
        });
        let id = fx.add_proxy(ProxyKind::Http, proxy.port(), None);
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.settings.proxy_kill_switch = true;
        fx.settings.proxy_failover.retest_secs = 5;
        fx.settings.proxy_check_url = "http://check.invalid/".into();
        fx.start();
        let port = fx.service.default_gateway_port().unwrap();
        let body = fx
            .block_on(plain_get(port, "http://site.invalid/"))
            .unwrap();
        assert_eq!(body, "ip=203.0.113.20\n");

        // The proxy starts dropping connections.
        proxy.set_failing(true);
        let head = fx
            .block_on(plain_get(port, "http://site.invalid/"))
            .unwrap_err();
        assert!(head.starts_with("HTTP/1.1 503 "), "{head}");
        assert!(head.contains("X-Velocity-Gateway: kill_switch"), "{head}");
        let event = fx.wait_for(|event| matches!(event, ProxyEvent::Down { .. }));
        assert_eq!(
            event,
            ProxyEvent::Down {
                name: format!("proxy-{}", proxy.port()),
                direct: false
            }
        );
        assert_eq!(fx.service.chip(&fx.settings, None)["status"], "blocked");
        let summary = fx.service.route_summary(&fx.settings, "site.invalid", None);
        assert_eq!(summary.label, "Blocked");
        assert!(summary.last_error.unwrap().contains("kill switch"));
        // The site was not contacted while blocked.
        let requests_while_up = origin.requests().len();

        // It comes back; the supervisor's re-check notices and traffic
        // resumes without anyone doing anything.
        proxy.set_failing(false);
        fx.wait_for(|event| {
            matches!(event, ProxyEvent::RouteChanged { reason, .. } if reason == "recovered")
        });
        assert!(fx.block_on(plain_get(port, "http://site.invalid/")).is_ok());
        assert!(origin.requests().len() > requests_while_up);
    }

    #[test]
    fn failover_moves_to_the_backup_and_verifies_it() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (echo, origin, backup, dead) = fx.block_on(async {
            let echo = testkit::echo_server().await;
            let origin = HttpOrigin::start(OriginBehavior::text("ip=203.0.113.50\nloc=SE\n")).await;
            let backup = MockProxy::http(ProxyBehavior::default()).await;
            (echo, origin, backup, testkit::closed_port().await)
        });
        let primary = fx.add_proxy(ProxyKind::Http, dead, None);
        let second = fx.add_proxy(ProxyKind::Http, backup.port(), None);
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(primary);
        fx.settings.proxy_failover.backups = vec![second];
        fx.settings.proxy_check_url = format!("http://127.0.0.1:{}/trace", origin.port());
        fx.start();
        let port = fx.service.default_gateway_port().unwrap();

        // The very first request already succeeds, through the backup.
        fx.block_on(connect_and_echo(
            port,
            &format!("127.0.0.1:{}", echo.port()),
            b"failover",
        ))
        .unwrap();
        let event = fx.wait_for(|event| matches!(event, ProxyEvent::RouteChanged { .. }));
        assert_eq!(
            event,
            ProxyEvent::RouteChanged {
                reason: "failover".into(),
                from: Some(format!("proxy-{dead}")),
                to: Some(format!("proxy-{}", backup.port())),
            }
        );
        // The backup is checked right after the switch, and the result is
        // stored.
        let checked = fx.wait_for(
            |event| matches!(event, ProxyEvent::Checked { proxy_id, .. } if *proxy_id == second),
        );
        let ProxyEvent::Checked { result, .. } = checked else {
            unreachable!()
        };
        assert!(result.ok, "{result:?}");
        assert_eq!(result.external_ip.as_deref(), Some("203.0.113.50"));
        assert_eq!(result.country.as_deref(), Some("SE"));
        fx.db.flush();
        let stored = fx
            .db
            .call(move |conn| store::checks(conn, second, 5))
            .unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].external_ip.as_deref(), Some("203.0.113.50"));

        let state = fx.service.state(&fx.settings);
        assert_eq!(state["failed_over"], true);
        assert_eq!(state["current_id"], second);
        assert_eq!(fx.service.chip(&fx.settings, None)["status"], "failover");
    }

    #[test]
    fn checks_update_the_list_and_the_database() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (_origin, proxy, dead) = fx.block_on(async {
            let origin =
                HttpOrigin::start(OriginBehavior::text("ip=198.51.100.77\nloc=CA\n")).await;
            let proxy = MockProxy::http(ProxyBehavior {
                map_all_to: Some(origin.port()),
                ..ProxyBehavior::default()
            })
            .await;
            (origin, proxy, testkit::closed_port().await)
        });
        let good = fx.add_proxy(ProxyKind::Http, proxy.port(), None);
        let bad = fx.add_proxy(ProxyKind::Http, dead, None);
        fx.settings.proxy_check_url = "http://check.invalid/".into();
        fx.start();

        let mut started = fx.service.check(&[good, bad, 999]);
        started.sort_unstable();
        assert_eq!(started, vec![good, bad]);
        // A second request while the first is running does not double up.
        assert!(fx.service.check(&[good]).is_empty());
        assert_eq!(
            fx.service.state(&fx.settings)["proxies"][0]["checking"],
            true
        );

        let mut results = HashMap::new();
        while results.len() < 2 {
            if let ProxyEvent::Checked { proxy_id, result } =
                fx.wait_for(|event| matches!(event, ProxyEvent::Checked { .. }))
            {
                fx.service.on_checked(proxy_id, &result);
                results.insert(proxy_id, result);
            }
        }
        assert!(results[&good].ok);
        assert_eq!(results[&good].external_ip.as_deref(), Some("198.51.100.77"));
        assert_eq!(results[&bad].status, CheckStatus::Refused);

        let state = fx.service.state(&fx.settings);
        assert_eq!(state["proxies"][0]["last_check"]["country"], "CA");
        assert_eq!(state["proxies"][0]["checking"], false);
        assert_eq!(state["proxies"][0]["reliability_percent"], 100);
        assert_eq!(state["proxies"][1]["down"], true);
        assert_eq!(state["proxies"][1]["reliability_percent"], 0);
        // The country shown on the chip is the one the service reported.
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(good);
        fx.service.apply_settings(&fx.settings);
        assert_eq!(fx.service.chip(&fx.settings, None)["country"], "CA");

        // Persisted, and reloading gives the same picture.
        fx.db.flush();
        fx.reload();
        let state = fx.service.state(&fx.settings);
        assert_eq!(
            state["proxies"][0]["last_check"]["external_ip"],
            "198.51.100.77"
        );
        assert_eq!(state["proxies"][0]["reliability_percent"], 100);
        assert_eq!(state["proxies"][1]["last_check"]["status"], "refused");
    }

    #[test]
    fn a_tab_proxy_gets_its_own_gateway() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (echo, tab_proxy) = fx.block_on(async {
            let echo = testkit::echo_server().await;
            let proxy = MockProxy::http(ProxyBehavior {
                map_all_to: Some(echo.port()),
                ..ProxyBehavior::default()
            })
            .await;
            (echo, proxy)
        });
        let id = fx.add_proxy(ProxyKind::Http, tab_proxy.port(), None);
        // The profile itself browses directly.
        fx.start();
        assert_eq!(
            fx.service.default_network(&fx.settings),
            NetworkMode::Direct
        );

        let context = format!("proxy:{id}");
        let NetworkMode::Gateway { port } = fx.service.context_network(&context) else {
            panic!("a tab proxy always uses a gateway");
        };
        assert_eq!(
            fx.service.context_network(&context),
            NetworkMode::Gateway { port },
            "one gateway per context"
        );
        fx.block_on(connect_and_echo(port, "tab-only.invalid:443", b"tab"))
            .unwrap();
        assert_eq!(tab_proxy.requests()[0].target, "tab-only.invalid:443");

        // A context for a proxy that does not exist still gets a gateway -
        // one that refuses everything - never a direct connection.
        let NetworkMode::Gateway { port: orphan } = fx.service.context_network("proxy:424242")
        else {
            panic!();
        };
        let refused = fx
            .block_on(connect_and_echo(orphan, "anything.invalid:443", b"x"))
            .unwrap_err();
        assert!(
            refused.contains("X-Velocity-Gateway: tab_proxy_unavailable"),
            "{refused}"
        );
        drop(echo);
    }

    #[test]
    fn an_unreadable_password_makes_the_proxy_unusable_not_anonymous() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let id = fx.add_proxy(ProxyKind::Http, 1, Some(("alice", PASSWORD)));
        // The profile is opened where the vault cannot decrypt (another
        // user, another machine).
        fx.vault = Arc::new(MemoryVault::new());
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.settings.proxy_kill_switch = true;
        fx.start();
        let state = fx.service.state(&fx.settings);
        assert_eq!(state["proxies"][0]["password_unreadable"], true);
        // It is not used without its password, and nothing goes direct.
        let port = fx.service.default_gateway_port().unwrap();
        let refused = fx
            .block_on(connect_and_echo(port, "site.invalid:443", b"x"))
            .unwrap_err();
        assert!(
            refused.contains("X-Velocity-Gateway: kill_switch"),
            "{refused}"
        );
        // A check says why.
        fx.service.check(&[id]);
        let ProxyEvent::Checked { result, .. } =
            fx.wait_for(|event| matches!(event, ProxyEvent::Checked { .. }))
        else {
            unreachable!()
        };
        assert_eq!(result.status, CheckStatus::SecretUnavailable);
    }

    #[test]
    fn manual_rotation() {
        let mut fx = fixture();
        let a = fx.add_proxy(ProxyKind::Http, 1001, None);
        let b = fx.add_proxy(ProxyKind::Http, 1002, None);
        fx.settings.proxy_mode = ProxyMode::Rotation;
        fx.start();
        assert_eq!(fx.service.state(&fx.settings)["current_id"], a);
        assert_eq!(fx.service.rotate_now().as_deref(), Some("proxy-1002"));
        assert_eq!(fx.service.state(&fx.settings)["current_id"], b);
        assert_eq!(fx.service.state(&fx.settings)["pool"], json!([a, b]));
        // Not in rotation mode: nothing to rotate.
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(a);
        fx.service.apply_settings(&fx.settings);
        assert_eq!(fx.service.rotate_now(), None);
    }

    #[test]
    fn shutdown_closes_open_connections() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let echo = fx.block_on(testkit::echo_server());
        fx.settings.proxy_engine = ProxyEngine::Always;
        fx.start();
        let port = fx.service.default_gateway_port().unwrap();
        let handle = fx.service.runtime_handle().unwrap();
        let authority = format!("127.0.0.1:{}", echo.port());
        let mut stream = handle.block_on(async {
            let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", port))
                .await
                .unwrap();
            stream
                .write_all(format!("CONNECT {authority} HTTP/1.1\r\n\r\n").as_bytes())
                .await
                .unwrap();
            read_head(&mut stream, MAX_HEAD_BYTES).await.unwrap();
            stream
        });
        assert_eq!(fx.service.router().open_tunnel_count(), 1);
        fx.service.shutdown();
        // The tunnel is gone and the port no longer accepts connections.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let mut probe = [0u8; 1];
            let read = tokio::time::timeout(Duration::from_secs(3), stream.read(&mut probe))
                .await
                .expect("closed at shutdown");
            assert!(matches!(read, Ok(0) | Err(_)));
        });
        drop(echo);
    }
}
