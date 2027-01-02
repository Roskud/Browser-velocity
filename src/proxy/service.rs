//! The proxy service as the rest of the browser sees it.
//!
//! Owns the router, the gateways (one per network context that needs one),
//! the network runtime and the supervisor that drives scheduled rotation and
//! re-checks proxies that went down. Nothing here runs unless a proxy
//! feature is in use: in direct mode no thread is started and the engine
//! talks to the network itself.

mod countries;
mod manager;
pub(super) use countries::region;

use std::{
    collections::{HashMap, HashSet},
    sync::{Arc, Mutex, RwLock, Weak},
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tokio::{sync::mpsc, task::JoinHandle};

use super::{
    config::{ProxyEngine, ProxyMode},
    gateway::{self, Gateway, GatewayOptions, PeerCheck},
    model::{hysteria2_notes, security_notes, vless_notes, CheckResult, CheckStatus, ProxyProfile},
    router::{self, Decision, HostProblem, Router, RouterEvent, Scope, SwitchReason, Via, Why},
    rules::{self, SiteRule},
    store::{self, Unusable},
    tester,
    upstream::{TlsSettings, Upstream},
};
use crate::{
    security::SecretVault,
    settings::{Settings, WebRtcPolicy},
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
    /// What happens to a connection: "direct", "proxy", "block", "system",
    /// "pac" or "paused" (held back until the restart). The UI puts it into
    /// words in the user's language.
    pub kind: &'static str,
    /// Why, where it matters: "rule", "local", "fallback", "failover",
    /// "pinned" or "restart" (in force only until the restart).
    pub why: Option<&'static str>,
    /// The proxy's own name, for "proxy".
    pub name: Option<String>,
    pub via_proxy: bool,
    /// Why the last connection to the host failed in the gateway, if it did.
    pub problem: Option<HostProblem>,
}

impl RouteSummary {
    /// The route for the page or popup that shows it: codes and the proxy's
    /// name, never English text.
    pub fn route_value(&self) -> Value {
        json!({ "kind": self.kind, "why": self.why, "name": self.name })
    }

    /// The problem for the page: its code and the proxy involved.
    pub fn problem_value(&self) -> Value {
        match &self.problem {
            Some(problem) => json!({ "code": problem.code, "proxy": problem.proxy }),
            None => Value::Null,
        }
    }
}

/// The default route in a few words for the route chip and the proxy
/// popup. `kind` says what it is - "proxy" (the proxy's `name`), "pool" (a
/// proxy per site, `pool` of them), "direct", "system", "pac", "blocked", or
/// "" while the route waits for a restart - and the UI puts it into words
/// in the user's language.
struct DefaultLabel {
    kind: &'static str,
    name: String,
    pool: usize,
}

impl DefaultLabel {
    fn of(kind: &'static str) -> Self {
        Self {
            kind,
            name: String::new(),
            pool: 0,
        }
    }
}

/// The route of one page where it differs from the default route.
struct PageRoute {
    route_id: Option<i64>,
    label: String,
    status: &'static str,
    proxied: bool,
    country: Option<String>,
    via: &'static str,
}

/// Everything loaded from the database, ready to be applied on the UI
/// thread.
pub struct ProxyData {
    profiles: Vec<ProxyProfile>,
    upstreams: HashMap<i64, Arc<Upstream>>,
    unusable: HashSet<i64>,
    rules: Vec<SiteRule>,
    subscriptions: Vec<super::subscriptions::Subscription>,
    subscription_pools: Vec<super::subscriptions::SavedPool>,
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
        subscriptions: super::subscriptions::list(conn)?,
        subscription_pools: super::subscriptions::list_pools(conn)?,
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
/// Coalesces bursts of OS interface-change notifications during Wi-Fi roaming
/// or sleep/wake into one session reset and re-probe sweep.
#[cfg(any(windows, test))]
const NETWORK_CHANGE_DEBOUNCE: Duration = Duration::from_secs(1);

#[cfg(any(windows, test))]
fn should_reset_network(last: &mut Option<Instant>, now: Instant) -> bool {
    if last.is_some_and(|prev| now.duration_since(prev) < NETWORK_CHANGE_DEBOUNCE) {
        return false;
    }
    *last = Some(now);
    true
}

struct Shared {
    router: Arc<Router>,
    tls: TlsSettings,
    db: Mutex<Option<Db>>,
    notifier: RwLock<Option<Notifier>>,
    rotation: RwLock<Option<RotationTimer>>,
    check_url: RwLock<String>,
    names: RwLock<HashMap<i64, String>>,
    upstreams: RwLock<HashMap<i64, Arc<Upstream>>>,
    /// Enabled proxy IDs mirrored for thread-safe network-change re-probing.
    enabled: RwLock<HashSet<i64>>,
    /// Timestamp of the last OS network-change reset (debounce guard).
    #[cfg(windows)]
    last_network_reset: Mutex<Option<Instant>>,
    /// Name of the proxy that most recently went down.
    last_down: Mutex<Option<String>>,
    checks: tokio::sync::Semaphore,
    network_changed: tokio::sync::watch::Sender<()>,
    /// Proxies to verify right away (a failover just moved onto them).
    verify: Mutex<Option<mpsc::UnboundedSender<InFlightGuard>>>,
    /// One reservation per proxy across both queues and active workers.
    in_flight: Arc<Mutex<HashSet<i64>>>,
}

struct InFlightGuard {
    in_flight: Arc<Mutex<HashSet<i64>>>,
    id: i64,
}

impl Drop for InFlightGuard {
    fn drop(&mut self) {
        self.in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.id);
    }
}

/// Error text used when repeated network changes exhaust a probe's budget.
const NETWORK_CHANGE_ABORT_DETAIL: &str = "network changed during the proxy check";

fn is_network_change_abort(result: &CheckResult) -> bool {
    !result.ok
        && result.status == CheckStatus::Timeout
        && result.error.as_deref() == Some(NETWORK_CHANGE_ABORT_DETAIL)
}

impl Shared {
    /// Join an existing check or enqueue a small reservation. Dropping the
    /// receiver also releases queued IDs without a reference cycle to Shared.
    fn request_probe(&self, tx: &mpsc::UnboundedSender<InFlightGuard>, id: i64) -> bool {
        if !self
            .in_flight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(id)
        {
            return !tx.is_closed();
        }
        tx.send(InFlightGuard {
            in_flight: self.in_flight.clone(),
            id,
        })
        .is_ok()
    }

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
    async fn check_proxy(self: Arc<Self>, guard: InFlightGuard) {
        let id = guard.id;
        let permit = self.checks.acquire().await;
        let mut network = self.network_changed.subscribe();
        let deadline = tokio::time::Instant::now() + CHECK_TIMEOUT;
        let mut restarted = false;
        let (upstream, result, health, persist) = loop {
            let upstream = self
                .upstreams
                .read()
                .ok()
                .and_then(|map| map.get(&id).cloned());
            let Some(upstream) = upstream else {
                break (
                    None,
                    CheckResult::failed(
                        CheckStatus::SecretUnavailable,
                        "the stored password cannot be read on this device; enter it again",
                        0,
                    ),
                    None,
                    true,
                );
            };
            let url = self
                .check_url
                .read()
                .map(|url| url.clone())
                .unwrap_or_default();
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                break (
                    None,
                    CheckResult::failed(
                        CheckStatus::Timeout,
                        NETWORK_CHANGE_ABORT_DETAIL,
                        CHECK_TIMEOUT.as_millis() as u32,
                    ),
                    None,
                    false,
                );
            }
            // Drop old sockets before retrying. Neither repeated notifications
            // nor waking up from sleep grant another full check timeout.
            let (result, health) = tokio::select! {
                biased;
                _ = network.changed() => {
                    restarted = true;
                    continue;
                }
                outcome = tester::probe(Some(&upstream), &url, &self.tls, remaining) => outcome,
            };
            if network.has_changed().unwrap_or(false) {
                drop(network.borrow_and_update());
                restarted = true;
                continue;
            }
            // A shortened attempt may have had only milliseconds to connect.
            let health = if restarted && result.status == CheckStatus::Timeout {
                None
            } else {
                health
            };
            break (Some(upstream), result, health, true);
        };
        drop(permit);
        if let (Some(probed), Some(healthy)) = (upstream.as_deref(), health) {
            self.router
                .mark_probed(probed, healthy, result.error.as_deref().unwrap_or(""));
        }
        if persist {
            let db = self.db.lock().ok().and_then(|db| db.clone());
            if let Some(db) = db {
                let stored = result.clone();
                db.execute("store proxy check", move |conn| {
                    store::record_check(conn, id, &stored)
                });
            }
        }
        drop(guard);
        self.notify(ProxyEvent::Checked {
            proxy_id: id,
            result: Box::new(result),
        });
    }

    /// Closes stale pooled Hysteria 2 QUIC sessions after sleep/wake or a
    /// network change and queues non-blocking re-probes for active proxies
    /// (deduplicated against probes already in flight).
    fn on_network_change(&self) {
        let closed_hy2 = super::hysteria2::client::reset_all();
        let marked_stale = self.router.mark_all_tunnels_stale();
        self.network_changed.send_replace(());
        let status = self.router.status();
        let traffic = self.router.traffic();
        let ids = {
            let enabled = self.enabled.read().ok();
            let upstreams = self.upstreams.read().ok();
            let in_flight = self.in_flight.lock().ok();
            active_probe_ids(
                &status,
                &traffic,
                |id| {
                    enabled.as_ref().is_some_and(|set| set.contains(&id))
                        && upstreams.as_ref().is_some_and(|map| map.contains_key(&id))
                },
                in_flight.as_deref(),
            )
        };
        let queued = if let Ok(verify) = self.verify.lock() {
            if let Some(tx) = verify.as_ref() {
                let mut count = 0usize;
                for id in ids {
                    if self.request_probe(tx, id) {
                        count += 1;
                    }
                }
                count
            } else {
                0
            }
        } else {
            0
        };
        if closed_hy2 > 0 || marked_stale > 0 || queued > 0 {
            tracing::info!(
                closed_hy2,
                marked_stale,
                queued,
                "network changed; reset pooled sessions, marked tunnels stale and queued re-probes"
            );
        }
    }
}

// Windows echoes an opaque token. Never expose a pointer to a Rust
// allocation: a delayed callback after failed cancellation must be harmless.
#[cfg(any(windows, test))]
fn watcher_registry() -> &'static Mutex<HashMap<usize, Weak<Shared>>> {
    static REGISTRY: std::sync::OnceLock<Mutex<HashMap<usize, Weak<Shared>>>> =
        std::sync::OnceLock::new();
    REGISTRY.get_or_init(Default::default)
}

#[cfg(any(windows, test))]
struct WatchToken(usize);

#[cfg(any(windows, test))]
impl WatchToken {
    fn register(shared: &Arc<Shared>) -> Option<Self> {
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        // Never reuse a token, even if a cancellation failed.
        let mut current = NEXT.load(Ordering::Relaxed);
        let id = loop {
            let next = current.checked_add(1)?;
            match NEXT.compare_exchange_weak(current, next, Ordering::Relaxed, Ordering::Relaxed) {
                Ok(prev) => break prev,
                Err(actual) => current = actual,
            }
        };
        watcher_registry()
            .lock()
            .ok()?
            .insert(id, Arc::downgrade(shared));
        Some(Self(id))
    }

    fn lookup(id: usize) -> Option<Arc<Shared>> {
        watcher_registry().lock().ok()?.get(&id)?.upgrade()
    }
}

#[cfg(any(windows, test))]
impl Drop for WatchToken {
    fn drop(&mut self) {
        watcher_registry()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.0);
    }
}

#[cfg(windows)]
struct NetworkWatcher {
    handle: windows::Win32::Foundation::HANDLE,
    token: Option<WatchToken>,
}

// SAFETY: the OS registration can be cancelled from another thread.
// The callback only upgrades a weak reference under the registry lock.
#[cfg(windows)]
unsafe impl Send for NetworkWatcher {}

#[cfg(windows)]
impl NetworkWatcher {
    fn start(shared: &Arc<Shared>) -> Option<Self> {
        use windows::Win32::{
            Foundation::{HANDLE, NO_ERROR},
            NetworkManagement::IpHelper::NotifyIpInterfaceChange,
            Networking::WinSock::AF_UNSPEC,
        };
        let token = WatchToken::register(shared)?;
        let mut handle = HANDLE::default();
        // SAFETY: Windows passes the opaque value through unchanged.
        // The callback never dereferences it. The output handle is live.
        let status = unsafe {
            NotifyIpInterfaceChange(
                AF_UNSPEC,
                Some(on_ip_interface_change),
                Some(std::ptr::without_provenance(token.0)),
                false,
                &mut handle,
            )
        };
        if status.0 != NO_ERROR.0 || handle.0.is_null() {
            tracing::warn!(code = status.0, "cannot register OS network-change watcher");
            return None;
        }
        Some(Self {
            handle,
            token: Some(token),
        })
    }
}

#[cfg(windows)]
impl Drop for NetworkWatcher {
    fn drop(&mut self) {
        use windows::Win32::NetworkManagement::IpHelper::CancelMibChangeNotify2;
        // Revoke first. Do not hold the registry lock while Windows drains
        // callbacks. A callback already in progress owns its own Arc.
        drop(self.token.take());
        // SAFETY: this watcher owns the successful registration.
        let status = unsafe { CancelMibChangeNotify2(self.handle) };
        if status.0 != windows::Win32::Foundation::NO_ERROR.0 {
            tracing::warn!(code = status.0, "could not cancel network watcher");
        }
    }
}

#[cfg(windows)]
unsafe extern "system" fn on_ip_interface_change(
    caller_context: *const core::ffi::c_void,
    _row: *const windows::Win32::NetworkManagement::IpHelper::MIB_IPINTERFACE_ROW,
    notification_type: windows::Win32::NetworkManagement::IpHelper::MIB_NOTIFICATION_TYPE,
) {
    use windows::Win32::NetworkManagement::IpHelper::MibInitialNotification;
    if caller_context.is_null() || notification_type.0 == MibInitialNotification.0 {
        return;
    }
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let Some(shared) = WatchToken::lookup(caller_context as usize) else {
            return;
        };
        let proceed = shared
            .last_network_reset
            .lock()
            .ok()
            .is_some_and(|mut last| should_reset_network(&mut last, Instant::now()));
        if proceed {
            shared.on_network_change();
        }
    }));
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

// Keep the full rotation pool in the router. The timer only needs
// the interval and a set of pre-parsed local minutes.
struct RotationTimer {
    interval: Duration,
    minutes: HashSet<u32>,
}

/// Drives everything time-based: scheduled rotation and re-checks.
async fn supervise(
    shared: Arc<Shared>,
    mut verify: mpsc::UnboundedReceiver<InFlightGuard>,
    mut manual: mpsc::UnboundedReceiver<InFlightGuard>,
) {
    let mut tick = tokio::time::interval(Duration::from_secs(1));
    tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut fired_minute: Option<u32> = None;
    let mut workers = tokio::task::JoinSet::new();
    loop {
        // Keep failover probes eligible during a bulk manual scan. Only
        // admitted jobs allocate a probe future and read the current route.
        let available = workers.len() < PARALLEL_CHECKS;
        tokio::select! {
            _ = tick.tick() => {}
            Some(ticket) = verify.recv(), if available => {
                workers.spawn(shared.clone().check_proxy(ticket));
                continue;
            }
            Some(ticket) = manual.recv(), if available => {
                workers.spawn(shared.clone().check_proxy(ticket));
                continue;
            }
            Some(result) = workers.join_next(), if !workers.is_empty() => {
                if let Err(error) = result {
                    tracing::warn!(%error, "proxy probe task failed");
                }
                continue;
            }
        }
        let timers = shared.rotation.read().ok().and_then(|guard| {
            let timer = guard.as_ref()?;
            let scheduled = if timer.minutes.is_empty() {
                None
            } else {
                let minute = local_minute_of_day();
                Some((minute, timer.minutes.contains(&minute)))
            };
            Some((timer.interval, scheduled))
        });
        if let Some((interval, scheduled)) = timers {
            if !interval.is_zero() && shared.router.since_last_switch() >= interval {
                shared.router.rotate(SwitchReason::Interval);
            }
            if let Some((minute, due)) = scheduled {
                if due && fired_minute != Some(minute) {
                    shared.router.rotate(SwitchReason::Schedule);
                }
                fired_minute = due.then_some(minute);
            } else {
                fired_minute = None;
            }
        } else {
            fired_minute = None;
        }
        let due = shared.router.due_for_retest();
        if !due.is_empty() {
            if let Ok(verify) = shared.verify.lock() {
                if let Some(tx) = verify.as_ref() {
                    for id in due {
                        shared.request_probe(tx, id);
                    }
                }
            }
        }
    }
}

fn active_probe_ids(
    status: &router::Status,
    traffic: &HashMap<Via, router::Traffic>,
    include: impl Fn(i64) -> bool,
    in_flight: Option<&HashSet<i64>>,
) -> Vec<i64> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    let mut push = |id: i64| {
        if in_flight.is_some_and(|set| set.contains(&id)) {
            return;
        }
        if include(id) && seen.insert(id) {
            out.push(id);
        }
    };
    if let Some(id) = status.current {
        push(id);
    }
    if let Some(id) = status.selected {
        push(id);
    }
    if status.mode == ProxyMode::Rotation {
        for &id in &status.pool {
            push(id);
        }
    }
    let mut used: Vec<i64> = traffic
        .keys()
        .filter_map(|via| match via {
            Via::Proxy(id) => Some(*id),
            Via::Direct => None,
        })
        .collect();
    used.sort_unstable();
    for id in used {
        push(id);
    }
    out
}

fn fnv(text: &str) -> u64 {
    text.bytes().fold(0xcbf2_9ce4_8422_2325u64, |hash, byte| {
        (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
    })
}

pub struct ProxyService {
    shared: Arc<Shared>,
    runtime: Option<tokio::runtime::Runtime>,
    manual_checks: Option<mpsc::UnboundedSender<InFlightGuard>>,
    background: Vec<JoinHandle<()>>,
    #[cfg(windows)]
    network_watcher: Option<NetworkWatcher>,
    /// Gateways by network context name. `None`: could not be started.
    gateways: HashMap<String, Option<Gateway>>,
    /// A loopback listener this run holds open, bound once at [`Self::start`]
    /// and used as the proxy address when a gateway is required but could
    /// not be started (see [`Self::blackhole_port`]).
    blackhole: Option<std::net::TcpListener>,
    vault: Option<Arc<dyn SecretVault>>,
    profiles: Vec<ProxyProfile>,
    profile_index: HashMap<i64, usize>,
    manager: manager::Manager,
    groups: std::sync::OnceLock<countries::GroupIndex>,
    unusable: HashSet<i64>,
    rules: Vec<SiteRule>,
    subscriptions: Vec<super::subscriptions::Subscription>,
    subscription_pools: Vec<super::subscriptions::SavedPool>,
    /// Subscriptions being fetched right now.
    refreshing: HashSet<i64>,
    /// Makes gateway ports stable per profile.
    seed: String,
    peer_check: Option<PeerCheck>,
    /// Proxies with a check in flight.
    checking: HashSet<i64>,
    /// How the engine of the default context reaches the network in this
    /// run. It is told once, when it starts, and cannot be told again:
    /// whatever the settings become, this is what the engine does until the
    /// browser is restarted.
    engine_network: NetworkMode,
    /// Whether that engine keeps WebRTC from sending around the proxy. Fixed
    /// at start as well.
    engine_webrtc_guarded: bool,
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
            rotation: RwLock::new(None),
            check_url: RwLock::new(crate::settings::DEFAULT_CHECK_URL.to_string()),
            names: RwLock::new(HashMap::new()),
            upstreams: RwLock::new(HashMap::new()),
            enabled: RwLock::new(HashSet::new()),
            #[cfg(windows)]
            last_network_reset: Mutex::new(None),
            last_down: Mutex::new(None),
            checks: tokio::sync::Semaphore::new(PARALLEL_CHECKS),
            network_changed: tokio::sync::watch::channel(()).0,
            verify: Mutex::new(None),
            in_flight: Arc::default(),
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
                                shared.request_probe(verify, to);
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
                                shared.request_probe(verify, proxy);
                            }
                        }
                    }
                }
            }
        }));
        ProxyService {
            shared,
            runtime: None,
            manual_checks: None,
            background: Vec::new(),
            #[cfg(windows)]
            network_watcher: None,
            gateways: HashMap::new(),
            blackhole: None,
            vault: None,
            profiles: Vec::new(),
            profile_index: HashMap::new(),
            manager: manager::Manager::default(),
            groups: std::sync::OnceLock::new(),
            unusable: HashSet::new(),
            rules: Vec::new(),
            subscriptions: Vec::new(),
            subscription_pools: Vec::new(),
            refreshing: HashSet::new(),
            seed: String::new(),
            // Where the owner of a connection can be determined, the
            // gateways serve this browser only.
            #[cfg(windows)]
            peer_check: Some(super::peer::browser_only()),
            #[cfg(not(windows))]
            peer_check: None,
            checking: HashSet::new(),
            engine_network: NetworkMode::Direct,
            engine_webrtc_guarded: false,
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
        if self.blackhole.is_none() {
            self.blackhole = std::net::TcpListener::bind(("127.0.0.1", 0))
                .inspect_err(|err| {
                    tracing::error!(
                        %err,
                        "cannot bind the fail-closed loopback listener; falling back to a fixed port number"
                    );
                })
                .ok();
        }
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
        if self.starts_with_gateway(settings) {
            self.ensure_gateway(DEFAULT_CONTEXT);
        }
        self.engine_network = self.default_network(settings);
        self.engine_webrtc_guarded = crate::webview::args::webrtc_is_guarded(
            &crate::webview::args::default_context_config(settings, self.engine_network.clone()),
        );
    }

    fn replace_profiles(&mut self, profiles: Vec<ProxyProfile>) {
        self.profile_index = profiles
            .iter()
            .enumerate()
            .map(|(i, p)| (p.id, i))
            .collect();
        self.profiles = profiles;
        self.manager.invalidate();
        self.groups.take();
    }

    /// The manager can patch one row without asking for the full state.
    pub fn check_event(&mut self, id: i64, result: &CheckResult) -> Value {
        let mut event = json!({"id": id, "result": result});
        if let Some(profile) = self.profile(id) {
            let (down, error) = self.shared.router.proxy_health(id);
            event["patch"] = json!({
                "down": down, "error": error, "checking": false,
                "reliability": profile.reliability,
                "reliability_percent": profile.reliability.percent(),
            });
        }
        if let Some(progress) = self.manager.complete(id, result) {
            event["progress"] = progress;
        }
        event
    }

    /// Applies proxies and rules loaded by [`load`].
    pub fn set_data(&mut self, data: ProxyData, settings: &Settings) {
        self.replace_profiles(data.profiles);
        self.unusable = data.unusable;
        self.rules = data.rules;
        self.subscriptions = data.subscriptions;
        self.subscription_pools = data.subscription_pools;
        let known: HashSet<i64> = self.subscriptions.iter().map(|s| s.id).collect();
        self.refreshing.retain(|id| known.contains(id));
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
        let enabled_ids: HashSet<i64> = self
            .profiles
            .iter()
            .filter(|p| p.enabled)
            .map(|p| p.id)
            .collect();
        // Close cached Hysteria 2 QUIC sessions for deleted/disabled/rotated keys.
        if super::hysteria2::client::has_slots() {
            let active_hy2: Vec<_> = self
                .shared
                .upstreams
                .read()
                .map(|upstreams| {
                    upstreams
                        .iter()
                        .filter(|(id, _)| enabled_ids.contains(*id))
                        .filter_map(|(_, u)| u.hysteria2.clone())
                        .collect()
                })
                .unwrap_or_default();
            super::hysteria2::client::evict_unused(&active_hy2);
        }
        if let Ok(mut enabled) = self.shared.enabled.write() {
            *enabled = enabled_ids;
        }
        if !self.checking.is_empty() {
            self.checking
                .retain(|id| self.profile_index.contains_key(id));
        }
        self.apply_settings(settings);
    }

    /// Re-reads proxy settings (mode, selection, kill switch, rotation,
    /// failover). Takes effect for new connections at once.
    pub fn apply_settings(&mut self, settings: &Settings) {
        if let Ok(mut rotation) = self.shared.rotation.write() {
            *rotation = (settings.proxy_mode == ProxyMode::Rotation).then(|| RotationTimer {
                interval: Duration::from_secs(u64::from(settings.proxy_rotation.interval_secs)),
                minutes: settings
                    .proxy_rotation
                    .schedule
                    .iter()
                    .filter_map(|entry| super::config::parse_schedule_time(entry))
                    .collect(),
            });
        }
        if let Ok(mut url) = self.shared.check_url.write() {
            *url = settings.proxy_check_url.clone();
        }
        // A proxy the user switched off can still be checked (the checks
        // read the full map), but routes nothing: to the router it is as
        // unusable as one whose password cannot be read, so a rule or a
        // tab that names it is refused rather than sent directly, and
        // rotation and failover pass it by.
        let count = self.profiles.len();
        let mut order = Vec::with_capacity(count);
        let mut groups = HashMap::with_capacity(count);
        let mut favorites = HashSet::new();
        let mut latency = HashMap::with_capacity(count);
        let mut upstreams = HashMap::with_capacity(count);
        {
            let all_upstreams = self.shared.upstreams.read().ok();
            for p in &self.profiles {
                order.push(p.id);
                groups.insert(p.id, p.group.clone());
                if p.favorite {
                    favorites.insert(p.id);
                }
                if let Some(ms) = p
                    .last_check
                    .as_ref()
                    .filter(|c| c.ok)
                    .and_then(|c| c.latency_ms)
                {
                    latency.insert(p.id, ms);
                }
                if p.enabled {
                    if let Some(upstream) = all_upstreams.as_ref().and_then(|map| map.get(&p.id)) {
                        upstreams.insert(p.id, upstream.clone());
                    }
                }
            }
        }
        let health = std::cell::OnceCell::new();
        let down = || {
            health
                .get_or_init(|| self.shared.router.down_ids())
                .as_slice()
        };
        let mut cached_pools = HashMap::<_, Arc<[i64]>>::new();
        let rule_pools = self
            .rules
            .iter()
            .filter(|rule| rule.enabled && rule.action == rules::RuleAction::Proxy)
            .filter_map(|rule| {
                let pool = rule.proxy_pool.as_ref()?;
                let members = cached_pools
                    .entry(pool)
                    .or_insert_with(|| self.rule_pool_ids(pool, down()).into());
                Some((rule.id, Arc::clone(members)))
            })
            .collect();
        let mut config = router::Config {
            mode: settings.proxy_mode,
            selected: settings.proxy_active_id,
            auto_country: None,
            kill_switch: settings.effective_kill_switch(),
            bypass_local: settings.proxy_bypass_lan,
            rules: rules::compile(&self.rules),
            rule_pools,
            order,
            groups,
            favorites,
            latency,
            proxies: upstreams,
            rotation: settings.proxy_rotation.clone(),
            failover: settings.proxy_failover.clone(),
        };
        if settings.proxy_mode == ProxyMode::Fixed {
            if let Some(key) = &settings.proxy_auto_country {
                let ids = self.ranked_ids(key, down());
                config.auto_country = Some(key.clone());
                config.selected = ids.first().copied();
                config.failover.enabled = true;
                config.failover.use_group = false;
                config.failover.backups = ids;
                // An empty country must not route via another provider or directly.
                self.shared.router.configure_country(config);
                return;
            }
        }
        self.shared.router.configure(config);
    }

    /// Do these settings ask for something only the gateway can do: a proxy
    /// for everything, or routes per site?
    pub fn needs_gateway(&self, settings: &Settings) -> bool {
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

    /// Is the gateway put in front of the default context when the browser
    /// starts with these settings?
    ///
    /// Also when nothing needs it yet but proxies or rules exist: the engine
    /// is told how to reach the network once, at start, so only a gateway
    /// that is already in place lets a proxy be turned on later without a
    /// restart - and without the time in between in which the settings say
    /// "proxy" and the engine still connects directly.
    pub fn starts_with_gateway(&self, settings: &Settings) -> bool {
        self.needs_gateway(settings)
            || (settings.proxy_mode == ProxyMode::Direct
                && (!self.profiles.is_empty() || !self.rules.is_empty()))
    }

    /// Do the settings promise something the engine of this run cannot
    /// deliver - a route it cannot take, or a mandatory proxy without the
    /// WebRTC guard that goes with it? Then they are in force only after a
    /// restart.
    pub fn restart_needed(&self, settings: &Settings) -> bool {
        self.route_mismatch(settings) || self.webrtc_gap(settings)
    }

    /// Would a restart change how the engine reaches the network, although
    /// nothing promised is missing? (The engine still guards WebRTC for a
    /// mandatory proxy that has been turned off since.)
    pub fn restart_wanted(&self, settings: &Settings) -> bool {
        self.restart_needed(settings)
            || (self.engine_webrtc_guarded
                && settings.webrtc_policy == WebRtcPolicy::Auto
                && !(settings.effective_kill_switch() && settings.proxy_mode.is_proxied()))
    }

    /// With the automatic WebRTC policy, a mandatory proxy also keeps WebRTC
    /// from sending UDP around it - provided the engine was started that
    /// way. Is that guard promised but missing in this run?
    fn webrtc_gap(&self, settings: &Settings) -> bool {
        settings.proxy_is_mandatory()
            && settings.webrtc_policy == WebRtcPolicy::Auto
            && !self.engine_webrtc_guarded
    }

    fn route_mismatch(&self, settings: &Settings) -> bool {
        match settings.proxy_mode {
            ProxyMode::System => self.engine_network != NetworkMode::System,
            ProxyMode::Pac if !settings.proxy_pac_url.is_empty() => {
                self.engine_network != NetworkMode::PacUrl(settings.proxy_pac_url.clone())
            }
            _ => match self.engine_network {
                // The gateway follows the settings at once.
                NetworkMode::Gateway { .. } => false,
                NetworkMode::Direct => self.needs_gateway(settings),
                // The engine is on the system proxy or a PAC script, and the
                // settings say something else.
                NetworkMode::System | NetworkMode::PacUrl(_) => true,
            },
        }
    }

    /// Is the default context held back until the restart?
    ///
    /// The settings forbid direct connections and name routes only the
    /// gateway can provide, but the engine of this run is not behind the
    /// gateway. It would go on connecting as it was started - directly, for
    /// one - so ordinary tabs are not loaded at all until the browser has
    /// been restarted. Tabs bound to a proxy have their own gateway and are
    /// not affected.
    ///
    /// The same holds when the engine is behind the gateway but was started
    /// without the WebRTC guard a mandatory proxy comes with: pages could
    /// send UDP from the computer's own address.
    pub fn route_paused(&self, settings: &Settings) -> bool {
        (settings.effective_kill_switch()
            && self.needs_gateway(settings)
            && !matches!(self.engine_network, NetworkMode::Gateway { .. }))
            || self.webrtc_gap(settings)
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
                    let (manual, requests) = mpsc::unbounded_channel();
                    self.manual_checks = Some(manual);
                    let _enter = runtime.enter();
                    self.background.push(tokio::spawn(supervise(
                        self.shared.clone(),
                        rx,
                        requests,
                    )));
                    self.background.push(gateway::spawn_reaper(
                        self.shared.router.clone(),
                        gateway::STALE_IDLE,
                    ));
                    drop(_enter);
                    #[cfg(windows)]
                    if self.network_watcher.is_none() {
                        self.network_watcher = NetworkWatcher::start(&self.shared);
                    }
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
        match context.strip_prefix("proxy:") {
            None => Scope::Default,
            Some(rest) => match rest.parse() {
                Ok(id) => Scope::Pinned(id),
                // A "proxy:"-prefixed context that fails to parse is not
                // the legitimate default context either - fail closed,
                // the same way `decide_with` already does for a real
                // pinned id that no longer exists, by pinning to one that
                // can never exist (ids are positive rowids) rather than
                // quietly serving it the shared default route.
                Err(_) => Scope::Pinned(-1),
            },
        }
    }

    /// The loopback port used as the proxy address when a gateway is
    /// required but could not be started - a listener this run itself
    /// binds and holds open at [`Self::start`], rather than a fixed port
    /// number trusted to happen to stay free, so "the engine then fails
    /// every connection instead of going direct" does not depend on
    /// nothing else on the machine having taken it in the meantime. Falls
    /// back to the fixed [`BLACKHOLE_PORT`] only if binding one of its own
    /// failed outright.
    fn blackhole_port(&self) -> u16 {
        self.blackhole
            .as_ref()
            .and_then(|listener| listener.local_addr().ok())
            .map(|addr| addr.port())
            .unwrap_or(BLACKHOLE_PORT)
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

    /// Network mode the default context's engine is started with under
    /// these settings. Asked once per run, right after [`Self::start`];
    /// whether later settings need a restart is [`Self::restart_needed`].
    pub fn default_network(&self, settings: &Settings) -> NetworkMode {
        match settings.proxy_mode {
            ProxyMode::System => NetworkMode::System,
            ProxyMode::Pac if !settings.proxy_pac_url.is_empty() => {
                NetworkMode::PacUrl(settings.proxy_pac_url.clone())
            }
            _ if self.starts_with_gateway(settings) => match self.gateways.get(DEFAULT_CONTEXT) {
                Some(Some(gateway)) => NetworkMode::Gateway {
                    port: gateway.port(),
                },
                // Required but not startable: fail closed.
                Some(None) => NetworkMode::Gateway {
                    port: self.blackhole_port(),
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
    /// Starts the front door in front of the contexts' gateways (an engine
    /// with one proxy for every page: `proxy::front`). Its port.
    pub fn start_front(&mut self) -> Option<u16> {
        let runtime = self.runtime()?.handle().clone();
        match super::front::start(&runtime) {
            Ok(port) => {
                tracing::info!(port, "the gateway's front door started");
                Some(port)
            }
            Err(err) => {
                tracing::error!(%err, "the gateway's front door could not start");
                None
            }
        }
    }

    pub fn context_network(&mut self, context: &str) -> NetworkMode {
        NetworkMode::Gateway {
            port: self
                .ensure_gateway(context)
                .unwrap_or_else(|| self.blackhole_port()),
        }
    }

    /// The UI thread has no timers of its own for the proxy machinery.
    pub fn next_deadline(&self) -> Option<Instant> {
        None
    }

    /// Closes stale pooled Hysteria 2 QUIC sessions after sleep/wake or a
    /// network change and queues non-blocking re-probes for active proxies
    /// (deduplicated against probes already in flight).
    pub fn on_network_change(&self) {
        self.shared.on_network_change();
    }

    pub fn shutdown(&mut self) {
        #[cfg(windows)]
        {
            self.network_watcher.take();
        }
        if let Ok(mut verify) = self.shared.verify.lock() {
            *verify = None;
        }
        self.manual_checks = None;
        self.checking.clear();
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
        self.profile_index.contains_key(&id)
    }

    pub fn profile(&self, id: i64) -> Option<&ProxyProfile> {
        self.profile_index.get(&id).map(|&i| &self.profiles[i])
    }

    /// Is this proxy switched on? (A proxy that does not exist is not.)
    pub fn is_enabled(&self, id: i64) -> bool {
        self.profile(id).is_some_and(|p| p.enabled)
    }

    /// Records at once that a proxy was switched on or off, ahead of the
    /// database write and the reload that follows it; the caller applies
    /// the settings again for the router to see it.
    pub fn mark_enabled(&mut self, id: i64, enabled: bool) {
        if let Some(&index) = self.profile_index.get(&id) {
            let profile = &mut self.profiles[index];
            profile.enabled = enabled;
            self.groups.take();
            self.manager.invalidate();
            if let Ok(mut set) = self.shared.enabled.write() {
                if enabled {
                    set.insert(id);
                } else {
                    set.remove(&id);
                }
            }
        }
    }

    pub fn profiles(&self) -> &[ProxyProfile] {
        &self.profiles
    }

    pub fn rules(&self) -> &[SiteRule] {
        &self.rules
    }

    pub fn subscriptions(&self) -> &[super::subscriptions::Subscription] {
        &self.subscriptions
    }

    /// Marks a subscription as being fetched; false if it already is (one
    /// fetch at a time per subscription).
    pub fn begin_refresh(&mut self, id: i64) -> bool {
        self.refreshing.insert(id)
    }

    pub fn end_refresh(&mut self, id: i64) {
        self.refreshing.remove(&id);
    }

    pub fn is_refreshing(&self, id: i64) -> bool {
        self.refreshing.contains(&id)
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
        if self.runtime().is_none() {
            return Vec::new();
        }
        let Some(tx) = &self.manual_checks else {
            return Vec::new();
        };
        let mut wanted = Vec::new();
        for &id in ids {
            if self.profile_index.contains_key(&id) && self.checking.insert(id) {
                if self.shared.request_probe(tx, id) {
                    wanted.push(id);
                } else {
                    self.checking.remove(&id);
                }
            }
        }
        wanted
    }

    /// Records a finished check in the cached list.
    pub fn on_checked(&mut self, id: i64, result: &CheckResult) {
        self.checking.remove(&id);
        if is_network_change_abort(result) {
            return;
        }
        if let Some(&index) = self.profile_index.get(&id) {
            let profile = &mut self.profiles[index];
            let window = store::RELIABILITY_WINDOW as u32;
            let reliability = &mut profile.reliability;
            if reliability.total >= window {
                // Already at the window: make room for this one result as
                // if the oldest of the `window` results had aged out of
                // it, instead of leaving `ok` pinned at its old value no
                // matter how many checks fail afterward.
                reliability.ok =
                    (u64::from(reliability.ok) * u64::from(window - 1) / u64::from(window)) as u32;
                reliability.total = window - 1;
            }
            reliability.total += 1;
            if result.ok {
                reliability.ok += 1;
            }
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

    /// Fetches the text behind a subscription address and hands it to
    /// `done`.
    ///
    /// The request takes the route a connection to that host would take
    /// under the current settings: directly, through the proxy in use, or -
    /// when the settings leave it no route - not at all.
    pub fn fetch_keys(
        &mut self,
        address: url::Url,
        trusted: Option<[u8; 32]>,
        device: Option<super::device::DeviceHeaders>,
        done: impl FnOnce(
                Result<
                    super::vless::subscription::FetchedSubscription,
                    super::vless::subscription::FetchError,
                >,
            ) + Send
            + 'static,
    ) {
        use super::vless::subscription::{self, FetchError};
        let unavailable = |detail: &str| {
            FetchError::Connect(super::upstream::ConnectError::new(
                super::upstream::FailureKind::Blocked,
                super::upstream::Stage::Proxy,
                detail,
            ))
        };
        let host = rules::normalize_destination(address.host_str().unwrap_or_default());
        let route = match self.shared.router.peek(Scope::Default, &host) {
            Decision::Direct { .. } => None,
            Decision::Proxy { upstream, .. } => Some(upstream),
            Decision::Block { why } => {
                done(Err(unavailable(why.message())));
                return;
            }
        };
        let Some(handle) = self.runtime_handle() else {
            done(Err(unavailable("the network runtime is not available")));
            return;
        };
        let tls = self.shared.tls.clone();
        handle.spawn(async move {
            done(
                subscription::fetch_with_meta(
                    &address,
                    route.as_deref(),
                    &tls,
                    trusted,
                    device.as_ref(),
                )
                .await,
            );
        });
    }

    /// Fetches a file for the browser itself (see [`super::download`]):
    /// every host on the way is reached the way the current settings reach
    /// it for ordinary tabs, or not at all. `done` runs as
    /// [`download_with`](Self::download_with) says.
    pub fn download(
        &mut self,
        address: url::Url,
        agent: &'static str,
        limit: usize,
        timeout: Duration,
        done: impl FnOnce(Result<Vec<u8>, super::download::DownloadError>) + Send + 'static,
    ) {
        self.download_in(DEFAULT_CONTEXT, address, agent, limit, timeout, done);
    }

    /// [`download`](Self::download) on behalf of a tab of the network
    /// context `context`, with what the tab itself holds (the text of its
    /// page, for the translator): every host on the way is reached the way
    /// that tab reaches it. For a tab bound to a proxy that is through that
    /// proxy or not at all - never the default route, and never directly.
    pub fn download_in(
        &mut self,
        context: &str,
        address: url::Url,
        agent: &'static str,
        limit: usize,
        timeout: Duration,
        done: impl FnOnce(Result<Vec<u8>, super::download::DownloadError>) + Send + 'static,
    ) {
        self.download_scoped(
            Self::scope_of(context),
            move |fetcher| async move { fetcher.get(&address, agent, limit, timeout).await },
            done,
        );
    }

    /// Fetches files for the browser itself (see [`super::download`]):
    /// `job` is given a fetcher that reaches every host on the way the way
    /// the current settings reach it for ordinary tabs, or not at all; what
    /// the job comes to is handed to `done`. A job may take several steps
    /// (ask where a file is, then fetch it).
    ///
    /// `done` runs on a thread of the network runtime, which also relays
    /// the connections of proxied tabs: whatever takes time - reading a
    /// package - it hands to a thread of its own.
    pub fn download_with<T, E, F>(
        &mut self,
        job: impl FnOnce(super::download::Fetcher) -> F,
        done: impl FnOnce(Result<T, E>) + Send + 'static,
    ) where
        F: std::future::Future<Output = Result<T, E>> + Send + 'static,
        T: Send + 'static,
        E: From<super::download::DownloadError> + Send + 'static,
    {
        self.download_scoped(Scope::Default, job, done);
    }

    /// [`download_with`](Self::download_with), every host on the way reached
    /// as connections of `scope` reach it.
    fn download_scoped<T, E, F>(
        &mut self,
        scope: Scope,
        job: impl FnOnce(super::download::Fetcher) -> F,
        done: impl FnOnce(Result<T, E>) + Send + 'static,
    ) where
        F: std::future::Future<Output = Result<T, E>> + Send + 'static,
        T: Send + 'static,
        E: From<super::download::DownloadError> + Send + 'static,
    {
        use super::download::{DownloadError, Fetcher};
        let Some(handle) = self.runtime_handle() else {
            return done(Err(DownloadError::Blocked(
                "the network runtime is not available".into(),
            )
            .into()));
        };
        let shared = self.shared.clone();
        let fetcher = Fetcher::new(
            move |host: &str| {
                let host = rules::normalize_destination(host);
                match shared.router.peek(scope, &host) {
                    Decision::Direct { .. } => Ok(None),
                    Decision::Proxy { upstream, .. } => Ok(Some(upstream)),
                    Decision::Block { why } => Err(why.message().to_string()),
                }
            },
            self.shared.tls.clone(),
        );
        let work = job(fetcher);
        handle.spawn(async move { done(work.await) });
    }

    /// Sends `body` with a `POST` by the route of ordinary tabs: through the
    /// proxy where the settings send them, and never around a mandatory one
    /// (see [`super::download::post`]). `done` hears the answer.
    #[allow(clippy::too_many_arguments)]
    pub fn post(
        &mut self,
        address: url::Url,
        agent: &'static str,
        limit: usize,
        timeout: Duration,
        content_type: &'static str,
        body: Vec<u8>,
        done: impl FnOnce(Result<Vec<u8>, super::download::DownloadError>) + Send + 'static,
    ) {
        self.download_scoped(
            Scope::Default,
            move |fetcher| async move {
                fetcher
                    .post(&address, agent, limit, timeout, content_type, &body)
                    .await
            },
            done,
        );
    }

    /// Fetches and verifies the installer of the latest release (see
    /// [`crate::update`]), by the same route as ordinary tabs. `done` hears
    /// the installer's name and bytes, or why it could not be had.
    ///
    /// Superseded in production by [`Self::fetch_update_to_file`] (which
    /// streams directly to disk); retained for compatibility.
    pub fn fetch_update(
        &mut self,
        deadline: Instant,
        done: impl FnOnce(Result<(String, Vec<u8>), crate::update::UpdateError>) + Send + 'static,
    ) {
        let Some(handle) = self.runtime_handle() else {
            return done(Err(crate::update::UpdateError::Network));
        };
        let shared = self.shared.clone();
        handle.spawn(async move {
            let route_for = |host: &str| {
                let host = rules::normalize_destination(host);
                match shared.router.peek(Scope::Default, &host) {
                    Decision::Direct { .. } => Ok(None),
                    Decision::Proxy { upstream, .. } => Ok(Some(upstream)),
                    Decision::Block { why } => Err(why.message().to_string()),
                }
            };
            let fetch =
                crate::update::fetch_and_verify_installer(&route_for, &shared.tls, deadline);
            done(
                tokio::time::timeout_at(deadline.into(), fetch)
                    .await
                    .unwrap_or(Err(crate::update::UpdateError::Timeout)),
            );
        });
    }

    /// Streams and verifies the installer of the latest release directly to
    /// `dest` (see [`crate::update::fetch_and_verify_installer_to_file`]), by
    /// the same route as ordinary tabs. Removes `dest` on any error or
    /// checksum mismatch.
    pub fn fetch_update_to_file(
        &mut self,
        dest: std::path::PathBuf,
        deadline: Instant,
        done: impl FnOnce(Result<(String, u64), crate::update::UpdateError>) + Send + 'static,
    ) {
        let Some(handle) = self.runtime_handle() else {
            return done(Err(crate::update::UpdateError::Network));
        };
        let shared = self.shared.clone();
        handle.spawn(async move {
            let route_for = |host: &str| {
                let host = rules::normalize_destination(host);
                match shared.router.peek(Scope::Default, &host) {
                    Decision::Direct { .. } => Ok(None),
                    Decision::Proxy { upstream, .. } => Ok(Some(upstream)),
                    Decision::Block { why } => Err(why.message().to_string()),
                }
            };
            let fetch = crate::update::fetch_and_verify_installer_to_file(
                &route_for,
                &shared.tls,
                deadline,
                &dest,
            );
            let result = tokio::time::timeout_at(deadline.into(), fetch)
                .await
                .unwrap_or(Err(crate::update::UpdateError::Timeout));
            if result.is_err() {
                let _ = std::fs::remove_file(&dest);
            }
            done(result);
        });
    }

    /// Fetches only the changed files of the latest release (see
    /// [`crate::update::fetch_delta`]) the way the browser's own traffic
    /// goes; `done` runs on the network runtime.
    pub fn fetch_update_delta(
        &mut self,
        deadline: Instant,
        dir: std::path::PathBuf,
        done: impl FnOnce(Result<crate::update::DeltaFiles, crate::update::UpdateError>)
            + Send
            + 'static,
    ) {
        let Some(handle) = self.runtime_handle() else {
            return done(Err(crate::update::UpdateError::Network));
        };
        let shared = self.shared.clone();
        handle.spawn(async move {
            let route_for = |host: &str| {
                let host = rules::normalize_destination(host);
                match shared.router.peek(Scope::Default, &host) {
                    Decision::Direct { .. } => Ok(None),
                    Decision::Proxy { upstream, .. } => Ok(Some(upstream)),
                    Decision::Block { why } => Err(why.message().to_string()),
                }
            };
            let fetch = crate::update::fetch_delta(&route_for, &shared.tls, deadline, dir);
            done(
                tokio::time::timeout_at(deadline.into(), fetch)
                    .await
                    .unwrap_or(Err(crate::update::UpdateError::Timeout)),
            );
        });
    }

    fn gateway_running(&self) -> bool {
        self.default_gateway_port().is_some()
    }

    /// Short description of the default route as it is right now, and its
    /// status.
    fn default_label(
        &self,
        settings: &Settings,
        status: router::RouteStatus,
    ) -> (DefaultLabel, &'static str) {
        if self.restart_needed(settings) {
            // The settings were changed during this run; the engine still
            // reaches the network the way it was started. Whatever the
            // settings name is not what happens, so it is not what is shown.
            return (DefaultLabel::of(""), "restart");
        }
        match settings.proxy_mode {
            ProxyMode::Direct => (DefaultLabel::of("direct"), "ok"),
            ProxyMode::System => (DefaultLabel::of("system"), "ok"),
            ProxyMode::Pac => (DefaultLabel::of("pac"), "ok"),
            ProxyMode::Fixed | ProxyMode::Rotation => {
                if !self.gateway_running() || status.blocked {
                    // Needed, but it could not be started, or no proxy is
                    // left: nothing gets out.
                    return (DefaultLabel::of("blocked"), "blocked");
                }
                if status.direct_fallback {
                    return (DefaultLabel::of("direct"), "fallback");
                }
                let sticky = settings.proxy_mode == ProxyMode::Rotation
                    && settings.proxy_rotation.sticky_per_site;
                let pool_label =
                    settings
                        .proxy_auto_country
                        .as_ref()
                        .and_then(|(subscription, key, _)| {
                            self.subscription_pools
                                .iter()
                                .find(|pool| pool.subscription == *subscription && pool.key == *key)
                                .map(|pool| pool.label.as_str())
                                .filter(|label| !label.is_empty() && !label.contains("://"))
                        });
                let label = if let Some(name) = pool_label {
                    DefaultLabel {
                        name: name.to_owned(),
                        ..DefaultLabel::of("proxy")
                    }
                } else if sticky {
                    DefaultLabel {
                        pool: status.pool_size,
                        ..DefaultLabel::of("pool")
                    }
                } else {
                    DefaultLabel {
                        name: self.shared.name(status.current).unwrap_or_default(),
                        ..DefaultLabel::of("proxy")
                    }
                };
                (label, if status.failed_over { "failover" } else { "ok" })
            }
        }
    }

    /// Where the page shown in `tab` goes when that differs from the default
    /// route: a site rule decides for its host, a local address is reached
    /// without the proxy, or - with a proxy per site - the host has a proxy
    /// of its own. `None` when the default label already says it, and for
    /// tabs that show no web page.
    fn page_route(&self, settings: &Settings, tab: &Tab) -> Option<PageRoute> {
        if !crate::navigation::is_web_url(&tab.url)
            || self.restart_needed(settings)
            || !self.gateway_running()
        {
            // Without the gateway the engine reaches the network by itself
            // and no rule is consulted.
            return None;
        }
        let host = rules::normalize_destination(&crate::navigation::host_of(&tab.url));
        let through = |upstream: &Upstream, via: &'static str, status: &'static str| PageRoute {
            route_id: Some(upstream.id),
            label: upstream.name.clone(),
            status: if self.shared.router.proxy_down(upstream.id) {
                "down"
            } else {
                status
            },
            proxied: true,
            country: self.profile(upstream.id).and_then(reported_country),
            via,
        };
        let direct = |via: &'static str| PageRoute {
            route_id: None,
            label: String::new(),
            status: "ok",
            proxied: false,
            country: None,
            via,
        };
        match self.shared.router.peek(Scope::Default, &host) {
            Decision::Proxy {
                upstream,
                why: Why::Rule(_),
            } => Some(through(&upstream, "rule", "ok")),
            // With a proxy per site the default label only counts the pool.
            Decision::Proxy {
                upstream,
                why: Why::Rotation,
            } if settings.proxy_rotation.sticky_per_site => Some(through(&upstream, "site", "ok")),
            Decision::Direct { why: Why::Rule(_) } => Some(direct("rule")),
            Decision::Direct { why: Why::Local }
                if matches!(settings.proxy_mode, ProxyMode::Fixed | ProxyMode::Rotation) =>
            {
                Some(direct("local"))
            }
            Decision::Block {
                why: router::BlockWhy::Rule(_),
            } => Some(PageRoute {
                route_id: None,
                label: String::new(),
                status: "blocked",
                proxied: false,
                country: None,
                via: "rule",
            }),
            Decision::Block {
                why: router::BlockWhy::RuleProxyUnavailable(rule),
            } => {
                // Switched off by the user is a state of its own: the proxy
                // is still there, and switching it on lets the site out.
                let matched_rule = self.rules.iter().find(|candidate| candidate.id == rule);
                if matched_rule.is_some_and(|rule| rule.proxy_pool.is_some()) {
                    return Some(PageRoute {
                        route_id: None,
                        label: String::new(),
                        status: "blocked",
                        proxied: false,
                        country: None,
                        via: "rule_proxy_missing",
                    });
                }
                let proxy = matched_rule
                    .and_then(|rule| rule.proxy_id)
                    .and_then(|id| self.profile(id));
                let disabled = proxy.filter(|p| !p.enabled);
                Some(PageRoute {
                    route_id: None,
                    label: disabled.map(|p| p.name.clone()).unwrap_or_default(),
                    status: "blocked",
                    proxied: false,
                    country: None,
                    via: if disabled.is_some() {
                        "rule_proxy_disabled"
                    } else {
                        "rule_proxy_missing"
                    },
                })
            }
            _ => None,
        }
    }

    /// The route chip of the toolbar: how the page of the active tab is
    /// reached. Resources a page loads from other hosts follow the rules of
    /// those hosts; the chip speaks for the page itself.
    pub fn chip(&self, settings: &Settings, active: Option<&Tab>) -> Value {
        let tab_proxy = active.and_then(Tab::proxy_id);
        let mut via = None;
        let mut route_id = tab_proxy;
        let (label, status, proxied, country) = match tab_proxy {
            Some(id) => {
                let profile = self.profile(id);
                let down = self.shared.router.proxy_down(id);
                (
                    DefaultLabel {
                        name: profile.map(|p| p.name.clone()).unwrap_or_default(),
                        ..DefaultLabel::of("proxy")
                    },
                    if profile.is_none_or(|p| !p.enabled) || self.unusable.contains(&id) {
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
            None => match active.and_then(|tab| self.page_route(settings, tab)) {
                Some(page) => {
                    route_id = page.route_id;
                    via = Some(page.via);
                    let kind = if page.proxied {
                        "proxy"
                    } else if page.status == "blocked" {
                        "blocked"
                    } else {
                        "direct"
                    };
                    let label = DefaultLabel {
                        name: page.label,
                        ..DefaultLabel::of(kind)
                    };
                    (label, page.status, page.proxied, page.country)
                }
                None => {
                    let routing = self.shared.router.route_status();
                    let (label, status) = self.default_label(settings, routing);
                    let current = routing.current;
                    // Until the restart nothing is proxied, whatever is
                    // selected.
                    let in_force = status != "restart";
                    if in_force && settings.proxy_mode.is_proxied() {
                        route_id = current;
                    }
                    (
                        label,
                        status,
                        in_force && settings.proxy_mode.is_proxied(),
                        current
                            .filter(|_| in_force)
                            .and_then(|id| self.profile(id))
                            .and_then(reported_country),
                    )
                }
            },
        };
        // A tab bound to a proxy never connects any other way. For the
        // default route, "no direct connections" is shown only while that is
        // what really happens - and never next to a page that is itself
        // reached directly.
        let default_route = tab_proxy.is_none();
        let page_is_direct = via.is_some() && !proxied && status == "ok";
        let mandatory = !default_route
            || (settings.proxy_is_mandatory() && status != "restart" && !page_is_direct);
        json!({
            // The proxy's name; `label_kind` says what to show without one.
            "label": label.name,
            "label_kind": label.kind,
            "pool_size": label.pool,
            "mode": settings.proxy_mode,
            "proxied": proxied,
            "status": status,
            "kill_switch": mandatory,
            // Ordinary tabs are not loaded until the browser is restarted.
            "paused": default_route && self.route_paused(settings),
            "country": country,
            "tab_proxy": tab_proxy.is_some(),
            "route_id": route_id,
            // Why the page's route differs from the default one: "rule" (a
            // site rule), "rule_proxy_missing" (a rule whose proxy is gone),
            // "local" (a local address) or "site" (the proxy of this site in
            // a rotation with a proxy per site).
            "via": via,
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
        let problem = self.shared.router.problem_for(&host);
        let scope = match tab.and_then(Tab::proxy_id) {
            Some(id) => Scope::Pinned(id),
            None => Scope::Default,
        };
        let summary = |kind, why, via_proxy, problem| RouteSummary {
            kind,
            why,
            name: None,
            via_proxy,
            problem,
        };
        if scope == Scope::Default && self.restart_needed(settings) {
            // What the engine does until the restart, not what is selected.
            return if self.route_paused(settings) {
                summary("paused", None, false, problem)
            } else {
                let kind = match self.engine_network {
                    NetworkMode::System => "system",
                    NetworkMode::PacUrl(_) => "pac",
                    _ => "direct",
                };
                summary(kind, Some("restart"), false, problem)
            };
        }
        let through_gateway = scope != Scope::Default || self.gateway_running();
        if !through_gateway {
            let kind = match settings.proxy_mode {
                ProxyMode::System => "system",
                ProxyMode::Pac => "pac",
                _ => "direct",
            };
            return summary(kind, None, settings.proxy_mode == ProxyMode::Pac, problem);
        }
        match self.shared.router.peek(scope, &host) {
            Decision::Direct { why } => {
                let why = match why {
                    Why::Rule(_) => Some("rule"),
                    Why::Local => Some("local"),
                    Why::DirectFallback => Some("fallback"),
                    _ => None,
                };
                summary("direct", why, false, problem)
            }
            Decision::Proxy { upstream, why } => {
                let why = match why {
                    Why::Rule(_) => Some("rule"),
                    Why::Failover => Some("failover"),
                    Why::Pinned => Some("pinned"),
                    _ => None,
                };
                RouteSummary {
                    name: Some(upstream.name.clone()),
                    ..summary("proxy", why, true, problem)
                }
            }
            Decision::Block { why } => summary(
                "block",
                None,
                false,
                problem.or_else(|| {
                    Some(HostProblem {
                        code: why.code().to_string(),
                        message: why.message().to_string(),
                        proxy: None,
                    })
                }),
            ),
        }
    }

    fn rule_pool_label<'a>(&'a self, subscription_id: i64, code: &'a str) -> Option<&'a str> {
        if code.len() == 2 && code.bytes().all(|c| c.is_ascii_uppercase()) {
            return Some(code);
        }
        self.subscription_pools
            .iter()
            .find(|pool| pool.subscription == subscription_id && pool.key == code)
            .map(|pool| pool.label.as_str())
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
        let matched_rule = rule.and_then(|id| self.rules.iter().find(|r| r.id == id));
        let pool = matched_rule
            .and_then(|rule| rule.proxy_pool.as_ref())
            .map(|pool| json!({ "label": self.rule_pool_label(pool.subscription_id, &pool.code) }));
        let (pattern_first, pattern_count) = matched_rule
            .map(|r| {
                let mut iter = rules::rule_patterns(&r.pattern);
                let first = iter.next().map(str::to_owned);
                let count = usize::from(first.is_some()) + iter.count();
                (first, count)
            })
            .unwrap_or((None, 0));
        json!({
            "host": normalized,
            "route": kind,
            "proxy": proxy,
            "proxy_pool": pool,
            "why": why,
            "rule_id": rule,
            "pattern_first": pattern_first,
            "pattern_count": pattern_count,
        })
    }

    /// Reused by the rule editor, quick switch and delete dialog. Missing
    /// keys stay selectable but are never suggested for another site's rule.
    fn replacement_order(&self, down: &[i64]) -> Value {
        let mut order = Vec::with_capacity(self.profiles.len());
        let mut usable = 0;
        for p in &self.profiles {
            let check = p.last_check.as_ref();
            let rank = if !p.enabled {
                4
            } else if down.binary_search(&p.id).is_ok() {
                3
            } else if self.unusable.contains(&p.id) || p.subscription_missing {
                2
            } else if self.checking.contains(&p.id) {
                1
            } else {
                match check {
                    None => 1,
                    Some(c) if c.ok => 0,
                    Some(c)
                        if matches!(
                            c.status,
                            CheckStatus::BadResponse
                                | CheckStatus::TargetUnreachable
                                | CheckStatus::TargetBlocked
                        ) =>
                    {
                        1
                    }
                    Some(_) => 2,
                }
            };
            if rank <= 1 {
                usable += 1;
            }
            let ms = check
                .filter(|c| c.ok)
                .and_then(|c| c.latency_ms)
                .unwrap_or(u32::MAX);
            order.push(((rank, ms, !p.favorite), p.id));
        }
        // Stable ties retain the order chosen by dragging rows.
        order.sort_by_key(|row| row.0);
        let ids: Vec<_> = order.into_iter().map(|(_, id)| id).collect();
        let recommended = ids.first().copied().filter(|_| usable > 0);
        json!({"ids":ids,"usable":usable,"recommended":recommended})
    }

    /// State for the proxy popup and the Proxy Manager page. Contains no
    /// credentials: user names are included (they are shown in the list),
    /// passwords never leave the vault path.
    pub fn state(&self, settings: &Settings) -> Value {
        self.manager_state(settings, false)
    }

    pub fn manager_state(&self, settings: &Settings, indexed: bool) -> Value {
        let mut traffic_ids = Vec::new();
        let status = self.shared.router.status();
        let traffic = self.shared.router.traffic();
        let (label, state) = self.default_label(settings, (&status).into());
        // Index subscription membership while visiting the profiles once.
        #[derive(Default)]
        struct Members {
            ids: Vec<i64>,
            missing: Vec<i64>,
        }
        let mut membership: HashMap<i64, Members> = HashMap::new();
        let upstreams_guard = self.shared.upstreams.read().ok();
        let proxies: Vec<Value> = self
            .profiles
            .iter()
            .map(|profile| {
                if let Some(subscription) = profile.subscription_id {
                    let members = membership.entry(subscription).or_default();
                    members.ids.push(profile.id);
                    if profile.subscription_missing {
                        members.missing.push(profile.id);
                    }
                }
                let mut value = if indexed {
                    manager::profile_row(profile)
                } else {
                    serde_json::to_value(profile).unwrap_or(Value::Null)
                };
                let totals = traffic
                    .get(&Via::Proxy(profile.id))
                    .copied()
                    .unwrap_or_default();
                if let Some(object) = value.as_object_mut() {
                    // Router::status returns sorted ids. Only a down proxy
                    // can have an error to fetch under the health lock.
                    let down = status.down.binary_search(&profile.id).is_ok();
                    for (key, flag) in [
                        ("down", down),
                        ("password_unreadable", self.unusable.contains(&profile.id)),
                        ("checking", self.checking.contains(&profile.id)),
                    ] {
                        if !indexed || flag {
                            object.insert(key.into(), flag.into());
                        }
                    }
                    if !indexed {
                        let error = if down {
                            self.shared.router.proxy_error(profile.id)
                        } else {
                            None
                        };
                        object.insert("error".into(), error.into());
                        object.insert("is_key".into(), profile.kind.is_key().into());
                        object.insert(
                            "reliability_percent".into(),
                            json!(profile.reliability.percent()),
                        );
                    }
                    if !indexed || totals.connections > 0 || totals.failures > 0 {
                        if indexed {
                            traffic_ids.push(profile.id);
                        }
                        object.insert("traffic".into(), json!(totals));
                    }
                    // Manual proxy editors already use the per-kind defaults.
                    if indexed && !profile.kind.is_key() {
                        return value;
                    }
                    let upstream = if profile.kind.is_key() {
                        upstreams_guard
                            .as_ref()
                            .and_then(|map| map.get(&profile.id))
                            .map(Arc::as_ref)
                    } else {
                        None
                    };
                    let notes = match upstream {
                        Some(Upstream {
                            vless: Some(config),
                            ..
                        }) => vless_notes(config),
                        Some(Upstream {
                            hysteria2: Some(config),
                            ..
                        }) => hysteria2_notes(config),
                        _ => security_notes(profile.kind, profile.has_auth()),
                    };
                    // Under a name of their own: "notes" is the user's
                    // own note about the proxy.
                    object.insert("safety".into(), json!(notes));
                }
                value
            })
            .collect();
        drop(upstreams_guard);
        let groups: Vec<_> = self.group_counts().keys().collect();
        let mut reply = json!({
            "auto_country": settings.proxy_auto_country,
            "mode": settings.proxy_mode,
            "active_id": settings.proxy_active_id,
            "current_id": status.current,
            "kill_switch": settings.proxy_kill_switch,
            "connect_on_start": settings.proxy_connect_on_start,
            "engine": settings.proxy_engine,
            "bypass_lan": settings.proxy_bypass_lan,
            "pac_url": settings.proxy_pac_url,
            "check_url": settings.proxy_check_url,
            "rotation": settings.proxy_rotation,
            "failover": settings.proxy_failover,
            "label": label.name,
            "label_kind": label.kind,
            "pool_size": label.pool,
            "status": state,
            "failed_over": status.failed_over,
            "blocked": status.blocked,
            "direct_fallback": status.direct_fallback,
            "pool": status.pool,
            "open_connections": status.open_tunnels,
            "direct_traffic": traffic.get(&Via::Direct).copied().unwrap_or_default(),
            "gateway": {
                "running": self.gateway_running(),
                "wanted": self.needs_gateway(settings),
                "port": self.default_gateway_port(),
            },
            "restart_needed": self.restart_needed(settings),
            "paused": self.route_paused(settings),
            "groups": groups,
            "rules": self.rules,
        });
        let subscriptions = self
            .subscriptions
            .iter()
            .map(|subscription| {
                let mut value = serde_json::to_value(subscription).unwrap_or(Value::Null);
                if let Some(object) = value.as_object_mut() {
                    let members = membership.remove(&subscription.id).unwrap_or_default();
                    object.insert("key_ids".into(), json!(members.ids));
                    object.insert("missing_ids".into(), json!(members.missing));
                    object.insert(
                        "refreshing".into(),
                        self.refreshing.contains(&subscription.id).into(),
                    );
                }
                value
            })
            .collect();
        reply["subscriptions"] = Value::Array(subscriptions);
        reply["proxies"] = Value::Array(proxies);
        reply["countries"] = Value::Array(self.country_state(settings, &status, false).0);
        reply["replacements"] = self.replacement_order(&status.down);
        if indexed {
            reply["group_counts"] = json!(self.group_counts());
            reply["traffic_ids"] = json!(traffic_ids);
            reply["filter_rev"] = self.manager_revision().into();
            reply["display_ids"] = json!(self.filtered_ids("", "", false));
        }
        reply
    }

    /// The toolbar switcher never needs the manager's rules, traffic,
    /// connection details, user notes or full check history.
    pub fn quick_state(&self, settings: &Settings, site: Value, page: Value) -> Value {
        let status = self.shared.router.status();
        let (label, state) = self.default_label(settings, (&status).into());
        let (countries, grouped) = self.country_state(settings, &status, true);
        let selected = settings.proxy_active_id.filter(|_| {
            settings.proxy_mode == ProxyMode::Fixed && settings.proxy_auto_country.is_none()
        });
        let current = status.current.and_then(|id| self.profile(id));
        let expires: HashMap<_, _> = self
            .subscriptions
            .iter()
            .filter_map(|s| s.expire.map(|time| (s.id, time)))
            .collect();
        let row = |profile: &ProxyProfile| {
            let check = profile.last_check.as_ref();
            json!({
                "id": profile.id, "name": profile.name, "favorite": profile.favorite,
                "selected": Some(profile.id) == selected,
                "expire": profile.subscription_id.and_then(|id| expires.get(&id)),
                "last_check": check.map(|c| json!({
                    "country": c.country, "ok": c.ok, "latency_ms": c.latency_ms
                })),
            })
        };
        // Include all enabled favorites, fill up to twelve, and keep the
        // selected profile visible even when it falls outside the shortlist.
        let mut favorites = Vec::new();
        let mut others = Vec::new();
        let mut choices = Vec::new();
        let need_choices =
            site["rules_apply"] == true && site["bound"] != true && site["rule"].is_null();
        let mut selected_visible = false;
        for favorite in [true, false] {
            for profile in self
                .profiles
                .iter()
                .filter(|p| p.enabled && !p.subscription_missing && p.favorite == favorite)
            {
                // A site rule stores the group, not today's fastest member.
                if need_choices
                    && !grouped.contains(&profile.id)
                    && !self.unusable.contains(&profile.id)
                {
                    choices.push(json!({"id": profile.id, "name": profile.name}));
                }
                if grouped.contains(&profile.id) && Some(profile.id) != selected {
                    continue;
                }
                if favorite || favorites.len() + others.len() < 12 {
                    selected_visible |= Some(profile.id) == selected;
                    if favorite {
                        favorites.push(row(profile));
                    } else {
                        others.push(row(profile));
                    }
                }
            }
        }
        if !selected_visible {
            if let Some(profile) = selected
                .and_then(|id| self.profile(id))
                .filter(|p| !p.subscription_missing)
            {
                if profile.favorite {
                    favorites.push(row(profile));
                } else {
                    others.push(row(profile));
                }
            }
        }
        let target = &site["rule"];
        let rule_name = target["proxy_id"]
            .as_i64()
            .and_then(|id| self.profile(id))
            .map(|p| p.name.as_str())
            .or_else(|| {
                let pool = &target["proxy_pool"];
                let source = pool["subscription_id"].as_i64()?;
                let code = pool["code"].as_str()?;
                self.rule_pool_label(source, code)
            });
        json!({
            "mode": settings.proxy_mode, "status": state,
            "paused": self.route_paused(settings),
            "label": label.name, "label_kind": label.kind, "pool_size": label.pool,
            "protected": settings.proxy_is_mandatory()
                && !matches!(state, "restart" | "fallback"),
            "current": current.map(|p| json!({"id":p.id, "host":p.host, "port":p.port, "kind":p.kind})),
            "can_rotate": self.profiles.len() > 1, "pool_count": status.pool.len(),
            "remaining": self.profiles.len().saturating_sub(favorites.len() + others.len()),
            "countries": countries, "favorites": favorites, "others": others, "choices": choices,
            "site": site, "page": page, "rule_name": rule_name,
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

    #[test]
    fn auto_country_ranks_after_probes_and_never_uses_an_unrelated_backup() {
        let mut fx = fixture();
        let ids: Vec<_> = (8800..8806)
            .map(|p| fx.add_proxy(ProxyKind::Http, p, None))
            .collect();
        fx.reload();
        for p in &mut fx.service.profiles {
            p.name = if p.id == ids[2] {
                "🇫🇷 France"
            } else {
                "🇩🇪 Germany"
            }
            .into();
            p.subscription_id = Some(if p.id == ids[3] { 2 } else { 1 });
            p.subscription_missing = p.id == ids[4];
            p.enabled = p.id != ids[5];
        }
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_kill_switch = false;
        fx.settings.proxy_active_id = Some(ids[0]);
        fx.settings.proxy_auto_country = Some((1, "DE".into(), 0));
        assert!(fx.settings.proxy_is_mandatory());
        fx.settings.proxy_failover.backups = vec![ids[2], ids[3]];
        fx.service.apply_settings(&fx.settings);
        assert_eq!(fx.service.shared.router.status().current, Some(ids[0]));
        fx.service.checking.extend([ids[0], ids[1]]);
        for (index, ms) in [(1, 25), (0, 95)] {
            let mut check = CheckResult::failed(CheckStatus::Refused, "test", 0);
            check.ok = true;
            check.status = CheckStatus::Ok;
            check.latency_ms = Some(ms);
            fx.service.on_checked(ids[index], &check);
            fx.service.finish_country_check(&fx.settings, ids[index]);
            if index == 1 {
                assert_eq!(fx.service.shared.router.status().current, Some(ids[0]));
            }
        }
        let state = fx.service.state(&fx.settings);
        assert_eq!(state["current_id"], ids[1]);
        assert_eq!(state["countries"][0]["ids"], json!([ids[1], ids[0]]));
        assert_eq!(state["countries"][0]["ms"], 25);
        let popup = fx
            .service
            .quick_state(&fx.settings, Value::Null, Value::Null);
        assert!(popup["countries"][0]["ids"].is_null());
        assert_eq!(popup["countries"][0]["selected"], true);
        assert_eq!(popup["countries"][0]["id"], ids[1]);
        assert_eq!(popup["countries"][0]["suffix"], "#1");
        assert!(popup["countries"][1]["suffix"].is_null());
        assert_eq!(state["countries"][2]["suffix"], "#2");
        // A subsequent latency sample should not switch a healthy connection.
        let mut check = CheckResult::failed(CheckStatus::Refused, "test", 0);
        check.ok = true;
        check.status = CheckStatus::Ok;
        check.latency_ms = Some(5);
        fx.service.on_checked(ids[0], &check);
        fx.service.finish_country_check(&fx.settings, ids[0]);
        assert_eq!(fx.service.shared.router.status().current, Some(ids[1]));
        fx.service.shared.router.mark_checked(ids[1], false, "down");
        assert_eq!(fx.service.shared.router.status().current, Some(ids[0]));
        fx.service.shared.router.mark_checked(ids[0], false, "down");
        assert!(fx.service.shared.router.status().blocked);
        fx.service
            .profiles
            .iter_mut()
            .find(|p| p.id == ids[1])
            .unwrap()
            .enabled = false;
        fx.service.apply_settings(&fx.settings);
        assert!(fx.service.shared.router.status().blocked);
        fx.settings.proxy_auto_country = None;
        fx.settings.proxy_active_id = Some(ids[2]);
        fx.service.apply_settings(&fx.settings);
        fx.service.finish_country_check(&fx.settings, ids[0]);
        assert_eq!(fx.service.shared.router.status().current, Some(ids[2]));
        fx.settings.proxy_auto_country = Some((1, "DE".into(), 123));
        fx.service.apply_settings(&fx.settings);
        assert!(fx.service.shared.router.status().blocked);
    }

    #[test]
    fn provider_auto_profiles_fail_over_only_inside_the_selected_group() {
        use crate::proxy::subscriptions::SavedPool;
        let mut fx = fixture();
        let ids: Vec<_> = (8810..8813)
            .map(|p| fx.add_proxy(ProxyKind::Http, p, None))
            .collect();
        fx.reload();
        for profile in &mut fx.service.profiles {
            profile.subscription_id = Some(1);
        }
        fx.service.subscription_pools = vec![
            SavedPool {
                subscription: 1,
                key: "pool:ai".into(),
                label: "Server for AI".into(),
                members: vec![ids[0], ids[1]],
            },
            SavedPool {
                subscription: 1,
                key: "pool:eu".into(),
                label: "EU Auto".into(),
                members: vec![ids[2]],
            },
        ];
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_kill_switch = false;
        fx.settings.proxy_auto_country = Some((1, "pool:ai".into(), 0));
        fx.settings.proxy_failover.backups = vec![ids[2]];
        fx.service.apply_settings(&fx.settings);
        assert_eq!(fx.service.shared.router.status().current, Some(ids[0]));
        fx.service.shared.router.mark_checked(ids[0], false, "down");
        assert_eq!(fx.service.shared.router.status().current, Some(ids[1]));
        fx.service.shared.router.mark_checked(ids[1], false, "down");
        assert!(fx.service.shared.router.status().blocked);
        fx.settings.proxy_auto_country = Some((1, "pool:eu".into(), 0));
        fx.service.apply_settings(&fx.settings);
        assert_eq!(fx.service.shared.router.status().current, Some(ids[2]));
    }

    #[test]
    fn pool_rule_is_scoped_to_its_subscription_and_never_uses_missing_members() {
        use crate::proxy::{
            rules::RulePool,
            subscriptions::{SavedPool, Subscription},
        };
        let mut fx = fixture();
        let ids: Vec<_> = (8810..8815)
            .map(|p| fx.add_proxy(ProxyKind::Http, p, None))
            .collect();
        fx.reload();
        fx.service.subscriptions = [1, 2]
            .into_iter()
            .map(|id| Subscription {
                id,
                title: format!("Test subscription {id}"),
                host: "source.invalid".into(),
                group: String::new(),
                auto_update: false,
                interval_hours: 1,
                upload: None,
                download: None,
                total: None,
                expire: None,
                updated_at: None,
                attempted_at: None,
                last_error: None,
                created_at: 37 + id,
                keys: 0,
                vless_countries: None,
                missing: 0,
            })
            .collect();
        for profile in &mut fx.service.profiles {
            profile.name = "Germany".into();
            profile.subscription_id = Some(if profile.id == ids[4] { 2 } else { 1 });
            profile.enabled = profile.id != ids[1];
            profile.subscription_missing = profile.id == ids[2];
        }
        fx.service.subscription_pools = vec![
            SavedPool {
                subscription: 1,
                key: "pool:ai".into(),
                label: "Server for AI".into(),
                members: ids[..3].to_vec(),
            },
            SavedPool {
                subscription: 1,
                key: "pool:eu".into(),
                label: "EU Auto".into(),
                members: vec![ids[3]],
            },
            SavedPool {
                subscription: 2,
                key: "pool:ai".into(),
                label: "Another AI pool".into(),
                members: vec![ids[4]],
            },
        ];
        fx.service.rules = vec![SiteRule {
            id: 5,
            position: 1,
            pattern: "work.invalid".into(),
            action: RuleAction::Proxy,
            proxy_id: None,
            proxy_pool: Some(RulePool {
                subscription_id: 1,
                code: "pool:ai".into(),
            }),
            enabled: true,
            note: String::new(),
        }];
        fx.service.apply_settings(&fx.settings);
        let explain = |host| fx.service.explain(host);
        assert_eq!(explain("work.invalid")["proxy"]["id"], ids[0]);
        assert_eq!(explain("work.invalid")["rule_id"], 5);
        assert_eq!(
            explain("work.invalid")["proxy_pool"]["label"],
            "Server for AI"
        );
        assert_eq!(explain("other.invalid")["route"], "direct");
        assert!(explain("other.invalid")["proxy_pool"].is_null());
        let site = json!({"rule": {"proxy_pool": {"subscription_id": 1, "code": "pool:ai"}}});
        assert_eq!(
            fx.service.quick_state(&fx.settings, site, Value::Null)["rule_name"],
            "Server for AI"
        );

        let region = RulePool {
            subscription_id: 1,
            code: "DE".into(),
        };
        assert_eq!(fx.service.rule_pool_ids(&region, &[]).len(), 2);
        let popup = fx
            .service
            .quick_state(&fx.settings, json!({"rules_apply":true}), Value::Null);
        assert_eq!(popup["choices"], json!([]));
        assert!(popup["countries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|g| g["country"][0] == 1 && g["country"][1] == "DE" && g["count"] == 2));

        fx.service.shared.router.mark_checked(ids[0], false, "down");
        assert_eq!(explain("work.invalid")["route"], "block");
        assert_eq!(explain("work.invalid")["rule_id"], 5);
        assert_eq!(explain("work.invalid")["why"], "rule_proxy_unavailable");
        assert_eq!(
            explain("work.invalid")["proxy_pool"]["label"],
            "Server for AI"
        );
        assert_eq!(explain("other.invalid")["route"], "direct");
    }

    #[test]
    fn switcher_preserves_favorites_selection_and_site_choices() {
        let mut fx = fixture();
        for port in 8010..8030 {
            fx.add_proxy(ProxyKind::Http, port, Some(("not-for-popup", PASSWORD)));
        }
        fx.service
            .replace_profiles(fx.db.call(|conn| store::list(conn)).unwrap());
        for (i, p) in fx.service.profiles.iter_mut().enumerate() {
            p.favorite = i >= 14;
            p.enabled = i != 3;
        }
        let selected = fx.service.profiles[13].id;
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(selected);
        let site = json!({"rules_apply":true, "bound":false, "rule":null});
        let data = fx.service.quick_state(&fx.settings, site, Value::Null);
        assert_eq!(data["favorites"].as_array().unwrap().len(), 6);
        assert_eq!(data["others"].as_array().unwrap().len(), 7);
        assert_eq!(data["others"][6]["id"], selected);
        assert_eq!(data["others"][6]["selected"], true);
        assert_eq!(data["remaining"], 7);
        let choices = data["choices"].as_array().unwrap();
        assert_eq!(choices.len(), 19);
        assert_eq!(choices[0]["id"], fx.service.profiles[14].id);
        assert!(!choices.iter().any(|c| c["id"] == fx.service.profiles[3].id));
        assert!(!data.to_string().contains("not-for-popup"));
        let rule = json!({"rules_apply":true,"rule":{"proxy_id":selected}});
        let data = fx.service.quick_state(&fx.settings, rule, Value::Null);
        assert_eq!(data["rule_name"], fx.service.profiles[13].name);
        assert_eq!(data["choices"], json!([]));
        for profile in &mut fx.service.profiles {
            profile.favorite = true;
        }
        let data = fx
            .service
            .quick_state(&fx.settings, Value::Null, Value::Null);
        assert_eq!(data["favorites"].as_array().unwrap().len(), 19);
        assert_eq!(data["others"], json!([]));
    }

    #[test]
    fn subscription_membership_and_missing_keys_follow_profile_order() {
        let mut fx = fixture();
        for port in 8110..8114 {
            fx.add_proxy(ProxyKind::Http, port, None);
        }
        let mut profiles = fx.db.call(|conn| store::list(conn)).unwrap();
        for (i, p) in profiles.iter_mut().enumerate() {
            p.id = 10 + i as i64;
            p.subscription_id = [Some(1), None, Some(2), Some(1)][i];
            p.subscription_missing = i >= 2;
        }
        fx.service.replace_profiles(profiles);
        fx.service.subscriptions = (1..=3)
            .map(|id| crate::proxy::subscriptions::Subscription {
                id,
                title: format!("Group {id}"),
                host: "example.org".into(),
                group: String::new(),
                auto_update: false,
                interval_hours: 1,
                upload: None,
                download: None,
                total: None,
                expire: Some(12345),
                updated_at: None,
                attempted_at: None,
                last_error: None,
                created_at: 1,
                keys: 0,
                vless_countries: None,
                missing: 0,
            })
            .collect();
        let state = fx.service.state(&fx.settings);
        let subs = &state["subscriptions"];
        assert_eq!(subs[0]["key_ids"], json!([10, 13]));
        assert_eq!(subs[0]["missing_ids"], json!([13]));
        assert_eq!(subs[1]["missing_ids"], json!([12]));
        assert_eq!(subs[2]["key_ids"], json!([]));
        let quick = fx
            .service
            .quick_state(&fx.settings, Value::Null, Value::Null);
        assert_eq!(quick["others"][0]["expire"], 12345);
        assert!(quick["others"][1]["expire"].is_null());
        let mut profiles = fx.service.profiles.clone();
        for p in &mut profiles {
            p.name = "DE-01".into();
            p.subscription_missing = false;
        }
        fx.service.replace_profiles(profiles);
        let groups = &fx.service.state(&fx.settings)["countries"];
        assert_eq!(groups[0]["suffix"], "Group 1");
        assert_eq!(groups[1]["suffix"], "Group 2");
        fx.service.subscriptions[1].title = "Group 1".into();
        let groups = &fx.service.state(&fx.settings)["countries"];
        assert_eq!(groups[0]["suffix"], "#1");
        assert_eq!(groups[1]["suffix"], "#2");
    }

    #[test]
    fn replacement_order_respects_health_latency_favorites_and_missing_keys() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8888, None);
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        fx.service.replace_profiles(
            (1..=10)
                .map(|id| {
                    let mut p = template.clone();
                    p.id = id;
                    p.enabled = id != 7;
                    p.favorite = id == 3;
                    p.subscription_missing = id == 4;
                    if id != 5 {
                        let mut check = CheckResult::failed(CheckStatus::AuthFailed, "test", 0);
                        if id == 8 {
                            check.status = CheckStatus::BadResponse;
                        } else if id != 9 {
                            check.ok = true;
                            check.status = CheckStatus::Ok;
                            check.latency_ms = Some(match id {
                                4 => 1,
                                2 => 5,
                                _ => 10,
                            });
                        }
                        p.last_check = Some(check);
                    }
                    p
                })
                .collect(),
        );
        fx.service.checking.insert(6);
        let result = fx.service.replacement_order(&[6]);
        assert_eq!(result["ids"], json!([2, 3, 1, 10, 5, 8, 4, 9, 6, 7]));
        assert_eq!(result["usable"], 6);
        assert_eq!(result["recommended"], json!(2));
        let missing = fx
            .service
            .profiles
            .iter()
            .filter(|p| p.subscription_missing)
            .cloned()
            .collect();
        fx.service.replace_profiles(missing);
        let missing_only = fx.service.replacement_order(&[]);
        assert_eq!(missing_only["ids"], json!([4]));
        assert!(missing_only["recommended"].is_null());
        assert!(fx
            .service
            .quick_state(&fx.settings, Value::Null, Value::Null)
            .get("replacements")
            .is_none());
    }

    #[test]
    fn manager_search_indexes_only_display_fields_and_preserves_stable_order() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8888, Some(("Alice", PASSWORD)));
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        let service = &mut fx.service;
        for n in [500, 2000] {
            let revision = service.manager_revision();
            service.replace_profiles(
                (1..=n)
                    .map(|id| ProxyProfile {
                        id,
                        name: format!("Сервер {id}"),
                        favorite: id % 2 == 0,
                        notes: format!("tag-{id}!"),
                        group: if id % 3 == 0 { "EU" } else { "AS" }.into(),
                        ..template.clone()
                    })
                    .collect(),
            );
            assert_ne!(service.manager_revision(), revision);
            let all = service.filtered_ids("  СЕРВЕР ", "", false);
            assert_eq!(all.len(), n as usize);
            assert_eq!(&all[..3], &[2, 4, 6]);
            assert_eq!(all[n as usize / 2], 1);
            assert_eq!(service.filtered_ids("tag-499!", "", false), [499]);
            assert_eq!(
                service.filtered_ids("ALICE", "EU", true),
                (6..=n).step_by(6).collect::<Vec<_>>()
            );
            for query in ["8888", "http", &template.host] {
                assert_eq!(service.filtered_ids(query, "", false).len(), n as usize);
            }
            assert!(service.filtered_ids(PASSWORD, "", false).is_empty());
            assert!(service.filtered_ids("tag-499!", "", true).is_empty());
            assert!(service.filtered_ids("", "eu", false).is_empty());
            let bytes = json!({"ids":service.filtered_ids("tag-499!", "",false)})
                .to_string()
                .len();
            assert_eq!(bytes, 13);
        }
        service.replace_profiles(Vec::new());
        assert!(service.filtered_ids("", "", false).is_empty());
    }

    #[test]
    fn batch_progress_tracks_disjoint_checks_once_and_only_sends_final_retry_ids() {
        let mut service = ProxyService::new();
        assert_eq!(service.track_checks(&[]), None);
        let first = service.track_checks(&[1, 2, 3]).unwrap();
        let other = service.track_checks(&[4]).unwrap();
        let timeout = CheckResult::failed(CheckStatus::Timeout, "test", 0);
        let event = service.check_event(2, &timeout);
        assert_eq!(event["progress"]["token"], first);
        assert_eq!(event["progress"]["unreachable"], 1);
        assert!(event["progress"].get("retry").is_none());
        assert!(service.check_event(2, &timeout).get("progress").is_none());
        assert_eq!(service.check_event(4, &timeout)["progress"]["token"], other);
        let mut ok = timeout.clone();
        ok.ok = true;
        ok.status = CheckStatus::Ok;
        service.check_event(3, &ok);
        let failed = CheckResult::failed(CheckStatus::AuthFailed, "test", 0);
        let last = service.check_event(1, &failed);
        assert_eq!(
            last["progress"],
            json!({"token":first,"total":3,"done":3,"ok":1,
            "unreachable":1,"failed":1,"retry":[2,1],"service_error":true})
        );
        assert!(service.check_event(1, &failed).get("progress").is_none());
    }

    #[test]
    fn one_check_has_constant_wire_size_and_matches_full_state() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8888, None);
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        let mut previous = None;
        for n in [500, 2000] {
            fx.service.replace_profiles(
                (1..=n)
                    .map(|id| ProxyProfile {
                        id,
                        ..template.clone()
                    })
                    .collect(),
            );
            let check = CheckResult::failed(CheckStatus::Refused, "test", 0);
            fx.service.on_checked(499, &check);
            let event = fx.service.check_event(499, &check);
            let full = fx.service.state(&fx.settings);
            let compact = fx.service.manager_state(&fx.settings, true);
            let projected = &compact["proxies"][498];
            let row = &full["proxies"][498];
            for key in [
                "name",
                "kind",
                "host",
                "port",
                "enabled",
                "favorite",
                "group",
                "notes",
                "username",
                "last_check",
                "reliability",
                "reliability_percent",
            ] {
                assert_eq!(projected[key], row[key], "{key}");
            }
            assert!(projected.get("created_at").is_none());
            assert_eq!(compact["traffic_ids"], json!([]));
            assert_eq!(compact["display_ids"].as_array().unwrap().len(), n as usize);
            let compact_bytes = compact.to_string().len();
            assert!(compact_bytes * 2 < full.to_string().len());
            eprintln!("{n} profiles: indexed snapshot {compact_bytes} bytes");
            assert_eq!(row["last_check"], event["result"]);
            assert_eq!(event["patch"]["reliability"]["total"], 1);
            for (key, value) in event["patch"].as_object().unwrap() {
                assert_eq!(&row[key], value);
            }
            assert!(full["proxies"][499]["last_check"].is_null());
            let bytes = event.to_string().len();
            assert_eq!(*previous.get_or_insert(bytes), bytes);
            assert!(bytes * 100 < full.to_string().len());
            eprintln!(
                "{n} profiles: {} bytes, check event {bytes}",
                full.to_string().len()
            );
        }
    }

    #[test]
    fn measure_quick_state() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8888, None);
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        for n in [1, 10, 100, 1000] {
            fx.service.replace_profiles(
                (1..=n)
                    .map(|id| {
                        let mut p = template.clone();
                        p.id = id;
                        p.name = format!("Server {id}");
                        p
                    })
                    .collect(),
            );
            let full = fx.service.state(&fx.settings).to_string().len();
            let popup = fx
                .service
                .quick_state(&fx.settings, Value::Null, Value::Null)
                .to_string()
                .len();
            let site = fx
                .service
                .quick_state(&fx.settings, json!({"rules_apply":true}), Value::Null)
                .to_string()
                .len();
            assert!(popup < full && site < full);
            eprintln!("{n} profiles: manager {full}, popup {popup}, with site choices {site}");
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

    /// A fetch of several steps: each one reaches its host by the route the
    /// settings give it, and what the job comes to is handed over once.
    #[test]
    fn a_download_job_takes_its_steps_by_the_routes_of_the_settings() {
        // The servers run on a runtime of their own.
        let servers = tokio::runtime::Runtime::new().unwrap();
        let (first, mut trusted) = servers.block_on(HttpOrigin::start_tls(
            OriginBehavior::text("second"),
            "localhost",
        ));
        let (second, more) = servers.block_on(HttpOrigin::start_tls(
            OriginBehavior::text("the file"),
            "localhost",
        ));
        trusted.roots.extend(more.roots);
        let mut service = ProxyService::with_tls(TlsSettings::with_roots(trusted).unwrap());
        let (tx, rx) = std_mpsc::channel();
        let ports = (first.port(), second.port());
        let wait = Duration::from_secs(10);
        service.download_with(
            move |fetcher| async move {
                let at = |port: u16, path: &str| {
                    url::Url::parse(&format!("https://localhost:{port}/{path}")).unwrap()
                };
                let next = fetcher.get(&at(ports.0, "where"), "T", 64, wait).await?;
                let path = String::from_utf8_lossy(&next).into_owned();
                fetcher.get(&at(ports.1, &path), "T", 64, wait).await
            },
            move |result: Result<Vec<u8>, super::super::download::DownloadError>| {
                let _ = tx.send(result);
            },
        );
        assert_eq!(rx.recv_timeout(wait).unwrap().unwrap(), b"the file");
        assert_eq!(first.requests()[0].path, "/where");
        assert_eq!(second.requests()[0].path, "/second");
    }

    /// What a tab bound to a proxy holds - the text of its page, sent to the
    /// translator - goes out through that proxy, also when every other tab
    /// connects directly; and not at all when that proxy cannot be used.
    #[test]
    fn a_download_for_a_tab_bound_to_a_proxy_takes_that_proxy_or_nothing() {
        let servers = tokio::runtime::Runtime::new().unwrap();
        let (origin, roots) = servers.block_on(HttpOrigin::start_tls(
            OriginBehavior::text("translated"),
            "localhost",
        ));
        let proxy = servers.block_on(MockProxy::http(ProxyBehavior {
            map_all_to: Some(origin.port()),
            ..ProxyBehavior::default()
        }));
        let mut fx = fixture();
        fx.service = ProxyService::with_tls(TlsSettings::with_roots(roots).unwrap());
        let id = fx.add_proxy(ProxyKind::Http, proxy.port(), None);
        // The default route is direct: the proxy exists only for its tab.
        assert_eq!(fx.settings.proxy_mode, ProxyMode::Direct);
        fx.start();
        let wait = Duration::from_secs(10);
        let fetch = |service: &mut ProxyService, context: &str| {
            let (tx, rx) = std_mpsc::channel();
            let address =
                url::Url::parse(&format!("https://localhost:{}/t", origin.port())).unwrap();
            service.download_in(context, address, "T", 64, wait, move |result| {
                let _ = tx.send(result);
            });
            rx.recv_timeout(wait).unwrap()
        };

        assert_eq!(
            fetch(&mut fx.service, &format!("proxy:{id}")).unwrap(),
            b"translated"
        );
        let through_proxy = proxy.requests();
        assert_eq!(through_proxy.len(), 1, "{through_proxy:?}");
        assert_eq!(
            through_proxy[0].target,
            format!("localhost:{}", origin.port())
        );

        // An ordinary tab's fetch takes the default route: direct.
        assert_eq!(
            fetch(&mut fx.service, DEFAULT_CONTEXT).unwrap(),
            b"translated"
        );
        assert_eq!(
            proxy.requests().len(),
            1,
            "the default route went through the proxy"
        );
        assert_eq!(origin.requests().len(), 2);

        // A proxy that is gone takes its tab's fetches with it.
        let gone = fetch(&mut fx.service, "proxy:999");
        assert!(
            matches!(gone, Err(super::super::download::DownloadError::Blocked(_))),
            "{gone:?}"
        );
        assert_eq!(origin.requests().len(), 2, "nothing reached the site");
        assert_eq!(proxy.requests().len(), 1);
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
        assert!(!fx.service.needs_gateway(&fx.settings));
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
        // The chip is told what the route is, not given English words.
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(
            (&chip["label"], &chip["label_kind"]),
            (&json!(""), &json!("system"))
        );
        assert_eq!(fx.service.state(&fx.settings)["label_kind"], "system");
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
        assert_eq!(chip["route_id"], id);
        assert_eq!(chip["label"], format!("proxy-{}", proxy.port()));
        assert_eq!(chip["label_kind"], "proxy");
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
    fn a_malformed_pinned_context_fails_closed_instead_of_the_shared_default_route() {
        assert_eq!(ProxyService::scope_of("default"), Scope::Default);
        assert_eq!(ProxyService::scope_of("proxy:7"), Scope::Pinned(7));
        for malformed in ["proxy:", "proxy:abc", "proxy:7.5", "proxy:-"] {
            assert_eq!(
                ProxyService::scope_of(malformed),
                Scope::Pinned(-1),
                "{malformed}"
            );
        }
    }

    #[test]
    fn the_fail_closed_port_is_a_real_listener_this_run_holds_open() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        fx.start();
        let port = fx.service.blackhole_port();
        // A real, bound loopback listener - not the bare fixed port number
        // with nothing behind it - so nothing else on the machine can take
        // it out from under the "fails every connection" guarantee.
        assert_ne!(port, 0);
        assert!(
            std::net::TcpListener::bind(("127.0.0.1", port)).is_err(),
            "port {port} was not actually held open"
        );
        // Stable across the run: asked twice, answers the same.
        assert_eq!(port, fx.service.blackhole_port());
    }

    #[test]
    fn a_profile_with_proxies_starts_behind_the_gateway_and_switches_without_a_restart() {
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.start();
        // Nothing asks for the gateway yet - the mode is "direct" - but it
        // is in place, so that a proxy can be turned on at any moment.
        assert!(!fx.service.needs_gateway(&fx.settings));
        assert!(fx.service.starts_with_gateway(&fx.settings));
        assert!(matches!(
            fx.service.default_network(&fx.settings),
            NetworkMode::Gateway { .. }
        ));
        assert!(!fx.service.restart_needed(&fx.settings));
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["status"], "ok");
        assert_eq!(chip["proxied"], false);
        assert_eq!(chip["kill_switch"], false);

        // The user picks the proxy during the run, without the kill switch:
        // the gateway follows at once.
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.settings.proxy_kill_switch = false;
        fx.service.apply_settings(&fx.settings);
        assert!(!fx.service.restart_needed(&fx.settings));
        assert!(!fx.service.restart_wanted(&fx.settings));
        assert!(!fx.service.route_paused(&fx.settings));
        let chip = fx.service.chip(&fx.settings, None);
        assert_ne!(chip["status"], "restart");
        assert_eq!(chip["proxied"], true);
        assert_eq!(chip["kill_switch"], false);
        assert_eq!(chip["paused"], false);
        assert_eq!(fx.service.state(&fx.settings)["gateway"]["running"], true);
    }

    #[test]
    fn a_mandatory_proxy_needs_the_webrtc_guard_the_engine_was_started_with() {
        // Started browsing directly, behind the gateway: ordinary WebRTC.
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.start();
        assert!(!fx.service.engine_webrtc_guarded);

        // The proxy is made mandatory during the run. Pages would go through
        // it at once - but WebRTC could still send UDP from the computer's
        // own address, which a mandatory proxy promises not to happen.
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.settings.proxy_kill_switch = true;
        fx.service.apply_settings(&fx.settings);
        assert!(fx.service.restart_needed(&fx.settings));
        assert!(fx.service.route_paused(&fx.settings));
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["status"], "restart");
        assert_eq!(chip["kill_switch"], false);
        assert_eq!(chip["paused"], true);

        // The user's own explicit WebRTC choice is respected: nothing is
        // promised about WebRTC then, and nothing is held back.
        for policy in [WebRtcPolicy::Default, WebRtcPolicy::PublicInterfaceOnly] {
            fx.settings.webrtc_policy = policy;
            assert!(!fx.service.restart_needed(&fx.settings), "{policy:?}");
            assert!(!fx.service.route_paused(&fx.settings), "{policy:?}");
        }
        fx.settings.webrtc_policy = WebRtcPolicy::Auto;

        // After a restart with these settings the guard is in place, and
        // switching between proxies needs nothing further.
        let mut restarted = fixture();
        let first = restarted.add_proxy(ProxyKind::Http, 1, None);
        let second = restarted.add_proxy(ProxyKind::Http, 2, None);
        restarted.settings.proxy_mode = ProxyMode::Fixed;
        restarted.settings.proxy_active_id = Some(first);
        restarted.settings.proxy_kill_switch = true;
        restarted.start();
        assert!(restarted.service.engine_webrtc_guarded);
        assert!(!restarted.service.restart_needed(&restarted.settings));
        restarted.settings.proxy_active_id = Some(second);
        restarted.settings.proxy_mode = ProxyMode::Rotation;
        restarted.service.apply_settings(&restarted.settings);
        assert!(!restarted.service.restart_needed(&restarted.settings));
        assert!(!restarted.service.route_paused(&restarted.settings));

        // Turning the proxy off again: nothing promised is missing, pages
        // load; a restart would merely give ordinary WebRTC back.
        restarted.settings.proxy_mode = ProxyMode::Direct;
        restarted.service.apply_settings(&restarted.settings);
        assert!(!restarted.service.restart_needed(&restarted.settings));
        assert!(!restarted.service.route_paused(&restarted.settings));
        assert!(restarted.service.restart_wanted(&restarted.settings));
        assert_eq!(
            restarted.service.chip(&restarted.settings, None)["status"],
            "ok"
        );
    }

    #[test]
    fn a_proxy_turned_on_in_a_run_without_the_gateway_is_not_in_force_and_says_so() {
        // A profile without proxies: the engine is started to connect
        // directly, and stays so for the whole run.
        let mut fx = fixture();
        fx.start();
        assert_eq!(
            fx.service.default_network(&fx.settings),
            NetworkMode::Direct
        );
        assert!(!fx.service.restart_needed(&fx.settings));

        // The first proxy is added and chosen; the kill switch is on.
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.reload();
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.settings.proxy_kill_switch = true;
        fx.service.apply_settings(&fx.settings);

        assert!(fx.service.restart_needed(&fx.settings));
        // Direct connections are forbidden and the engine cannot be made to
        // use the proxy: ordinary tabs are held back.
        assert!(fx.service.route_paused(&fx.settings));
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["status"], "restart");
        // Nothing claims a proxy, a shield or a country that is not real.
        assert_eq!(chip["label"], "");
        assert_eq!(chip["label_kind"], "");
        assert_eq!(chip["proxied"], false);
        assert_eq!(chip["kill_switch"], false);
        assert_eq!(chip["paused"], true);
        assert_eq!(chip["country"], Value::Null);
        let state = fx.service.state(&fx.settings);
        assert_eq!(state["gateway"]["running"], false);
        assert_eq!(state["restart_needed"], true);
        assert_eq!(state["paused"], true);
        let route = fx.service.route_summary(&fx.settings, "example.com", None);
        assert!(!route.via_proxy);
        assert_eq!(route.kind, "paused");
        assert_eq!(
            route.route_value(),
            json!({ "kind": "paused", "why": null, "name": null })
        );

        // Without the kill switch nothing is held back - traffic goes on
        // directly until the restart, and that is what is shown.
        fx.settings.proxy_kill_switch = false;
        fx.service.apply_settings(&fx.settings);
        assert!(fx.service.restart_needed(&fx.settings));
        assert!(!fx.service.route_paused(&fx.settings));
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["status"], "restart");
        assert_eq!(chip["proxied"], false);
        assert_eq!(chip["paused"], false);
        let route = fx.service.route_summary(&fx.settings, "example.com", None);
        assert_eq!((route.kind, route.why), ("direct", Some("restart")));

        // Changing the setting back takes the need for a restart away.
        fx.settings.proxy_mode = ProxyMode::Direct;
        fx.settings.proxy_kill_switch = true;
        fx.service.apply_settings(&fx.settings);
        assert!(!fx.service.restart_needed(&fx.settings));
        assert!(!fx.service.route_paused(&fx.settings));
        assert_eq!(fx.service.chip(&fx.settings, None)["status"], "ok");
    }

    #[test]
    fn a_first_site_rule_in_a_run_without_the_gateway_needs_a_restart_too() {
        let mut fx = fixture();
        fx.start();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.db
            .call(move |conn| {
                Ok(store::insert_rule(
                    conn,
                    &RuleInput {
                        pattern: "work.example".into(),
                        action: RuleAction::Proxy,
                        proxy_id: Some(id),
                        proxy_pool: None,
                        enabled: true,
                        note: String::new(),
                    },
                )?
                .unwrap())
            })
            .unwrap();
        fx.reload();
        // The mode is still "direct", but the rule names a route only the
        // gateway provides, and the engine is not behind it.
        assert_eq!(fx.settings.proxy_mode, ProxyMode::Direct);
        assert!(fx.service.restart_needed(&fx.settings));
        assert!(fx.service.route_paused(&fx.settings));
        assert_eq!(fx.service.chip(&fx.settings, None)["status"], "restart");
    }

    #[test]
    fn an_engine_behind_the_gateway_cannot_follow_a_native_mode_without_a_restart() {
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.start();
        assert!(!fx.service.restart_needed(&fx.settings));
        for mode in [ProxyMode::System, ProxyMode::Pac] {
            fx.settings.proxy_mode = mode;
            fx.settings.proxy_pac_url = "https://example.com/proxy.pac".into();
            fx.service.apply_settings(&fx.settings);
            assert!(fx.service.restart_needed(&fx.settings), "{mode:?}");
            // The kill switch does not apply to these modes: nothing to
            // hold back, and no shield.
            assert!(!fx.service.route_paused(&fx.settings), "{mode:?}");
            let chip = fx.service.chip(&fx.settings, None);
            assert_eq!(chip["status"], "restart", "{mode:?}");
            assert_eq!(chip["kill_switch"], false, "{mode:?}");
        }
    }

    #[test]
    fn a_pac_script_is_never_shown_as_a_mandatory_proxy() {
        let mut fx = fixture();
        fx.settings.proxy_mode = ProxyMode::Pac;
        fx.settings.proxy_pac_url = "https://example.com/proxy.pac".into();
        fx.settings.proxy_kill_switch = true;
        fx.start();
        assert!(!fx.service.restart_needed(&fx.settings));
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["status"], "ok");
        assert_eq!(chip["kill_switch"], false);
        assert_eq!(chip["paused"], false);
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
                        proxy_pool: None,
                        enabled: true,
                        note: String::new(),
                    },
                )?
                .unwrap())
            })
            .unwrap();
        fx.start();
        assert!(fx.service.needs_gateway(&fx.settings));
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
        assert_eq!((summary.kind, summary.why), ("proxy", Some("rule")));
        assert_eq!(
            summary.route_value(),
            json!({ "kind": "proxy", "why": "rule", "name": summary.name })
        );
        assert!(summary.name.is_some());
    }

    fn add_rule(fx: &Fixture, pattern: &str, action: RuleAction, proxy_id: Option<i64>) {
        let rule = RuleInput {
            pattern: pattern.into(),
            action,
            proxy_id,
            proxy_pool: None,
            enabled: true,
            note: String::new(),
        };
        fx.db
            .call(move |conn| Ok(store::insert_rule(conn, &rule)?.unwrap()))
            .unwrap();
    }

    #[test]
    fn the_chip_follows_the_site_rule_of_the_open_page() {
        // Direct by default; one site through a proxy, one blocked, one
        // through a proxy that has since been deleted.
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        add_rule(&fx, "video.example", RuleAction::Proxy, Some(id));
        add_rule(&fx, "ads.example", RuleAction::Block, None);
        fx.start();
        assert_eq!(fx.settings.proxy_mode, ProxyMode::Direct);

        // What the user saw: the page goes through the proxy of its rule,
        // and the chip said "Direct".
        let ruled = Tab::new(1, "https://www.video.example/watch?v=1");
        let chip = fx.service.chip(&fx.settings, Some(&ruled));
        assert_eq!(chip["label"], "proxy-1");
        assert_eq!(chip["proxied"], true);
        assert_eq!(chip["status"], "ok");
        assert_eq!(chip["via"], "rule");
        assert_eq!(chip["kill_switch"], false);

        // A page without a rule, a page of the browser and no page at all
        // show the default route.
        for tab in [
            Some(Tab::new(2, "https://other.example/")),
            Some(Tab::new(3, "velocity://settings")),
            None,
        ] {
            let chip = fx.service.chip(&fx.settings, tab.as_ref());
            assert_eq!(chip["label"], "", "{tab:?}");
            assert_eq!(chip["proxied"], false, "{tab:?}");
            assert_eq!(chip["status"], "ok", "{tab:?}");
            assert_eq!(chip["via"], Value::Null, "{tab:?}");
        }

        let blocked = Tab::new(4, "http://ads.example/banner");
        let chip = fx.service.chip(&fx.settings, Some(&blocked));
        assert_eq!(chip["status"], "blocked");
        assert_eq!(chip["proxied"], false);
        assert_eq!(chip["via"], "rule");

        // The rule's proxy stops answering: once its failure threshold is hit,
        // the page does not load any other way, and the chip does not pretend otherwise.
        fx.service.shared.router.mark_checked(id, false, "refused");
        fx.service.shared.router.mark_checked(id, false, "refused");
        let chip = fx.service.chip(&fx.settings, Some(&ruled));
        assert_eq!(chip["label"], "proxy-1");
        assert_eq!(chip["status"], "down");
        assert_eq!(chip["via"], "rule");
    }

    #[test]
    fn the_chip_shows_a_page_that_a_rule_or_a_local_address_keeps_off_the_proxy() {
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        add_rule(&fx, "bank.example", RuleAction::Direct, None);
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.settings.proxy_kill_switch = true;
        fx.settings.proxy_bypass_lan = true;
        fx.start();

        // The default route: the proxy, with no direct connections.
        let other = Tab::new(1, "https://other.example/");
        let chip = fx.service.chip(&fx.settings, Some(&other));
        assert_eq!(chip["label"], "proxy-1");
        assert_eq!(chip["proxied"], true);
        assert_eq!(chip["kill_switch"], true);
        assert_eq!(chip["via"], Value::Null);

        // A site the rule opens directly is not shown as proxied, and not
        // with the mark of "no direct connections" either.
        let ruled = Tab::new(2, "https://online.bank.example/login");
        let chip = fx.service.chip(&fx.settings, Some(&ruled));
        assert_eq!(chip["label"], "");
        assert_eq!(chip["proxied"], false);
        assert_eq!(chip["status"], "ok");
        assert_eq!(chip["via"], "rule");
        assert_eq!(chip["kill_switch"], false);

        // Neither is a local address that bypasses the proxy.
        let local = Tab::new(3, "http://192.168.1.1/");
        let chip = fx.service.chip(&fx.settings, Some(&local));
        assert_eq!(chip["proxied"], false);
        assert_eq!(chip["via"], "local");
        assert_eq!(chip["kill_switch"], false);

        // A tab bound to its own proxy ignores the rules, as its
        // connections do.
        let mut bound = Tab::new(4, "https://online.bank.example/login");
        bound.context = format!("proxy:{id}");
        let chip = fx.service.chip(&fx.settings, Some(&bound));
        assert_eq!(chip["label"], "proxy-1");
        assert_eq!(chip["proxied"], true);
        assert_eq!(chip["tab_proxy"], true);
        assert_eq!(chip["via"], Value::Null);
    }

    #[test]
    fn the_chip_names_a_rule_whose_proxy_is_gone() {
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        add_rule(&fx, "video.example", RuleAction::Proxy, Some(id));
        fx.start();
        // The password of the rule's proxy can no longer be read: the proxy
        // is unusable, and the rule blocks rather than letting the site out
        // some other way.
        let mut data = {
            let vault = fx.vault.clone();
            fx.db.call(move |conn| load(conn, vault.as_ref())).unwrap()
        };
        data.upstreams.remove(&id);
        data.unusable.insert(id);
        fx.service.set_data(data, &fx.settings);
        let ruled = Tab::new(1, "https://video.example/");
        let chip = fx.service.chip(&fx.settings, Some(&ruled));
        assert_eq!(chip["status"], "blocked");
        assert_eq!(chip["via"], "rule_proxy_missing");
        assert_eq!(chip["proxied"], false);
    }

    #[test]
    fn a_proxy_switched_off_routes_nothing_and_comes_back_when_switched_on() {
        // Two proxies: a site rule names the first, the rotation takes all.
        let mut fx = fixture();
        let off = fx.add_proxy(ProxyKind::Http, 1, None);
        let on = fx.add_proxy(ProxyKind::Http, 2, None);
        add_rule(&fx, "video.example", RuleAction::Proxy, Some(off));
        fx.settings.proxy_mode = ProxyMode::Rotation;
        fx.start();
        assert!(fx.service.is_enabled(off));

        fx.db
            .call(move |conn| store::set_enabled(conn, &[off], false))
            .unwrap();
        fx.reload();
        assert!(!fx.service.is_enabled(off));
        // Still listed, still known: switched off is not deleted.
        assert!(fx.service.exists(off));

        // The rule's site is refused - never sent directly - and the page
        // says the proxy is switched off, by name.
        let router = fx.service.router().clone();
        assert!(matches!(
            router.peek(Scope::Default, "video.example"),
            Decision::Block {
                why: router::BlockWhy::RuleProxyUnavailable(_)
            }
        ));
        let ruled = Tab::new(1, "https://video.example/");
        let chip = fx.service.chip(&fx.settings, Some(&ruled));
        assert_eq!(chip["status"], "blocked");
        assert_eq!(chip["via"], "rule_proxy_disabled");
        assert_eq!(chip["proxied"], false);
        // A tab bound to it loads nothing.
        assert!(matches!(
            router.peek(Scope::Pinned(off), "any.example"),
            Decision::Block {
                why: router::BlockWhy::PinnedProxyUnavailable
            }
        ));
        let mut bound = Tab::new(2, "https://any.example/");
        bound.context = format!("proxy:{off}");
        assert_eq!(
            fx.service.chip(&fx.settings, Some(&bound))["status"],
            "blocked"
        );
        // The rotation passes it by: every other site goes through the
        // proxy that is on.
        for host in ["a.example", "b.example", "c.example"] {
            assert_eq!(
                router.peek(Scope::Default, host).via(),
                Some(Via::Proxy(on)),
                "{host}"
            );
        }

        // Switched on again, the rule's site goes through it once more.
        fx.db
            .call(move |conn| store::set_enabled(conn, &[off], true))
            .unwrap();
        fx.reload();
        assert_eq!(
            router.peek(Scope::Default, "video.example").via(),
            Some(Via::Proxy(off))
        );
        let chip = fx.service.chip(&fx.settings, Some(&ruled));
        assert_eq!(chip["via"], "rule");
        assert_eq!(chip["proxied"], true);
    }

    #[test]
    fn a_proxy_switched_on_in_memory_is_routed_at_once() {
        // `mark_enabled` is what lets "use this proxy" select one that was
        // off without a moment in which the selection names a proxy the
        // router may not use.
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 1, None);
        fx.db
            .call(move |conn| store::set_enabled(conn, &[id], false))
            .unwrap();
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.start();
        assert!(matches!(
            fx.service.router().peek(Scope::Default, "a.example"),
            Decision::Block { .. }
        ));
        fx.service.mark_enabled(id, true);
        fx.service.apply_settings(&fx.settings);
        assert_eq!(
            fx.service.router().peek(Scope::Default, "a.example").via(),
            Some(Via::Proxy(id))
        );
    }

    #[test]
    fn a_rate_limited_check_service_does_not_disable_site_rules() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (_origin, proxy) = fx.block_on(async {
            let origin = HttpOrigin::start(OriginBehavior {
                status: 429,
                ..OriginBehavior::text("slow down")
            })
            .await;
            let proxy = MockProxy::http(ProxyBehavior {
                map_all_to: Some(origin.port()),
                ..ProxyBehavior::default()
            })
            .await;
            (origin, proxy)
        });
        let id = fx.add_proxy(ProxyKind::Http, proxy.port(), None);
        fx.settings.proxy_mode = ProxyMode::Direct;
        fx.settings.proxy_failover.failure_threshold = 1;
        fx.settings.proxy_check_url = "http://check.invalid/".into();
        add_rule(&fx, "example.org", RuleAction::Proxy, Some(id));
        fx.start();
        assert_eq!(fx.service.check(&[id]), [id]);
        let ProxyEvent::Checked { result, .. } =
            fx.wait_for(|event| matches!(event, ProxyEvent::Checked { .. }))
        else {
            unreachable!()
        };
        assert!(!result.ok);
        assert_eq!(result.status, CheckStatus::BadResponse);
        assert_eq!(
            fx.service
                .router()
                .peek(Scope::Default, "example.org")
                .via(),
            Some(Via::Proxy(id))
        );
        assert!(fx.service.router().status().down.is_empty());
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
        // The page is told nothing; the browser knows why.
        assert!(!head.contains("X-Velocity-Gateway"), "{head}");
        assert_eq!(
            fx.service
                .router()
                .problem_for("site.invalid")
                .map(|problem| problem.code),
            Some("kill_switch".to_string())
        );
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
        assert_eq!(summary.kind, "block");
        assert_eq!(fx.service.chip(&fx.settings, None)["label_kind"], "blocked");
        // The page gets the reason as a code and the proxy's name, never
        // the gateway's English sentence.
        let problem = summary.problem_value();
        assert_eq!(problem["code"], "kill_switch");
        // The proxy is named when this request was the one that found it
        // down; otherwise there is no name, never a sentence.
        let name = format!("proxy-{}", proxy.port());
        assert!(problem["proxy"].is_null() || problem["proxy"] == name.as_str());
        assert!(problem.get("message").is_none());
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
        let (echo, origin, backup, (_reservation, dead)) = fx.block_on(async {
            let echo = testkit::echo_server().await;
            let origin = HttpOrigin::start(OriginBehavior::text("ip=203.0.113.50\nloc=SE\n")).await;
            let backup = MockProxy::http(ProxyBehavior::default()).await;
            (echo, origin, backup, testkit::closed_port())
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
        let (_origin, proxy, (_reservation, dead)) = fx.block_on(async {
            let origin =
                HttpOrigin::start(OriginBehavior::text("ip=198.51.100.77\nloc=CA\n")).await;
            let proxy = MockProxy::http(ProxyBehavior {
                map_all_to: Some(origin.port()),
                ..ProxyBehavior::default()
            })
            .await;
            (origin, proxy, testkit::closed_port())
        });
        let good = fx.add_proxy(ProxyKind::Http, proxy.port(), None);
        let bad = fx.add_proxy(ProxyKind::Http, dead, None);
        fx.settings.proxy_check_url = "http://check.invalid/".into();
        fx.start();

        let mut started = fx.service.check(&[good, bad, 999, good]);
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
        // (Without the kill switch the proxy is in force at once; with it,
        // the chip would name nothing before the restart.)
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(good);
        fx.settings.proxy_kill_switch = false;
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
    fn reliability_keeps_dropping_after_it_saturates_at_100_percent() {
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (_reservation, dead) = testkit::closed_port();
        let id = fx.add_proxy(ProxyKind::Http, dead, None);
        fx.start();

        let ok = || CheckResult {
            checked_at: 0,
            ok: true,
            status: CheckStatus::Ok,
            connect_ms: None,
            tunnel_ms: None,
            latency_ms: None,
            total_ms: 0,
            external_ip: None,
            country: None,
            source: None,
            error: None,
        };
        let fail = || CheckResult::failed(CheckStatus::Refused, "refused", 0);

        // Saturate the window at 100%.
        for _ in 0..store::RELIABILITY_WINDOW {
            fx.service.on_checked(id, &ok());
        }
        let percent = |fx: &Fixture| {
            fx.service.state(&fx.settings)["proxies"][0]["reliability_percent"]
                .as_u64()
                .unwrap()
        };
        assert_eq!(percent(&fx), 100);

        // It must keep dropping on every failure after that, not stay
        // pinned at 100% just because the window is full.
        let mut last = 100;
        for _ in 0..store::RELIABILITY_WINDOW {
            fx.service.on_checked(id, &fail());
            let now = percent(&fx);
            assert!(now < last, "reliability stopped dropping at {now}%");
            last = now;
        }
        assert_eq!(last, 0);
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
        // The profile itself browses directly - through its own gateway,
        // which is in place because a proxy exists.
        fx.start();
        let NetworkMode::Gateway { port: default_port } = fx.service.default_network(&fx.settings)
        else {
            panic!("a profile with a proxy starts behind the gateway");
        };

        let context = format!("proxy:{id}");
        let NetworkMode::Gateway { port } = fx.service.context_network(&context) else {
            panic!("a tab proxy always uses a gateway");
        };
        assert_ne!(port, default_port, "the tab has a gateway of its own");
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
    #[test]
    fn a_vpn_key_carries_the_default_route_through_the_gateway() {
        use crate::proxy::vless::{
            link,
            link::Transport,
            testkit::{Outer, Setup, VlessServer},
            Flow, Security, VlessConfig,
        };
        const ID: [u8; 16] = *b"velocity-test-id";
        let private = [0x42u8; 32];
        let public =
            x25519_dalek::PublicKey::from(&x25519_dalek::StaticSecret::from(private)).to_bytes();
        let mut fx = fixture();
        fx.service.runtime_handle().unwrap();
        let (origin, server) = fx.block_on(async {
            let origin = HttpOrigin::start(OriginBehavior::text("ip=203.0.113.77\n")).await;
            let server = VlessServer::start(Setup {
                id: ID,
                vision: true,
                outer: Outer::Reality {
                    private_key: private,
                    short_id: [1, 2, 3, 4, 0, 0, 0, 0],
                    name: "www.example.com".into(),
                    hybrid: true,
                },
                map_all_to: origin.port(),
            })
            .await;
            (origin, server)
        });
        // The key as a user pastes it.
        let pasted = link::format(&VlessConfig {
            id: ID,
            host: "127.0.0.1".into(),
            port: server.port(),
            flow: Flow::Vision,
            security: Security::Reality {
                server_name: "www.example.com".into(),
                public_key: public,
                short_id: [1, 2, 3, 4, 0, 0, 0, 0],
            },
            transport: Transport::Tcp,
            name: String::new(),
        }) + "#Test%20VPN";
        let keys = crate::proxy::keys::read(&pasted, false);
        let config = keys[0].outcome.clone().unwrap();
        let vault = fx.vault.clone();
        let id = fx
            .db
            .call(move |conn| Ok(store::save_keys(conn, vault.as_ref(), &[config], "")?.ids[0]))
            .unwrap();
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_active_id = Some(id);
        fx.settings.proxy_kill_switch = true;
        fx.start();

        // A page loads through the gateway and the VLESS server.
        let port = fx.service.default_gateway_port().unwrap();
        let body = fx
            .block_on(plain_get(port, "http://site.invalid/"))
            .unwrap();
        assert_eq!(body, "ip=203.0.113.77\n");
        assert_eq!(
            server.seen().requests,
            vec![("site.invalid".to_string(), 80)]
        );
        assert_eq!(origin.requests().len(), 1);

        // It is listed as what it is, and nothing of the key is.
        let state = fx.service.state(&fx.settings);
        let listed = &state["proxies"][0];
        assert_eq!(listed["kind"], "vless");
        assert_eq!(listed["name"], "Test VPN");
        assert_eq!(listed["detail"], "REALITY + Vision");
        assert_eq!(listed["is_key"], true);
        assert_eq!(
            listed["safety"],
            json!([
                "link_encrypted",
                "vless_tls_fingerprint",
                "operator_sees_destinations"
            ])
        );
        // The user's own note is not replaced by them.
        assert_eq!(listed["notes"], "");
        let text = state.to_string();
        assert!(
            !text.contains(&link::format_id(&ID)),
            "the user id is in the state"
        );
        let chip = fx.service.chip(&fx.settings, None);
        assert_eq!(chip["label"], "Test VPN");
        assert_eq!(chip["proxied"], true);

        // The server goes away: nothing leaves directly.
        drop(server);
        let head = fx
            .block_on(plain_get(port, "http://site.invalid/"))
            .unwrap_err();
        assert!(head.starts_with("HTTP/1.1 50"), "{head}");
        assert_eq!(
            origin.requests().len(),
            1,
            "the site was reached without the VPN"
        );
    }

    #[test]
    fn on_network_change_queues_active_proxies_and_dedups_in_flight() {
        let mut status = router::Status {
            mode: ProxyMode::Fixed,
            selected: Some(1),
            current: Some(2),
            pool: vec![1, 2, 3, 4],
            ..Default::default()
        };
        let mut traffic = HashMap::new();
        traffic.insert(Via::Direct, router::Traffic::default());
        traffic.insert(Via::Proxy(5), router::Traffic::default());
        traffic.insert(Via::Proxy(2), router::Traffic::default());
        let in_flight: HashSet<i64> = [2].into_iter().collect();

        // Fixed mode queues selected, current, and traffic proxies (not unused pool members).
        let ids = active_probe_ids(&status, &traffic, |id| id != 99, Some(&in_flight));
        assert_eq!(ids, vec![1, 5]);

        // Rotation mode also includes pool members, skipping in-flight and disabled IDs.
        status.mode = ProxyMode::Rotation;
        let ids = active_probe_ids(&status, &traffic, |id| id != 4, Some(&in_flight));
        assert_eq!(ids, vec![1, 3, 5]);

        // Through ProxyService::on_network_change with a verify channel.
        let mut fx = fixture();
        let p1 = fx.add_proxy(ProxyKind::Http, 1080, None);
        let p2 = fx.add_proxy(ProxyKind::Http, 1081, None);
        fx.settings.proxy_mode = ProxyMode::Rotation;
        fx.settings.proxy_active_id = Some(p1);
        fx.reload();

        let (tx, mut rx) = mpsc::unbounded_channel();
        *fx.service.shared.verify.lock().unwrap() = Some(tx);
        fx.service.shared.in_flight.lock().unwrap().insert(p1);

        let mut network = fx.service.shared.network_changed.subscribe();
        fx.service.on_network_change();
        assert!(network.has_changed().unwrap());
        drop(network.borrow_and_update());
        let mut got = Vec::new();
        while let Ok(ticket) = rx.try_recv() {
            got.push(ticket.id);
        }
        assert_eq!(got, vec![p2]);

        // Disabling p2 immediately reflects in shared.enabled for OS callbacks.
        fx.service.mark_enabled(p2, false);
        fx.service.shared.in_flight.lock().unwrap().clear();
        fx.service.on_network_change();
        assert!(network.has_changed().unwrap());
        let mut got = Vec::new();
        while let Ok(ticket) = rx.try_recv() {
            got.push(ticket.id);
        }
        assert_eq!(got, vec![p1]);
    }

    #[test]
    fn bulk_probes_share_reservations_and_release_on_cancel() {
        let fx = fixture();
        let shared = &fx.service.shared;
        let (manual, mut requests) = mpsc::unbounded_channel();
        let (auto, background) = mpsc::unbounded_channel();
        for id in 1..=2_000 {
            assert!(shared.request_probe(&manual, id));
            assert!(shared.request_probe(&auto, id));
        }
        assert_eq!(requests.len(), 2_000);
        assert!(background.is_empty());
        let running = requests.try_recv().unwrap();
        drop(requests);
        assert_eq!(shared.in_flight.lock().unwrap().len(), 1);
        drop(running);
        assert!(!shared.request_probe(&manual, 1));
        assert!(shared.in_flight.lock().unwrap().is_empty());
    }

    #[test]
    fn revoked_network_token_cannot_target_a_new_watcher() {
        let fx = fixture();
        let token = WatchToken::register(&fx.service.shared).unwrap();
        let id = token.0;
        let running = WatchToken::lookup(id).unwrap();
        drop(token);
        let replacement = WatchToken::register(&fx.service.shared).unwrap();
        assert_ne!(replacement.0, id);
        assert!(WatchToken::lookup(id).is_none());
        assert!(Arc::ptr_eq(
            &running,
            &WatchToken::lookup(replacement.0).unwrap()
        ));
    }

    #[test]
    fn should_reset_network_debounces_rapid_interface_events() {
        let mut last = None;
        let t0 = Instant::now();
        assert!(should_reset_network(&mut last, t0));
        assert!(!should_reset_network(
            &mut last,
            t0 + Duration::from_millis(200)
        ));
        assert!(!should_reset_network(
            &mut last,
            t0 + Duration::from_millis(999)
        ));
        assert!(should_reset_network(
            &mut last,
            t0 + NETWORK_CHANGE_DEBOUNCE
        ));
    }

    #[test]
    fn scaling_1000_profiles_with_provider_pools_apply_and_state() {
        use crate::proxy::subscriptions::{SavedPool, Subscription};
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8888, None);
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        fx.service.subscriptions = vec![Subscription {
            id: 1,
            title: "Scale Sub".into(),
            host: "sub.example".into(),
            group: "VPN".into(),
            auto_update: false,
            interval_hours: 1,
            upload: None,
            download: None,
            total: None,
            expire: None,
            updated_at: None,
            attempted_at: None,
            last_error: None,
            created_at: 100,
            keys: 1000,
            vless_countries: None,
            missing: 0,
        }];
        fx.service.replace_profiles(
            (1..=1000i64)
                .map(|id| {
                    let mut p = template.clone();
                    p.id = id;
                    p.subscription_id = Some(1);
                    p.name = if id % 2 == 0 {
                        format!("🇩🇪 DE {id}")
                    } else {
                        format!("🇳🇱 NL {id}")
                    };
                    p.enabled = id % 10 != 0;
                    p
                })
                .collect(),
        );
        fx.service.subscription_pools = vec![SavedPool {
            subscription: 1,
            key: "pool:all".into(),
            label: "All Nodes".into(),
            members: (1..=1000i64).collect(),
        }];
        fx.service.apply_settings(&fx.settings);
        let state = fx.service.state(&fx.settings);
        assert_eq!(state["proxies"].as_array().unwrap().len(), 1000);
        let pool = state["countries"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["provider_pool"] == true)
            .expect("provider pool row");
        assert_eq!(pool["count"], 900);
        let rev = fx.service.manager_revision();
        let mut check = CheckResult::failed(CheckStatus::Refused, "test", 0);
        check.ok = true;
        check.status = CheckStatus::Ok;
        check.latency_ms = Some(12);
        fx.service.on_checked(42, &check);
        let delta = fx.service.group_updates(rev, &[42, 42, 10, 9999]);
        let updates = delta["updates"].as_array().unwrap();
        assert_eq!(updates.len(), 2);
        let full = fx.service.state(&fx.settings);
        for row in updates {
            let group = &full["countries"][row["at"].as_u64().unwrap() as usize];
            assert_eq!(row["id"], 42);
            for key in ["id", "ms", "checking"] {
                assert_eq!(row[key], group[key]);
            }
        }
        assert!(delta.to_string().len() < 150);
        eprintln!(
            "1000 profiles, group updates {} bytes",
            delta.to_string().len()
        );
        assert_eq!(fx.service.group_updates(rev + 1, &[42])["stale"], true);
        let quick = fx
            .service
            .quick_state(&fx.settings, Value::Null, Value::Null);
        assert_eq!(quick["countries"].as_array().unwrap().len(), 3);
    }

    #[test]
    fn track_checks_deduplicates_and_detaches_retracked_ids_without_leaking_batches() {
        let mut service = ProxyService::new();
        let first = service.track_checks(&[10, 20, 10, 30]).unwrap();
        let second = service.track_checks(&[20, 40]).unwrap();
        assert_ne!(first, second);
        let (pending, batches) = service.manager.pending_and_batch_counts();
        assert_eq!((pending, batches), (4, 2));

        let ok = CheckResult {
            ok: true,
            status: CheckStatus::Ok,
            latency_ms: Some(15),
            ..CheckResult::failed(CheckStatus::Refused, "test", 0)
        };
        // Completing 10 and 30 finishes `first` (its detached member 20 no longer strands it).
        let e10 = service.check_event(10, &ok);
        assert_eq!(e10["progress"]["token"], first);
        assert_eq!(e10["progress"]["total"], 2);
        assert!(e10["progress"].get("retry").is_none());
        let e30 = service.check_event(30, &ok);
        assert_eq!(e30["progress"]["token"], first);
        assert_eq!(e30["progress"]["done"], 2);
        assert_eq!(e30["progress"]["retry"], json!([]));

        // Completing 20 belongs to `second`, not `first`.
        let e20 = service.check_event(20, &ok);
        assert_eq!(e20["progress"]["token"], second);
        assert_eq!(e20["progress"]["done"], 1);
        let e40 = service.check_event(40, &ok);
        assert_eq!(e40["progress"]["token"], second);
        assert_eq!(e40["progress"]["done"], 2);
        assert_eq!(e40["progress"]["retry"], json!([]));
        assert_eq!(service.manager.pending_and_batch_counts(), (0, 0));

        // Detaching the sole member of a batch cleans up the emptied batch immediately.
        let _solo = service.track_checks(&[99]).unwrap();
        let replacement = service.track_checks(&[99]).unwrap();
        assert_eq!(service.manager.pending_and_batch_counts(), (1, 1));
        assert_eq!(
            service.check_event(99, &ok)["progress"]["token"],
            replacement
        );
        assert_eq!(service.manager.pending_and_batch_counts(), (0, 0));
    }

    #[test]
    fn filtered_ids_rejects_null_and_prevents_cross_field_matches() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8080, Some(("alice", PASSWORD)));
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        fx.service.replace_profiles(vec![ProxyProfile {
            id: 1,
            name: "alpha".into(),
            host: "beta.example".into(),
            ..template
        }]);
        assert!(fx.service.filtered_ids("alpha\0beta", "", false).is_empty());
        assert!(fx.service.filtered_ids("alphabeta", "", false).is_empty());
        assert_eq!(fx.service.filtered_ids("alpha", "", false), vec![1]);
        assert_eq!(fx.service.filtered_ids("beta.example", "", false), vec![1]);
    }

    #[test]
    fn two_thousand_profile_auto_country_and_pool_failover_stay_consistent() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8080, None);
        fx.reload();
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        fx.service.subscriptions = vec![super::super::subscriptions::Subscription {
            id: 1,
            title: "Big".into(),
            host: "panel.example".into(),
            group: "VPN".into(),
            auto_update: true,
            interval_hours: 1,
            upload: None,
            download: None,
            total: None,
            expire: None,
            updated_at: None,
            attempted_at: None,
            last_error: None,
            created_at: 100,
            keys: 2000,
            vless_countries: None,
            missing: 0,
        }];
        let profiles: Vec<ProxyProfile> = (1..=2000i64)
            .map(|id| ProxyProfile {
                id,
                name: match id % 4 {
                    0 => format!("🇩🇪 Node {id}"),
                    1 => format!("🇳🇱 Node {id}"),
                    2 => format!("🇫🇮 Node {id}"),
                    _ => format!("Relay {id}"),
                },
                subscription_id: Some(1),
                subscription_missing: id % 20 == 0,
                group: format!("G{}", id % 10),
                ..template.clone()
            })
            .collect();
        fx.service.replace_profiles(profiles);
        if let Some(base_up) = fx.service.upstream(template.id) {
            let mut up = (*base_up).clone();
            up.id = 355;
            if let Ok(mut map) = fx.service.shared.upstreams.write() {
                map.insert(355, Arc::new(up));
            }
        }
        fx.service.subscription_pools = (0..20)
            .map(|i| crate::proxy::subscriptions::SavedPool {
                subscription: 1,
                key: format!("pool:{i}"),
                label: format!("Pool {i}"),
                members: ((i * 100 + 1)..=((i + 1) * 100)).collect(),
            })
            .collect();

        // Stale created_at returns empty for both country and pool keys.
        let stale_country = (1, "DE".to_string(), 999);
        let stale_pool = (1, "pool:3".to_string(), 999);
        assert!(fx.service.country_ids(&stale_country).is_empty());
        assert!(fx.service.country_ids(&stale_pool).is_empty());

        let pool_key = (1, "pool:3".to_string(), 100);
        let pool_ids = fx.service.country_ids(&pool_key);
        // 100 members (301..=400), minus 5 subscription_missing (320,340,360,380,400).
        assert_eq!(pool_ids.len(), 95);
        assert!(!pool_ids.contains(&320));

        // Fastest healthy member wins in both country_ids and manager_state/group_updates.
        let mut fast = CheckResult::failed(CheckStatus::Ok, "", 0);
        fast.ok = true;
        fast.status = CheckStatus::Ok;
        fast.latency_ms = Some(7);
        fx.service.on_checked(355, &fast);
        assert_eq!(fx.service.country_ids(&pool_key)[0], 355);

        let state = fx.service.manager_state(&fx.settings, true);
        assert_eq!(state["groups"].as_array().unwrap().len(), 10);
        assert_eq!(state["proxies"].as_array().unwrap().len(), 2000);
        let rev = fx.service.manager_revision();
        let delta = fx.service.group_updates(rev, &[355]);
        assert!(!delta["updates"].as_array().unwrap().is_empty());

        // finish_country_check ignores stale created_at even when checking set is empty.
        fx.settings.proxy_mode = ProxyMode::Fixed;
        fx.settings.proxy_auto_country = Some(stale_pool);
        fx.service.finish_country_check(&fx.settings, 355);
        assert_eq!(fx.service.shared.router.status().current, None);

        // With valid pool key, finish_country_check waits until all checking pool members finish.
        fx.settings.proxy_auto_country = Some(pool_key);
        fx.service.checking.insert(301);
        fx.service.finish_country_check(&fx.settings, 355);
        assert_eq!(fx.service.shared.router.status().current, None);
        fx.service.checking.remove(&301);
        fx.service.finish_country_check(&fx.settings, 355);
        assert_eq!(fx.service.shared.router.status().current, Some(355));
    }

    #[test]
    fn set_data_prunes_stale_checking_ids_and_apply_settings_filters_enabled() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8080, None);
        fx.reload();
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        let mut profiles = Vec::with_capacity(2000);
        let mut upstreams = HashMap::with_capacity(2000);
        let base_up = fx.service.upstream(template.id).unwrap();
        for id in 1..=2000i64 {
            profiles.push(ProxyProfile {
                id,
                enabled: id % 2 == 0,
                favorite: id % 10 == 0,
                group: format!("G{}", id % 4),
                last_check: (id % 4 == 0).then(|| CheckResult {
                    ok: true,
                    status: CheckStatus::Ok,
                    latency_ms: Some((id % 100) as u32),
                    ..CheckResult::failed(CheckStatus::Ok, "", 0)
                }),
                ..template.clone()
            });
            let mut up = (*base_up).clone();
            up.id = id;
            upstreams.insert(id, Arc::new(up));
        }
        fx.service.checking.insert(2);
        fx.service.checking.insert(9999);
        fx.service.set_data(
            ProxyData {
                profiles,
                upstreams,
                unusable: HashSet::new(),
                rules: Vec::new(),
                subscriptions: Vec::new(),
                subscription_pools: Vec::new(),
            },
            &fx.settings,
        );
        assert!(fx.service.checking.contains(&2));
        assert!(!fx.service.checking.contains(&9999));

        fx.settings.proxy_mode = ProxyMode::Rotation;
        fx.settings.proxy_rotation.pool = crate::proxy::config::RotationPool::Favorites;
        fx.service.apply_settings(&fx.settings);
        let status = fx.service.shared.router.status();
        assert_eq!(status.pool.len(), 200);
        assert!(status.pool.iter().all(|id| id % 10 == 0));
    }

    #[test]
    fn manager_delta_encodes_flags_upserts_removals_reorders_and_stale_bases() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8080, None);
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        let make = |id, name: &str, enabled, favorite| ProxyProfile {
            id,
            name: name.into(),
            enabled,
            favorite,
            ..template.clone()
        };
        fx.service.replace_profiles(vec![
            make(1, "One", true, false),
            make(2, "Two", true, false),
            make(3, "Three", true, false),
        ]);

        // Initial snapshot sends full `proxies` and no `base`.
        let full = fx.service.manager_state(&fx.settings, true);
        let d1 = fx.service.manager_delta(full, None);
        assert_eq!(d1["wire"], 1);
        let t1 = d1["token"].as_u64().unwrap();
        assert!(d1.get("base").is_none());
        assert_eq!(d1["proxies"].as_array().unwrap().len(), 3);

        // Unchanged poll emits empty `upsert`, no `flags`/`removed`/`order`, drops unchanged fields.
        let same = fx.service.manager_state(&fx.settings, true);
        let d2 = fx.service.manager_delta(same, Some(t1));
        let t2 = d2["token"].as_u64().unwrap();
        assert_eq!(d2["base"], t1);
        assert_eq!(d2["upsert"], json!([]));
        assert!(d2.get("flags").is_none());
        assert!(d2.get("removed").is_none());
        assert!(d2.get("order").is_none());
        assert!(d2.get("groups").is_none());

        // Flag-only change (favorite on id=2, checking on id=3) goes via `flags` bitmask.
        fx.service.replace_profiles(vec![
            make(1, "One", true, false),
            make(2, "Two", true, true),
            make(3, "Three", false, false),
        ]);
        fx.service.checking.insert(3);
        let flagged_state = fx.service.manager_state(&fx.settings, true);
        let d3 = fx.service.manager_delta(flagged_state, Some(t2));
        let t3 = d3["token"].as_u64().unwrap();
        assert_eq!(d3["upsert"], json!([]));
        assert_eq!(d3["flags"], json!([[2, 3], [3, 4]]));
        fx.service.checking.clear();

        // Content edit (name change on id=1) goes via `upsert`.
        fx.service.replace_profiles(vec![
            make(1, "One-Renamed", true, false),
            make(2, "Two", true, true),
            make(3, "Three", false, false),
        ]);
        let edited = fx.service.manager_state(&fx.settings, true);
        let d4 = fx.service.manager_delta(edited, Some(t3));
        let t4 = d4["token"].as_u64().unwrap();
        assert_eq!(d4["upsert"].as_array().unwrap().len(), 1);
        assert_eq!(d4["upsert"][0]["id"], 1);
        assert_eq!(d4["upsert"][0]["name"], "One-Renamed");

        // Pure removal sends `removed` without `order`.
        fx.service.replace_profiles(vec![
            make(1, "One-Renamed", true, false),
            make(3, "Three", false, false),
        ]);
        let removed = fx.service.manager_state(&fx.settings, true);
        let d5 = fx.service.manager_delta(removed, Some(t4));
        let t5 = d5["token"].as_u64().unwrap();
        assert_eq!(d5["removed"], json!([2]));
        assert!(d5.get("order").is_none());

        // Reorder sends `order` without `removed`.
        fx.service.replace_profiles(vec![
            make(3, "Three", false, false),
            make(1, "One-Renamed", true, false),
        ]);
        let reordered = fx.service.manager_state(&fx.settings, true);
        let d6 = fx.service.manager_delta(reordered, Some(t5));
        assert_eq!(d6["order"], json!([3, 1]));
        assert!(d6.get("removed").is_none());

        // Evicted base token (`t1`, more than 4 tokens behind) falls back to full `proxies`.
        let stale_state = fx.service.manager_state(&fx.settings, true);
        let fallback = fx.service.manager_delta(stale_state, Some(t1));
        assert!(fallback.get("base").is_none());
        assert_eq!(fallback["proxies"].as_array().unwrap().len(), 2);
    }

    #[test]
    fn matching_ids_group_counts_and_region_members_cache_and_invalidate() {
        let mut fx = fixture();
        fx.add_proxy(ProxyKind::Http, 8080, None);
        let template = fx.db.call(|conn| store::list(conn)).unwrap().remove(0);
        fx.service.subscriptions = vec![super::super::subscriptions::Subscription {
            id: 1,
            title: "Sub".into(),
            host: "panel.example".into(),
            group: "VPN".into(),
            auto_update: true,
            interval_hours: 1,
            upload: None,
            download: None,
            total: None,
            expire: None,
            updated_at: None,
            attempted_at: None,
            last_error: None,
            created_at: 42,
            keys: 2,
            vless_countries: None,
            missing: 0,
        }];
        fx.service.replace_profiles(vec![
            ProxyProfile {
                id: 1,
                name: "🇩🇪 Node 1".into(),
                group: "EU".into(),
                subscription_id: Some(1),
                ..template.clone()
            },
            ProxyProfile {
                id: 2,
                name: "🇫🇮 Node 2".into(),
                group: "EU".into(),
                subscription_id: Some(1),
                ..template.clone()
            },
        ]);

        let a = fx.service.matching_ids("", "", false);
        let b = fx.service.matching_ids("", "", false);
        assert!(Arc::ptr_eq(&a, &b));
        let f1 = fx.service.matching_ids("node", "EU", false);
        let f2 = fx.service.matching_ids("  NODE  ", "EU", false);
        assert!(Arc::ptr_eq(&f1, &f2));
        assert_eq!(fx.service.group_counts().get("EU"), Some(&2));
        assert_eq!(fx.service.country_ids(&(1, "DE".into(), 42)), vec![1]);

        // Invalidation clears default_ids, filtered cache, group_counts, and region_members.
        fx.service.replace_profiles(vec![ProxyProfile {
            id: 1,
            name: "🇳🇱 Node 1".into(),
            group: "NL".into(),
            subscription_id: Some(1),
            ..template
        }]);
        assert_eq!(fx.service.matching_ids("", "", false).as_ref(), &[1]);
        assert!(fx.service.matching_ids("node", "EU", false).is_empty());
        assert_eq!(fx.service.group_counts().get("EU"), None);
        assert_eq!(fx.service.group_counts().get("NL"), Some(&1));
        assert!(fx.service.country_ids(&(1, "DE".into(), 42)).is_empty());
        assert_eq!(fx.service.country_ids(&(1, "NL".into(), 42)), vec![1]);
    }

    #[test]
    fn network_change_abort_clears_checking_without_polluting_last_check_or_reliability() {
        let mut fx = fixture();
        let id = fx.add_proxy(ProxyKind::Http, 8080, None);
        fx.reload();
        let mut ok = CheckResult::failed(CheckStatus::Ok, "", 12);
        ok.ok = true;
        ok.error = None;
        ok.latency_ms = Some(12);
        fx.service.on_checked(id, &ok);
        fx.service.checking.insert(id);

        let abort = CheckResult::failed(
            CheckStatus::Timeout,
            NETWORK_CHANGE_ABORT_DETAIL,
            CHECK_TIMEOUT.as_millis() as u32,
        );
        assert!(is_network_change_abort(&abort));
        assert!(!is_network_change_abort(&CheckResult::failed(
            CheckStatus::Timeout,
            "the proxy did not answer in time",
            15_000,
        )));
        fx.service.on_checked(id, &abort);

        assert!(!fx.service.checking.contains(&id));
        let profile = fx.service.profile(id).unwrap();
        assert_eq!(profile.reliability.ok, 1);
        assert_eq!(profile.reliability.total, 1);
        assert_eq!(
            profile.last_check.as_ref().map(|c| c.status),
            Some(CheckStatus::Ok)
        );
    }
}
