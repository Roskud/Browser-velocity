//! Route decisions: which way a new connection goes.
//!
//! The router is the single place that knows the proxy mode, the per-site
//! rules, the rotation pool, the health of every proxy and whether a direct
//! connection is allowed at all. The gateway asks it for every connection
//! and reports back whether the proxy worked. It performs no I/O.
//!
//! Guarantees it is built around:
//!
//! * **No silent direct connections.** With the kill switch on, a connection
//!   that should have used a proxy is refused when no proxy is usable. A
//!   rule or a tab that names a proxy never falls back to direct, kill
//!   switch or not.
//! * **Decisions apply to new connections.** Rotation and failover never
//!   reroute a connection that is already open; connections on an old route
//!   are closed once they are idle (see [`Tunnel`]).

use std::{
    collections::{HashMap, HashSet, VecDeque},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant},
};

use super::{
    config::{FailoverSettings, ProxyMode, RotationPool, RotationSettings, RotationStrategy},
    rules::{self, CompiledRule, RuleAction},
    upstream::{ConnectError, FailureKind, Upstream},
};

/// Whose connection is being routed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Scope {
    /// The profile's default context: mode, rules, rotation and failover
    /// all apply.
    Default,
    /// A tab bound to one proxy: everything goes through it, no exceptions.
    Pinned(i64),
}

/// The route of a connection, as an identity.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Via {
    Direct,
    Proxy(i64),
}

/// Why a connection takes its route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Why {
    /// A per-site rule (its id).
    Rule(i64),
    /// A destination on this machine or the local network.
    Local,
    /// The mode is "direct".
    DirectMode,
    /// The selected proxy.
    Selected,
    /// The current proxy of the rotation.
    Rotation,
    /// A backup standing in for the selected proxy.
    Failover,
    /// No proxy is usable and the kill switch is off.
    DirectFallback,
    /// The tab's own proxy.
    Pinned,
}

/// Why a connection is refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockWhy {
    /// A blocking rule (its id).
    Rule(i64),
    /// A proxy is mandatory and none is usable.
    KillSwitch,
    /// The rule's proxy no longer exists or its password cannot be read.
    RuleProxyUnavailable(i64),
    /// The tab's proxy no longer exists or its password cannot be read.
    PinnedProxyUnavailable,
}

impl BlockWhy {
    /// Stable code for the UI and the error page.
    pub fn code(self) -> &'static str {
        match self {
            BlockWhy::Rule(_) => "blocked_by_rule",
            BlockWhy::KillSwitch => "kill_switch",
            BlockWhy::RuleProxyUnavailable(_) => "rule_proxy_unavailable",
            BlockWhy::PinnedProxyUnavailable => "tab_proxy_unavailable",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            BlockWhy::Rule(_) => "A site rule blocks connections to this host.",
            BlockWhy::KillSwitch => {
                "No proxy is available and direct connections are not allowed (kill switch)."
            }
            BlockWhy::RuleProxyUnavailable(_) => {
                "The proxy assigned to this site by a rule is not available."
            }
            BlockWhy::PinnedProxyUnavailable => "The proxy assigned to this tab is not available.",
        }
    }
}

#[derive(Clone, Debug)]
pub enum Decision {
    Direct { why: Why },
    Proxy { upstream: Arc<Upstream>, why: Why },
    Block { why: BlockWhy },
}

impl Decision {
    pub fn via(&self) -> Option<Via> {
        match self {
            Decision::Direct { .. } => Some(Via::Direct),
            Decision::Proxy { upstream, .. } => Some(Via::Proxy(upstream.id)),
            Decision::Block { .. } => None,
        }
    }
}

/// Why the current proxy changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SwitchReason {
    Manual,
    Interval,
    Schedule,
    Connections,
    /// The previous proxy stopped working.
    Failure,
    /// A proxy started working again.
    Recovered,
    /// The configuration changed.
    Config,
}

impl SwitchReason {
    pub fn as_str(self) -> &'static str {
        match self {
            SwitchReason::Manual => "manual",
            SwitchReason::Interval => "interval",
            SwitchReason::Schedule => "schedule",
            SwitchReason::Connections => "connections",
            SwitchReason::Failure => "failure",
            SwitchReason::Recovered => "recovered",
            SwitchReason::Config => "config",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RouterEvent {
    /// The proxy used for the default route changed.
    Switched {
        from: Option<i64>,
        to: Option<i64>,
        reason: SwitchReason,
    },
    /// A proxy was found to be down.
    ProxyDown { proxy: i64, error: String },
    /// A proxy that was down works again.
    ProxyUp { proxy: i64 },
    /// The default route has no usable proxy left: traffic is now blocked
    /// (kill switch) or direct (`direct` is true).
    Exhausted { direct: bool },
    /// A connection was refused because of proxies that are down: checking
    /// them now, instead of at the next scheduled re-check, may let the
    /// user's next attempt through.
    RetestWanted { proxies: Vec<i64> },
}

pub type Listener = Arc<dyn Fn(RouterEvent) + Send + Sync>;

/// Everything the router needs to know, replaced as a whole when settings,
/// proxies or rules change.
#[derive(Clone, Debug, Default)]
pub struct Config {
    pub mode: ProxyMode,
    /// The proxy chosen by the user (fixed mode).
    pub selected: Option<i64>,
    pub auto_country: Option<super::config::CountryKey>,
    pub kill_switch: bool,
    /// Connect directly to destinations that are local by name or address.
    pub bypass_local: bool,
    pub rules: Vec<CompiledRule>,
    /// Ranked members independently resolved for each automatic site rule.
    pub rule_pools: HashMap<i64, Arc<[i64]>>,
    /// Usable proxies by id.
    pub proxies: HashMap<i64, Arc<Upstream>>,
    /// All proxy ids in display order.
    pub order: Vec<i64>,
    pub groups: HashMap<i64, String>,
    pub favorites: HashSet<i64>,
    /// Latency of the last successful check, where known.
    pub latency: HashMap<i64, u32>,
    pub rotation: RotationSettings,
    pub failover: FailoverSettings,
}

impl Config {
    /// Members of the rotation pool, in order.
    fn pool(&self) -> Vec<i64> {
        let usable = |id: &i64| self.proxies.contains_key(id);
        match &self.rotation.pool {
            RotationPool::All => self.order.iter().copied().filter(usable).collect(),
            RotationPool::Favorites => self
                .order
                .iter()
                .copied()
                .filter(|id| self.favorites.contains(id))
                .filter(usable)
                .collect(),
            RotationPool::Group { group } => self
                .order
                .iter()
                .copied()
                .filter(|id| self.groups.get(id).is_some_and(|g| g == group))
                .filter(usable)
                .collect(),
            RotationPool::List { ids } => {
                let mut seen = HashSet::new();
                ids.iter()
                    .copied()
                    .filter(usable)
                    .filter(|id| seen.insert(*id))
                    .collect()
            }
        }
    }

    /// Backups for the selected proxy, in the order they are tried.
    fn backups(&self) -> Vec<i64> {
        if !self.failover.enabled {
            return Vec::new();
        }
        let mut out = Vec::new();
        let mut seen: HashSet<i64> = self.selected.into_iter().collect();
        let mut push = |id: i64, out: &mut Vec<i64>| {
            if self.proxies.contains_key(&id) && seen.insert(id) {
                out.push(id);
            }
        };
        for id in &self.failover.backups {
            push(*id, &mut out);
        }
        if self.failover.use_group {
            let group = self
                .selected
                .and_then(|id| self.groups.get(&id))
                .filter(|g| !g.is_empty());
            if let Some(group) = group {
                for id in &self.order {
                    if self.groups.get(id) == Some(group) {
                        push(*id, &mut out);
                    }
                }
            }
        }
        out
    }
}

#[derive(Clone, Debug, Default)]
struct Health {
    /// Consecutive failures of the proxy itself.
    failures: u32,
    down: bool,
    down_at: Option<Instant>,
    last_retest: Option<Instant>,
    last_error: Option<String>,
}

/// A remembered connection problem of a host, for the error page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HostProblem {
    pub code: String,
    pub message: String,
    /// Name of the proxy involved, if any.
    pub proxy: Option<String>,
}

struct Dynamic {
    /// Proxy used for the default route right now.
    current: Option<i64>,
    health: HashMap<i64, Health>,
    /// Connections opened through `current` since it became current.
    connections: u32,
    /// Changes whenever the rotation moves; part of the per-site hash.
    sticky_seed: u64,
    last_switch: Instant,
    problems: VecDeque<(String, Instant, HostProblem)>,
}

const PROBLEM_MEMORY: usize = 64;
const PROBLEM_TTL: Duration = Duration::from_secs(120);

/// An open connection relayed by the gateway.
pub struct Tunnel {
    pub scope: Scope,
    pub host: String,
    pub via: Via,
    opened: Instant,
    /// Milliseconds since `opened` of the last byte in either direction.
    last_activity_ms: AtomicU64,
    /// The route of this connection is no longer the one a new connection
    /// to the same host would take.
    stale: AtomicBool,
    close: tokio::sync::Notify,
    pub bytes_up: AtomicU64,
    pub bytes_down: AtomicU64,
}

impl Tunnel {
    /// Records traffic.
    pub fn touch(&self) {
        self.last_activity_ms
            .store(self.opened.elapsed().as_millis() as u64, Ordering::Relaxed);
    }

    fn idle_for(&self) -> Duration {
        let last = Duration::from_millis(self.last_activity_ms.load(Ordering::Relaxed));
        self.opened.elapsed().saturating_sub(last)
    }

    pub fn is_stale(&self) -> bool {
        self.stale.load(Ordering::Relaxed)
    }

    /// Resolves when the gateway should close this connection.
    pub async fn closed(&self) {
        self.close.notified().await;
    }
}

/// Totals per route, for the UI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct Traffic {
    pub connections: u64,
    pub failures: u64,
    pub bytes_up: u64,
    pub bytes_down: u64,
}

/// A snapshot for the UI.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub mode: ProxyMode,
    pub selected: Option<i64>,
    pub current: Option<i64>,
    /// A backup is standing in for the selected proxy.
    pub failed_over: bool,
    /// Default traffic is refused because no proxy is usable.
    pub blocked: bool,
    /// Default traffic goes direct because no proxy is usable and the kill
    /// switch is off.
    pub direct_fallback: bool,
    pub down: Vec<i64>,
    pub pool: Vec<i64>,
    pub open_tunnels: usize,
    pub stale_tunnels: usize,
}

/// Only the fields used for a toolbar label. No per-proxy or tunnel data.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct RouteStatus {
    pub current: Option<i64>,
    pub failed_over: bool,
    pub blocked: bool,
    pub direct_fallback: bool,
    pub pool_size: usize,
}

impl From<&Status> for RouteStatus {
    fn from(status: &Status) -> Self {
        Self {
            current: status.current,
            failed_over: status.failed_over,
            blocked: status.blocked,
            direct_fallback: status.direct_fallback,
            pool_size: status.pool.len(),
        }
    }
}

struct Compiled {
    config: Config,
    pool: Vec<i64>,
    backups: Vec<i64>,
}

pub struct Router {
    compiled: RwLock<Arc<Compiled>>,
    dynamic: Mutex<Dynamic>,
    tunnels: Mutex<HashMap<u64, Arc<Tunnel>>>,
    next_tunnel: AtomicU64,
    traffic: Mutex<HashMap<Via, Traffic>>,
    listener: RwLock<Option<Listener>>,
}

#[cfg(test)]
fn fnv1a(seed: u64, text: &str, id: i64) -> u64 {
    member_score(site_hash(seed, text), id)
}

fn site_hash(seed: u64, site: &str) -> u64 {
    site.bytes()
        .fold(0xcbf2_9ce4_8422_2325u64 ^ seed, |hash, byte| {
            (hash ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3)
        })
}

fn member_score(mut hash: u64, id: i64) -> u64 {
    for byte in id.to_le_bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    // Final avalanche so ids that differ in one bit spread well.
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    hash ^ (hash >> 33)
}

fn random_u64() -> u64 {
    let mut bytes = [0u8; 8];
    let _ = getrandom::fill(&mut bytes);
    u64::from_le_bytes(bytes)
}

impl Default for Router {
    fn default() -> Self {
        Router {
            compiled: RwLock::new(Arc::new(Compiled {
                config: Config::default(),
                pool: Vec::new(),
                backups: Vec::new(),
            })),
            dynamic: Mutex::new(Dynamic {
                current: None,
                health: HashMap::new(),
                connections: 0,
                sticky_seed: random_u64(),
                last_switch: Instant::now(),
                problems: VecDeque::new(),
            }),
            tunnels: Mutex::new(HashMap::new()),
            next_tunnel: AtomicU64::new(1),
            traffic: Mutex::new(HashMap::new()),
            listener: RwLock::new(None),
        }
    }
}

impl Router {
    pub fn new() -> Arc<Router> {
        Arc::new(Router::default())
    }

    pub fn set_listener(&self, listener: Listener) {
        if let Ok(mut slot) = self.listener.write() {
            *slot = Some(listener);
        }
    }

    fn emit(&self, events: Vec<RouterEvent>) {
        if events.is_empty() {
            return;
        }
        let listener = self.listener.read().ok().and_then(|slot| slot.clone());
        if let Some(listener) = listener {
            for event in events {
                listener(event);
            }
        }
    }

    fn compiled(&self) -> Arc<Compiled> {
        self.compiled
            .read()
            .map(|guard| guard.clone())
            .unwrap_or_else(|poisoned| poisoned.into_inner().clone())
    }

    fn dynamic(&self) -> std::sync::MutexGuard<'_, Dynamic> {
        self.dynamic.lock().unwrap_or_else(|p| p.into_inner())
    }

    /// `compiled` and `dynamic` together, in the one order that keeps them
    /// from being read as a stale/fresh mismatch: `configure` only ever
    /// publishes a new `compiled` while `dynamic` is locked, so acquiring
    /// `dynamic` first (and only then reading `compiled`) means a
    /// `configure` call in progress is either not yet visible at all, or
    /// fully visible - never half of one and half of the other.
    fn snapshot(&self) -> (Arc<Compiled>, std::sync::MutexGuard<'_, Dynamic>) {
        let dynamic = self.dynamic();
        let compiled = self.compiled();
        (compiled, dynamic)
    }

    fn is_down(dynamic: &Dynamic, id: i64) -> bool {
        dynamic.health.get(&id).is_some_and(|h| h.down)
    }

    /// Applies a new configuration.
    pub fn configure(&self, config: Config) {
        self.configure_with(config, false, || {});
    }

    /// Re-ranking a pool must not revive a failed server. Only a manual
    /// selection can explicitly retry a server before a successful probe.
    pub(super) fn configure_country(&self, config: Config) {
        self.configure_with(config, true, || {});
    }

    /// Re-ranking is useful on the first probe and after a failure. A faster
    /// sample alone should not change an established session's exit server.
    fn keep_ranked_routes(&self, next: &mut Config) {
        if next.auto_country.is_none() && next.rule_pools.is_empty() {
            return;
        }
        let (previous, current, down) = {
            let (compiled, dynamic) = self.snapshot();
            let down = dynamic
                .health
                .iter()
                .filter_map(|(&id, h)| h.down.then_some(id))
                .collect::<HashSet<_>>();
            (compiled, dynamic.current, down)
        };
        let old = &previous.config;
        let stable = |id: &i64| {
            old.latency.contains_key(id)
                && next.latency.contains_key(id)
                && !down.contains(id)
                && old
                    .proxies
                    .get(id)
                    .zip(next.proxies.get(id))
                    .is_some_and(|(a, b)| a.same_connection(b))
        };
        if next.auto_country.is_some() && old.auto_country == next.auto_country {
            if let Some(id) = current
                .filter(stable)
                .filter(|id| next.failover.backups.contains(id))
            {
                next.selected = Some(id);
            }
        }
        // Rules targeting the same pool share a single ranked slice.
        let mut reordered = HashMap::new();
        for (rule, members) in &mut next.rule_pools {
            let Some(&id) = old
                .rule_pools
                .get(rule)
                .and_then(|ids| ids.iter().find(|id| !down.contains(id)))
            else {
                continue;
            };
            if members.first() == Some(&id) || !stable(&id) {
                continue;
            }
            let key = (members.as_ptr(), members.len(), id);
            let ranked = reordered.entry(key).or_insert_with(|| {
                let mut ranked = members.clone();
                if let Some(pos) = members.iter().position(|&candidate| candidate == id) {
                    Arc::make_mut(&mut ranked)[..=pos].rotate_right(1);
                }
                ranked
            });
            *members = Arc::clone(ranked);
        }
    }

    /// `configure`'s own work, with a hook run right after `compiled` is
    /// swapped but before `dynamic` catches up to it - for a test to pause
    /// there and show that no other call can read the two apart, since
    /// both happen while `dynamic` stays locked the whole time. A reader
    /// that looked them up as two separate locks (`compiled` first, then
    /// `dynamic`) could land on the new compiled paired with the old
    /// dynamic, or the reverse, for the one decision made right at that
    /// moment - which, for a kill switch or a selected proxy just changed,
    /// is exactly the one connection that must not be misrouted.
    fn configure_with(&self, mut config: Config, automatic: bool, after_swap: impl FnOnce()) {
        self.keep_ranked_routes(&mut config);
        let compiled = Arc::new(Compiled {
            pool: config.pool(),
            backups: config.backups(),
            config,
        });
        let mut events = Vec::new();
        {
            let mut dynamic = self.dynamic();
            let previous = {
                let mut slot = self.compiled.write().unwrap_or_else(|p| p.into_inner());
                std::mem::replace(&mut *slot, compiled.clone())
            };
            after_swap();
            // A refreshed subscription can change an endpoint or its key
            // while retaining its id (and all the user's site rules).
            dynamic.health.retain(|id, _| {
                previous
                    .config
                    .proxies
                    .get(id)
                    .zip(compiled.config.proxies.get(id))
                    .is_some_and(|(old, new)| old.same_connection(new))
            });
            let before = dynamic.current;
            let config = &compiled.config;
            let selection_changed =
                previous.config.selected != config.selected || previous.config.mode != config.mode;
            let next = match config.mode {
                ProxyMode::Fixed => {
                    let selected = config.selected.filter(|id| config.proxies.contains_key(id));
                    match selected {
                        Some(selected) => {
                            if automatic {
                                std::iter::once(selected)
                                    .chain(compiled.backups.iter().copied())
                                    .find(|id| !Self::is_down(&dynamic, *id))
                            } else if selection_changed {
                                // An explicit choice gets a fresh start.
                                dynamic.health.remove(&selected);
                                Some(selected)
                            } else {
                                match before {
                                    // Keep a healthy replacement until the user
                                    // opts back in to automatic return, or removes it.
                                    Some(current)
                                        if current != selected
                                            && (Self::is_down(&dynamic, selected)
                                                || !config.failover.return_to_primary)
                                            && compiled.backups.contains(&current)
                                            && !Self::is_down(&dynamic, current) =>
                                    {
                                        Some(current)
                                    }
                                    // An exhausted route can gain an eligible
                                    // backup from this very configuration edit.
                                    _ => std::iter::once(selected)
                                        .chain(compiled.backups.iter().copied())
                                        .find(|id| !Self::is_down(&dynamic, *id)),
                                }
                            }
                        }
                        None => None,
                    }
                }
                ProxyMode::Rotation => match before {
                    Some(current) if compiled.pool.contains(&current) && !selection_changed => {
                        Some(current)
                    }
                    _ => Self::pick_next(&compiled, &dynamic, None),
                },
                ProxyMode::Direct | ProxyMode::System | ProxyMode::Pac => None,
            };
            if next != before {
                dynamic.current = next;
                dynamic.connections = 0;
                dynamic.last_switch = Instant::now();
                events.push(RouterEvent::Switched {
                    from: before,
                    to: next,
                    reason: SwitchReason::Config,
                });
            }
        }
        self.retire_stale_tunnels();
        self.emit(events);
    }

    /// Next proxy of the rotation after `after`, per strategy.
    fn pick_next(compiled: &Compiled, dynamic: &Dynamic, after: Option<i64>) -> Option<i64> {
        let pool = &compiled.pool;
        if pool.is_empty() {
            return None;
        }
        let skip_unhealthy = compiled.config.rotation.skip_unhealthy;
        let is_healthy = |id: i64| !skip_unhealthy || !Self::is_down(dynamic, id);
        let mut any_healthy = false;
        let mut other_healthy = 0usize;
        let mut other_all = 0usize;
        let mut first_healthy = None;
        for &id in pool {
            let healthy = is_healthy(id);
            if healthy {
                if !any_healthy {
                    first_healthy = Some(id);
                }
                any_healthy = true;
            }
            if Some(id) != after {
                other_all += 1;
                if healthy {
                    other_healthy += 1;
                }
            }
        }
        let use_healthy = any_healthy;
        let eligible = |id: i64| Some(id) != after && (!use_healthy || is_healthy(id));
        let other_count = if use_healthy {
            other_healthy
        } else {
            other_all
        };
        if other_count == 0 {
            // Only `after` itself (or a single-member pool) is eligible.
            return if use_healthy {
                first_healthy
            } else {
                pool.first().copied()
            };
        }
        match compiled.config.rotation.strategy {
            RotationStrategy::RoundRobin => {
                // First eligible candidate after the current one in pool order.
                let position = after.and_then(|a| pool.iter().position(|id| *id == a));
                match position {
                    Some(position) => pool
                        .iter()
                        .cycle()
                        .skip(position + 1)
                        .take(pool.len())
                        .copied()
                        .find(|&id| eligible(id)),
                    None => pool.iter().copied().find(|&id| eligible(id)),
                }
            }
            RotationStrategy::Random => {
                let target = (random_u64() % other_count as u64) as usize;
                pool.iter().copied().filter(|&id| eligible(id)).nth(target)
            }
            RotationStrategy::LowestLatency => pool
                .iter()
                .copied()
                .filter(|&id| eligible(id))
                .min_by_key(|id| compiled.config.latency.get(id).copied().unwrap_or(u32::MAX)),
        }
    }

    /// The proxy a site sticks to in per-site rotation: rendezvous hashing,
    /// so a proxy going down only moves the sites that were on it. `None`
    /// when every pool member is down and health is meant to matter here -
    /// the caller's own kill-switch handling then applies, same as for
    /// every other mode, instead of this one quietly handing back a proxy
    /// it already knows is down.
    fn sticky_pick(compiled: &Compiled, dynamic: &Dynamic, host: &str) -> Option<i64> {
        let prefix = site_hash(dynamic.sticky_seed, rules::site_key(host));
        let skip_unhealthy = compiled.config.rotation.skip_unhealthy;
        compiled
            .pool
            .iter()
            .copied()
            .filter(|id| !skip_unhealthy || !Self::is_down(dynamic, *id))
            .max_by_key(|id| member_score(prefix, *id))
    }

    fn decide_with(compiled: &Compiled, dynamic: &Dynamic, scope: Scope, host: &str) -> Decision {
        Self::decide_excluding(compiled, dynamic, scope, host, &[])
    }

    fn decide_excluding(
        compiled: &Compiled,
        dynamic: &Dynamic,
        scope: Scope,
        host: &str,
        excluded: &[i64],
    ) -> Decision {
        let config = &compiled.config;
        let ip = rules::destination_ip(host);
        let matched = (scope == Scope::Default)
            .then(|| rules::first_match_with_ip(&config.rules, host, ip))
            .flatten();
        if let Some(rule) = matched {
            // An explicit Block rule takes precedence over the loopback bypass
            // so users can block specific local addresses if desired.
            if rule.action == RuleAction::Block {
                return Decision::Block {
                    why: BlockWhy::Rule(rule.id),
                };
            }
        }
        if config.bypass_local && rules::is_loopback_with_ip(host, ip) {
            return Decision::Direct { why: Why::Local };
        }
        if let Scope::Pinned(id) = scope {
            return match config.proxies.get(&id) {
                Some(upstream) => Decision::Proxy {
                    upstream: upstream.clone(),
                    why: Why::Pinned,
                },
                None => Decision::Block {
                    why: BlockWhy::PinnedProxyUnavailable,
                },
            };
        }
        if let Some(rule) = matched {
            return match rule.action {
                RuleAction::Direct => Decision::Direct {
                    why: Why::Rule(rule.id),
                },
                RuleAction::Block => Decision::Block {
                    why: BlockWhy::Rule(rule.id),
                },
                RuleAction::Proxy if rule.proxy_pool.is_some() => {
                    let upstream = config.rule_pools.get(&rule.id).and_then(|members| {
                        members
                            .iter()
                            .filter(|&&id| !Self::is_down(dynamic, id) && !excluded.contains(&id))
                            .find_map(|id| config.proxies.get(id))
                    });
                    match upstream {
                        Some(upstream) => Decision::Proxy {
                            upstream: upstream.clone(),
                            why: Why::Rule(rule.id),
                        },
                        None => Decision::Block {
                            why: BlockWhy::RuleProxyUnavailable(rule.id),
                        },
                    }
                }
                RuleAction::Proxy => match rule.proxy_id.and_then(|id| config.proxies.get(&id)) {
                    Some(upstream) => Decision::Proxy {
                        upstream: upstream.clone(),
                        why: Why::Rule(rule.id),
                    },
                    None => Decision::Block {
                        why: BlockWhy::RuleProxyUnavailable(rule.id),
                    },
                },
            };
        }
        if config.bypass_local && rules::is_local_destination_with_ip(host, ip) {
            return Decision::Direct { why: Why::Local };
        }
        let (chosen, why) = match config.mode {
            ProxyMode::Direct | ProxyMode::System | ProxyMode::Pac => {
                return Decision::Direct {
                    why: Why::DirectMode,
                }
            }
            ProxyMode::Fixed => (
                dynamic.current,
                if dynamic.current == config.selected {
                    Why::Selected
                } else {
                    Why::Failover
                },
            ),
            ProxyMode::Rotation if config.rotation.sticky_per_site => {
                (Self::sticky_pick(compiled, dynamic, host), Why::Rotation)
            }
            ProxyMode::Rotation => (dynamic.current, Why::Rotation),
        };
        match chosen.and_then(|id| config.proxies.get(&id)) {
            Some(upstream) => Decision::Proxy {
                upstream: upstream.clone(),
                why,
            },
            None if config.kill_switch => Decision::Block {
                why: BlockWhy::KillSwitch,
            },
            None => Decision::Direct {
                why: Why::DirectFallback,
            },
        }
    }

    /// The route a new connection to `host` would take, without counting it.
    pub fn peek(&self, scope: Scope, host: &str) -> Decision {
        let (compiled, dynamic) = self.snapshot();
        Self::decide_with(&compiled, &dynamic, scope, host)
    }

    /// Re-evaluates an attempt without recounting it. Only a pool rule
    /// skips a member that failed earlier in this same request. Shared
    /// health still uses its usual failure threshold for later requests.
    pub(super) fn peek_retry(&self, scope: Scope, host: &str, excluded: &[i64]) -> Decision {
        let (compiled, dynamic) = self.snapshot();
        Self::decide_excluding(&compiled, &dynamic, scope, host, excluded)
    }

    /// Decides the route of a new connection to `host` (a normalized
    /// destination, see [`rules::normalize_destination`]).
    pub fn decide(&self, scope: Scope, host: &str) -> Decision {
        let mut events = Vec::new();
        let decision = {
            let (compiled, mut dynamic) = self.snapshot();
            let decision = Self::decide_with(&compiled, &dynamic, scope, host);
            // Rotation by connection count applies to the shared current
            // proxy of the default route.
            let rotation = &compiled.config.rotation;
            if scope == Scope::Default
                && compiled.config.mode == ProxyMode::Rotation
                && !rotation.sticky_per_site
                && rotation.every_connections > 0
                && matches!(
                    &decision,
                    Decision::Proxy { upstream, why: Why::Rotation }
                        if Some(upstream.id) == dynamic.current
                )
            {
                dynamic.connections = dynamic.connections.saturating_add(1);
                if dynamic.connections > rotation.every_connections {
                    let before = dynamic.current;
                    if let Some(next) = Self::pick_next(&compiled, &dynamic, before) {
                        if Some(next) != before {
                            dynamic.current = Some(next);
                            dynamic.connections = 1;
                            dynamic.last_switch = Instant::now();
                            events.push(RouterEvent::Switched {
                                from: before,
                                to: Some(next),
                                reason: SwitchReason::Connections,
                            });
                        }
                    }
                }
            }
            if events.is_empty() {
                decision
            } else {
                Self::decide_with(&compiled, &dynamic, scope, host)
            }
        };
        if !events.is_empty() {
            self.retire_stale_tunnels();
            self.emit(events);
        }
        if let Decision::Block { why } = &decision {
            // Bring the next health check forward, for this pool only when
            // a pool rule was waiting. A missing single-rule proxy has no
            // candidates to recheck.
            let proxies = match why {
                BlockWhy::KillSwitch => self.retest_on_demand(None),
                BlockWhy::RuleProxyUnavailable(id) => {
                    let members = self.compiled().config.rule_pools.get(id).cloned();
                    members
                        .as_deref()
                        .map_or_else(Vec::new, |members| self.retest_on_demand(Some(members)))
                }
                _ => Vec::new(),
            };
            if !proxies.is_empty() {
                self.emit(vec![RouterEvent::RetestWanted { proxies }]);
            }
        }
        decision
    }

    /// Proxies that are down and may be checked again right away because a
    /// connection has just been refused for want of them. Demand brings the
    /// next check forward, but no proxy is checked more often than every
    /// [`Router::DEMAND_RETEST`].
    fn retest_on_demand(&self, members: Option<&[i64]>) -> Vec<i64> {
        let mut dynamic = self.dynamic();
        let now = Instant::now();
        let mut due = Vec::new();
        let mut check_one = |id: i64, health: &mut Health| {
            if !health.down {
                return;
            }
            let last = health.last_retest.or(health.down_at);
            if last.is_none_or(|last| now.duration_since(last) >= Self::DEMAND_RETEST) {
                health.last_retest = Some(now);
                due.push(id);
            }
        };
        if let Some(members) = members {
            for &id in members {
                if let Some(health) = dynamic.health.get_mut(&id) {
                    check_one(id, health);
                }
            }
        } else {
            for (&id, health) in dynamic.health.iter_mut() {
                check_one(id, health);
            }
        }
        due.sort_unstable();
        due
    }

    /// Replaces the current proxy after it went down. Returns the events to
    /// emit.
    fn replace_current(
        compiled: &Compiled,
        dynamic: &mut Dynamic,
        reason: SwitchReason,
    ) -> Vec<RouterEvent> {
        let config = &compiled.config;
        let before = dynamic.current;
        let next = match config.mode {
            ProxyMode::Fixed => {
                // The selected proxy first if it is healthy again, then the
                // backups in order.
                config
                    .selected
                    .into_iter()
                    .chain(compiled.backups.iter().copied())
                    .find(|id| config.proxies.contains_key(id) && !Self::is_down(dynamic, *id))
            }
            ProxyMode::Rotation => {
                if config.rotation.on_failure {
                    Self::pick_next(compiled, dynamic, before)
                        .filter(|id| !Self::is_down(dynamic, *id))
                } else {
                    // Rotation on failure is off: the proxy stays current
                    // until the next scheduled rotation.
                    before
                }
            }
            _ => None,
        };
        if next == before {
            return Vec::new();
        }
        dynamic.current = next;
        dynamic.connections = 0;
        dynamic.last_switch = Instant::now();
        let mut events = vec![RouterEvent::Switched {
            from: before,
            to: next,
            reason,
        }];
        if next.is_none() {
            events.push(RouterEvent::Exhausted {
                direct: !config.kill_switch,
            });
        }
        events
    }

    fn mark_down(
        compiled: &Compiled,
        dynamic: &mut Dynamic,
        proxy: i64,
        error: &str,
    ) -> Vec<RouterEvent> {
        let health = dynamic.health.entry(proxy).or_default();
        health.last_error = Some(error.to_string());
        if health.down {
            return Vec::new();
        }
        health.down = true;
        health.down_at = Some(Instant::now());
        health.last_retest = None;
        let mut events = vec![RouterEvent::ProxyDown {
            proxy,
            error: error.to_string(),
        }];
        if dynamic.current == Some(proxy) {
            events.extend(Self::replace_current(
                compiled,
                dynamic,
                SwitchReason::Failure,
            ));
        }
        events
    }

    fn mark_up(compiled: &Compiled, dynamic: &mut Dynamic, proxy: i64) -> Vec<RouterEvent> {
        let was_down = Self::is_down(dynamic, proxy);
        dynamic.health.remove(&proxy);
        let mut events = Vec::new();
        if was_down {
            events.push(RouterEvent::ProxyUp { proxy });
        }
        let config = &compiled.config;
        let before = dynamic.current;
        let next = match config.mode {
            ProxyMode::Fixed if config.selected == Some(proxy) => {
                // The selected proxy is back.
                match before {
                    Some(current) if current != proxy && !config.failover.return_to_primary => {
                        Some(current)
                    }
                    _ => Some(proxy),
                }
            }
            ProxyMode::Fixed if before.is_none() && compiled.backups.contains(&proxy) => {
                Some(proxy)
            }
            ProxyMode::Rotation if before.is_none() && compiled.pool.contains(&proxy) => {
                Some(proxy)
            }
            _ => before,
        };
        if next != before {
            dynamic.current = next;
            dynamic.connections = 0;
            dynamic.last_switch = Instant::now();
            events.push(RouterEvent::Switched {
                from: before,
                to: next,
                reason: SwitchReason::Recovered,
            });
        }
        events
    }

    /// Reports the outcome of connecting through a proxy.
    pub fn report(&self, proxy: i64, outcome: Result<(), &ConnectError>) {
        self.apply_report(proxy, None, outcome);
    }

    /// The gateway can finish a handshake after a subscription replaced
    /// its endpoint under the same ID. Check identity under the health lock.
    pub(super) fn report_connection(&self, used: &Upstream, outcome: Result<(), &ConnectError>) {
        self.apply_report(used.id, Some(used), outcome);
    }

    fn apply_report(
        &self,
        proxy: i64,
        used: Option<&Upstream>,
        outcome: Result<(), &ConnectError>,
    ) {
        let events = {
            let (compiled, mut dynamic) = self.snapshot();
            let Some(current) = compiled.config.proxies.get(&proxy) else {
                return;
            };
            if used.is_some_and(|old| {
                !std::ptr::eq(old, current.as_ref()) && !old.same_connection(current)
            }) {
                return;
            }
            match outcome {
                Ok(()) => {
                    let known_bad = dynamic
                        .health
                        .get(&proxy)
                        .is_some_and(|h| h.down || h.failures > 0);
                    if known_bad {
                        Self::mark_up(&compiled, &mut dynamic, proxy)
                    } else {
                        Vec::new()
                    }
                }
                // The proxy answered; only the destination failed.
                Err(err) if !err.is_proxy_fault() => Vec::new(),
                Err(err) => {
                    let threshold = match err.kind {
                        // Credentials do not fix themselves by retrying.
                        FailureKind::AuthRequired | FailureKind::AuthFailed => 1,
                        _ => compiled.config.failover.failure_threshold.max(1),
                    };
                    let health = dynamic.health.entry(proxy).or_default();
                    health.failures = health.failures.saturating_add(1);
                    health.last_error = Some(err.detail.clone());
                    if health.failures >= threshold {
                        Self::mark_down(&compiled, &mut dynamic, proxy, &err.detail)
                    } else {
                        Vec::new()
                    }
                }
            }
        };
        if events
            .iter()
            .any(|event| matches!(event, RouterEvent::Switched { .. }))
        {
            self.retire_stale_tunnels();
        }
        self.emit(events);
    }

    /// Records the result of a check of a proxy. A working proxy honors the
    /// configured failure threshold just like regular connection failures; an
    /// already-down proxy stays down until a check succeeds.
    pub fn mark_checked(&self, proxy: i64, ok: bool, error: &str) {
        self.apply_check(proxy, None, ok, error);
    }

    pub(super) fn mark_probed(&self, probed: &Upstream, ok: bool, error: &str) {
        self.apply_check(probed.id, Some(probed), ok, error);
    }

    fn apply_check(&self, proxy: i64, probed: Option<&Upstream>, ok: bool, error: &str) {
        let events = {
            let (compiled, mut dynamic) = self.snapshot();
            let Some(current) = compiled.config.proxies.get(&proxy) else {
                return;
            };
            if probed.is_some_and(|old| {
                !std::ptr::eq(old, current.as_ref()) && !old.same_connection(current)
            }) {
                return;
            }
            if ok {
                Self::mark_up(&compiled, &mut dynamic, proxy)
            } else {
                let threshold = compiled.config.failover.failure_threshold.max(1);
                let (was_down, failures) = {
                    let health = dynamic.health.entry(proxy).or_default();
                    health.last_error = Some(error.to_string());
                    if health.down {
                        health.last_retest = Some(Instant::now());
                        (true, health.failures)
                    } else {
                        health.failures = health.failures.saturating_add(1);
                        (false, health.failures)
                    }
                };
                if !was_down && failures >= threshold {
                    Self::mark_down(&compiled, &mut dynamic, proxy, error)
                } else {
                    Vec::new()
                }
            }
        };
        if events
            .iter()
            .any(|event| matches!(event, RouterEvent::Switched { .. }))
        {
            self.retire_stale_tunnels();
        }
        self.emit(events);
    }

    /// Moves the rotation on. Returns the new current proxy if it changed.
    pub fn rotate(&self, reason: SwitchReason) -> Option<i64> {
        let (changed, events) = {
            let (compiled, mut dynamic) = self.snapshot();
            if compiled.config.mode != ProxyMode::Rotation {
                return None;
            }
            let before = dynamic.current;
            // Per-site rotation reshuffles which proxy each site maps to.
            dynamic.sticky_seed = random_u64();
            let next = Self::pick_next(&compiled, &dynamic, before);
            dynamic.last_switch = Instant::now();
            if next == before {
                (
                    compiled
                        .config
                        .rotation
                        .sticky_per_site
                        .then_some(before)
                        .flatten(),
                    Vec::new(),
                )
            } else {
                dynamic.current = next;
                dynamic.connections = 0;
                (
                    next,
                    vec![RouterEvent::Switched {
                        from: before,
                        to: next,
                        reason,
                    }],
                )
            }
        };
        self.retire_stale_tunnels();
        self.emit(events);
        changed
    }

    /// Time since the current proxy last changed.
    pub fn since_last_switch(&self) -> Duration {
        self.dynamic().last_switch.elapsed()
    }

    /// Shortest time between two checks of a proxy that is down when
    /// connections keep being refused because of it.
    pub const DEMAND_RETEST: Duration = Duration::from_secs(3);

    /// Proxies that are down and due for another check.
    pub fn due_for_retest(&self) -> Vec<i64> {
        let (compiled, mut dynamic) = self.snapshot();
        let interval = Duration::from_secs(u64::from(compiled.config.failover.retest_secs.max(5)));
        let now = Instant::now();
        let mut due = Vec::new();
        for (id, health) in dynamic.health.iter_mut() {
            if !health.down {
                continue;
            }
            let last = health.last_retest.or(health.down_at).unwrap_or(now);
            if now.duration_since(last) >= interval {
                health.last_retest = Some(now);
                due.push(*id);
            }
        }
        due.sort_unstable();
        due
    }

    fn sorted_down(dynamic: &Dynamic) -> Vec<i64> {
        let mut down: Vec<i64> = dynamic
            .health
            .iter()
            .filter(|(_, health)| health.down)
            .map(|(id, _)| *id)
            .collect();
        down.sort_unstable();
        down
    }

    /// Ranking does not need the tunnel registry or a copy of the rotation pool.
    pub(super) fn down_ids(&self) -> Vec<i64> {
        Self::sorted_down(&self.dynamic())
    }

    pub(super) fn proxy_down(&self, id: i64) -> bool {
        Self::is_down(&self.dynamic(), id)
    }

    pub(super) fn route_status(&self) -> RouteStatus {
        let (compiled, dynamic) = self.snapshot();
        Self::route_fields(&compiled, &dynamic)
    }

    fn route_fields(compiled: &Compiled, dynamic: &Dynamic) -> RouteStatus {
        let config = &compiled.config;
        let proxied_mode = matches!(config.mode, ProxyMode::Fixed | ProxyMode::Rotation);
        let sticky = config.mode == ProxyMode::Rotation && config.rotation.sticky_per_site;
        let nothing_usable = proxied_mode
            && if sticky {
                // Mirrors `sticky_pick`: with health meant to matter here,
                // the pool is exhausted once every member is down, not
                // only once it is literally empty.
                if config.rotation.skip_unhealthy {
                    compiled.pool.iter().all(|id| Self::is_down(dynamic, *id))
                } else {
                    compiled.pool.is_empty()
                }
            } else {
                // `replace_current` deliberately leaves a dead proxy as
                // `current` when Rotation's own "on failure" switch is off
                // (the point of that switch: stay on it, not fail over) -
                // so a dangling id is not the only way there is nothing
                // usable; a `current` the health map itself marks down is
                // the other.
                match dynamic.current {
                    None => true,
                    Some(id) => !config.proxies.contains_key(&id) || Self::is_down(dynamic, id),
                }
            };
        RouteStatus {
            current: if sticky { None } else { dynamic.current },
            failed_over: config.mode == ProxyMode::Fixed
                && dynamic.current.is_some()
                && dynamic.current != config.selected,
            blocked: nothing_usable && config.kill_switch,
            direct_fallback: nothing_usable && !config.kill_switch,
            pool_size: compiled.pool.len(),
        }
    }

    pub fn status(&self) -> Status {
        let (compiled, dynamic) = self.snapshot();
        let config = &compiled.config;
        let route = Self::route_fields(&compiled, &dynamic);
        let down = Self::sorted_down(&dynamic);
        drop(dynamic);
        let (open_tunnels, stale_tunnels) = self
            .tunnels
            .lock()
            .map(|tunnels| {
                (
                    tunnels.len(),
                    tunnels.values().filter(|t| t.is_stale()).count(),
                )
            })
            .unwrap_or((0, 0));
        Status {
            mode: config.mode,
            selected: config.selected,
            current: route.current,
            failed_over: route.failed_over,
            blocked: route.blocked,
            direct_fallback: route.direct_fallback,
            down,
            pool: compiled.pool.clone(),
            open_tunnels,
            stale_tunnels,
        }
    }

    /// Last error text of a proxy that is down.
    pub fn proxy_error(&self, proxy: i64) -> Option<String> {
        self.proxy_health(proxy).1
    }

    pub(super) fn proxy_health(&self, proxy: i64) -> (bool, Option<String>) {
        self.dynamic()
            .health
            .get(&proxy)
            .filter(|health| health.down)
            .map_or((false, None), |health| (true, health.last_error.clone()))
    }

    // ------------------------------------------------------- host problems --

    /// Remembers why connecting to `host` failed, for the error page.
    pub fn note_problem(&self, host: &str, problem: HostProblem) {
        let mut dynamic = self.dynamic();
        dynamic.problems.retain(|(known, _, _)| known != host);
        if dynamic.problems.len() >= PROBLEM_MEMORY {
            dynamic.problems.pop_front();
        }
        dynamic
            .problems
            .push_back((host.to_string(), Instant::now(), problem));
    }

    /// The most recent problem of `host`, if it is recent enough to explain
    /// an error the user is looking at.
    pub fn problem_for(&self, host: &str) -> Option<HostProblem> {
        let dynamic = self.dynamic();
        dynamic
            .problems
            .iter()
            .rev()
            .find(|(known, at, _)| known == host && at.elapsed() < PROBLEM_TTL)
            .map(|(_, _, problem)| problem.clone())
    }

    /// The problem of `host` if it was recorded no longer than `within` ago:
    /// recent enough to be the reason for what the engine reports right now.
    pub fn recent_problem(&self, host: &str, within: Duration) -> Option<HostProblem> {
        let dynamic = self.dynamic();
        dynamic
            .problems
            .iter()
            .rev()
            .find(|(known, at, _)| known == host && at.elapsed() < within)
            .map(|(_, _, problem)| problem.clone())
    }

    pub fn clear_problem(&self, host: &str) {
        self.dynamic()
            .problems
            .retain(|(known, _, _)| known != host);
    }

    // ------------------------------------------------------------- tunnels --

    /// Registers an open connection. Dropping the guard unregisters it and
    /// adds its byte counts to the totals.
    pub fn open_tunnel(self: &Arc<Self>, scope: Scope, host: &str, via: Via) -> TunnelGuard {
        let id = self.next_tunnel.fetch_add(1, Ordering::Relaxed);
        let tunnel = Arc::new(Tunnel {
            scope,
            host: host.to_string(),
            via,
            opened: Instant::now(),
            last_activity_ms: AtomicU64::new(0),
            stale: AtomicBool::new(false),
            close: tokio::sync::Notify::new(),
            bytes_up: AtomicU64::new(0),
            bytes_down: AtomicU64::new(0),
        });
        if let Ok(mut tunnels) = self.tunnels.lock() {
            tunnels.insert(id, tunnel.clone());
        }
        if let Ok(mut traffic) = self.traffic.lock() {
            let entry = traffic.entry(via).or_default();
            entry.connections = entry.connections.saturating_add(1);
        }
        // The route was decided before the connection was established, and
        // that takes time: a rotation or a failover may have happened since,
        // after its own pass over the open connections. Judge the newcomer
        // the way that pass would have.
        let now = {
            let (compiled, dynamic) = self.snapshot();
            Self::decide_with(&compiled, &dynamic, scope, host).via()
        };
        match now {
            Some(current) if current == via => {}
            // Once a proxy is required, a direct connection may not linger.
            Some(_) if via == Via::Direct => {
                tunnel.stale.store(true, Ordering::Relaxed);
                tunnel.close.notify_one();
            }
            Some(_) => tunnel.stale.store(true, Ordering::Relaxed),
            None => {
                tunnel.stale.store(true, Ordering::Relaxed);
                tunnel.close.notify_one();
            }
        }
        TunnelGuard {
            router: self.clone(),
            id,
            tunnel,
        }
    }

    /// Counts a failed connection attempt on a route.
    pub fn count_failure(&self, via: Via) {
        if let Ok(mut traffic) = self.traffic.lock() {
            let entry = traffic.entry(via).or_default();
            entry.failures = entry.failures.saturating_add(1);
        }
    }

    pub fn traffic(&self) -> HashMap<Via, Traffic> {
        self.traffic.lock().map(|t| t.clone()).unwrap_or_default()
    }

    /// Marks open connections whose route differs from the one a new
    /// connection to the same host would take. Connections whose host is now
    /// refused or now need a proxy rather than a direct route close at once;
    /// other changed routes retire when they fall idle.
    pub fn retire_stale_tunnels(&self) {
        let snapshot: Vec<Arc<Tunnel>> = self
            .tunnels
            .lock()
            .map(|tunnels| tunnels.values().cloned().collect())
            .unwrap_or_default();
        if snapshot.is_empty() {
            return;
        }
        let (compiled, dynamic) = self.snapshot();
        for tunnel in snapshot {
            match Self::decide_with(&compiled, &dynamic, tunnel.scope, &tunnel.host).via() {
                Some(via) if via == tunnel.via => tunnel.stale.store(false, Ordering::Relaxed),
                Some(_) if tunnel.via == Via::Direct => {
                    tunnel.stale.store(true, Ordering::Relaxed);
                    tunnel.close.notify_one();
                }
                Some(_) => tunnel.stale.store(true, Ordering::Relaxed),
                None => {
                    tunnel.stale.store(true, Ordering::Relaxed);
                    tunnel.close.notify_one();
                }
            }
        }
    }

    /// Closes stale connections that have been idle for `idle`. Returns how
    /// many were told to close. Called periodically by the gateway.
    pub fn reap_idle_stale(&self, idle: Duration) -> usize {
        let Ok(tunnels) = self.tunnels.lock() else {
            return 0;
        };
        let mut closed = 0;
        for tunnel in tunnels.values() {
            if tunnel.is_stale() && tunnel.idle_for() >= idle {
                tunnel.close.notify_one();
                closed += 1;
            }
        }
        closed
    }

    /// Marks every open tunnel stale so idle or half-open connections left
    /// behind by sleep/wake or a network change are reaped once idle without
    /// interrupting an active transfer.
    pub fn mark_all_tunnels_stale(&self) -> usize {
        let Ok(tunnels) = self.tunnels.lock() else {
            return 0;
        };
        for tunnel in tunnels.values() {
            tunnel.stale.store(true, Ordering::Relaxed);
        }
        tunnels.len()
    }

    /// Closes every open connection (shutdown, or the user asked for it).
    pub fn close_all_tunnels(&self) {
        if let Ok(tunnels) = self.tunnels.lock() {
            for tunnel in tunnels.values() {
                tunnel.stale.store(true, Ordering::Relaxed);
                tunnel.close.notify_one();
            }
        }
    }

    pub fn open_tunnel_count(&self) -> usize {
        self.tunnels.lock().map(|t| t.len()).unwrap_or(0)
    }
}

/// Keeps a tunnel registered while the gateway relays it.
pub struct TunnelGuard {
    router: Arc<Router>,
    id: u64,
    tunnel: Arc<Tunnel>,
}

impl std::ops::Deref for TunnelGuard {
    type Target = Tunnel;
    fn deref(&self) -> &Tunnel {
        &self.tunnel
    }
}

impl TunnelGuard {
    pub fn shared(&self) -> Arc<Tunnel> {
        self.tunnel.clone()
    }
}

impl Drop for TunnelGuard {
    fn drop(&mut self) {
        if let Ok(mut tunnels) = self.router.tunnels.lock() {
            tunnels.remove(&self.id);
        }
        if let Ok(mut traffic) = self.router.traffic.lock() {
            let entry = traffic.entry(self.tunnel.via).or_default();
            entry.bytes_up = entry
                .bytes_up
                .saturating_add(self.tunnel.bytes_up.load(Ordering::Relaxed));
            entry.bytes_down = entry
                .bytes_down
                .saturating_add(self.tunnel.bytes_down.load(Ordering::Relaxed));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::proxy::{
        model::ProxyKind,
        rules::{compile, SiteRule},
        upstream::Stage,
    };

    fn upstream(id: i64) -> Arc<Upstream> {
        Arc::new(Upstream {
            id,
            name: format!("proxy-{id}"),
            kind: ProxyKind::Http,
            host: format!("p{id}.example"),
            port: 8080,
            credentials: None,
            vless: None,
            hysteria2: None,
        })
    }

    fn config(mode: ProxyMode, ids: &[i64]) -> Config {
        Config {
            mode,
            selected: ids.first().copied(),
            kill_switch: true,
            bypass_local: true,
            proxies: ids.iter().map(|id| (*id, upstream(*id))).collect(),
            order: ids.to_vec(),
            ..Config::default()
        }
    }

    fn rule(id: i64, pattern: &str, action: RuleAction, proxy_id: Option<i64>) -> SiteRule {
        SiteRule {
            id,
            position: id,
            pattern: pattern.into(),
            action,
            proxy_id,
            proxy_pool: None,
            enabled: true,
            note: String::new(),
        }
    }

    fn proxy_fault() -> ConnectError {
        ConnectError::new(
            FailureKind::Refused,
            Stage::Proxy,
            "the proxy refused the connection",
        )
    }

    fn target_fault() -> ConnectError {
        ConnectError::new(FailureKind::Refused, Stage::Target, "the site refused")
    }

    fn via(router: &Router, host: &str) -> Option<Via> {
        router.decide(Scope::Default, host).via()
    }

    fn events(router: &Router) -> Arc<Mutex<Vec<RouterEvent>>> {
        let log = Arc::new(Mutex::new(Vec::new()));
        let sink = log.clone();
        router.set_listener(Arc::new(move |event| sink.lock().unwrap().push(event)));
        log
    }

    fn fail(router: &Router, proxy: i64, times: usize) {
        for _ in 0..times {
            router.report(proxy, Err(&proxy_fault()));
        }
    }

    #[test]
    fn explicit_block_rule_overrides_loopback_bypass() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[]);
        cfg.bypass_local = true;
        cfg.rules = compile(&[rule(42, "127.0.0.1", RuleAction::Block, None)]);
        router.configure(cfg);
        assert!(matches!(
            router.decide(Scope::Default, "127.0.0.1"),
            Decision::Block {
                why: BlockWhy::Rule(42)
            }
        ));
        // Unmatched loopback addresses still bypass locally.
        assert!(matches!(
            router.decide(Scope::Default, "localhost"),
            Decision::Direct { why: Why::Local }
        ));
    }

    #[test]
    fn renewed_profile_does_not_inherit_failures_or_late_results_from_the_old_connection() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.failover.failure_threshold = 1;
        let old = cfg.proxies[&1].clone();
        router.configure(cfg.clone());
        router.mark_probed(&old, false, "old failure");
        assert_eq!(router.status().down, [1]);
        let current = Arc::make_mut(cfg.proxies.get_mut(&1).unwrap());
        current.name = "Renamed".to_string();
        router.configure(cfg.clone());
        assert_eq!(router.status().down, [1]);
        Arc::make_mut(cfg.proxies.get_mut(&1).unwrap()).port += 1;
        router.configure(cfg);
        router.mark_probed(&old, false, "late");
        assert!(router.status().down.is_empty());
        assert_eq!(via(&router, "example.org"), Some(Via::Proxy(1)));
    }

    #[test]
    fn newly_added_backup_recovers_an_exhausted_route_without_direct_fallback() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        router.configure(cfg.clone());
        fail(&router, 1, 2);
        assert_eq!(via(&router, "example.org"), None);
        cfg.failover.backups = vec![2];
        router.configure(cfg);
        assert_eq!(via(&router, "example.org"), Some(Via::Proxy(2)));
        assert_eq!(router.status().down, [1]);
    }

    #[test]
    fn unrelated_edits_do_not_force_return_to_primary_when_disabled() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.failover.backups = vec![2];
        cfg.failover.return_to_primary = false;
        router.configure(cfg.clone());
        fail(&router, 1, 2);
        router.mark_checked(1, true, "");
        assert_eq!(via(&router, "example.org"), Some(Via::Proxy(2)));
        cfg.failover.retest_secs += 1;
        router.configure(cfg.clone());
        assert_eq!(via(&router, "example.org"), Some(Via::Proxy(2)));
        cfg.failover.backups.clear();
        router.configure(cfg);
        assert_eq!(via(&router, "example.org"), Some(Via::Proxy(1)));
    }

    #[test]
    fn direct_mode_goes_direct() {
        let router = Router::new();
        router.configure(config(ProxyMode::Direct, &[1]));
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Direct {
                why: Why::DirectMode
            }
        ));
    }

    #[test]
    fn toolbar_matches_full_status_across_rotation_and_failure() {
        let router = Router::new();
        for mode in [ProxyMode::Direct, ProxyMode::Fixed, ProxyMode::Rotation] {
            for sticky in [false, true] {
                let mut cfg = config(mode, &[1, 2]);
                cfg.rotation.sticky_per_site = sticky;
                cfg.selected = Some(1);
                router.configure(cfg);
                for id in [1, 2] {
                    router.mark_checked(id, false, "offline");
                    let full = router.status();
                    assert_eq!(router.route_status(), RouteStatus::from(&full));
                    assert_eq!(router.proxy_down(id), full.down.contains(&id));
                    router.mark_checked(id, true, "");
                }
            }
        }
    }

    #[test]
    fn fixed_mode_uses_the_selected_proxy() {
        let router = Router::new();
        router.configure(config(ProxyMode::Fixed, &[1, 2]));
        match router.decide(Scope::Default, "example.com") {
            Decision::Proxy { upstream, why } => {
                assert_eq!(upstream.id, 1);
                assert_eq!(why, Why::Selected);
            }
            other => panic!("{other:?}"),
        }
        let status = router.status();
        assert_eq!(
            (status.current, status.failed_over, status.blocked),
            (Some(1), false, false)
        );
    }

    #[test]
    fn local_destinations_bypass_only_when_enabled() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        router.configure(cfg.clone());
        for host in ["localhost", "192.168.1.1", "intranet", "::1"] {
            assert_eq!(via(&router, host), Some(Via::Direct), "{host}");
        }
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));

        cfg.bypass_local = false;
        router.configure(cfg);
        assert_eq!(via(&router, "192.168.1.1"), Some(Via::Proxy(1)));
    }

    #[test]
    fn rules_take_precedence_in_order() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.rules = compile(&[
            rule(10, "direct.example", RuleAction::Direct, None),
            rule(11, "via2.example", RuleAction::Proxy, Some(2)),
            rule(12, "*.ads.example", RuleAction::Block, None),
            rule(13, "192.168.0.0/16", RuleAction::Proxy, Some(2)),
        ]);
        router.configure(cfg);
        assert_eq!(via(&router, "www.direct.example"), Some(Via::Direct));
        assert_eq!(via(&router, "api.via2.example"), Some(Via::Proxy(2)));
        assert!(matches!(
            router.decide(Scope::Default, "x.ads.example"),
            Decision::Block {
                why: BlockWhy::Rule(12)
            }
        ));
        // A rule beats the local bypass.
        assert_eq!(via(&router, "192.168.5.5"), Some(Via::Proxy(2)));
        assert_eq!(via(&router, "other.example"), Some(Via::Proxy(1)));
    }

    #[test]
    fn rules_apply_in_direct_mode_too() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[1]);
        cfg.rules = compile(&[rule(1, "work.example", RuleAction::Proxy, Some(1))]);
        router.configure(cfg);
        assert_eq!(via(&router, "git.work.example"), Some(Via::Proxy(1)));
        assert_eq!(via(&router, "example.com"), Some(Via::Direct));
    }

    #[test]
    fn a_rule_whose_proxy_is_gone_blocks_instead_of_going_direct() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[1]);
        cfg.kill_switch = false;
        cfg.rules = compile(&[rule(5, "work.example", RuleAction::Proxy, Some(42))]);
        router.configure(cfg);
        assert!(matches!(
            router.decide(Scope::Default, "work.example"),
            Decision::Block {
                why: BlockWhy::RuleProxyUnavailable(5)
            }
        ));
    }

    fn pool_rule(id: i64, pattern: &str) -> SiteRule {
        let mut rule = rule(id, pattern, RuleAction::Proxy, None);
        rule.proxy_pool = Some(crate::proxy::rules::RulePool {
            subscription_id: 1,
            code: "pool:ai".into(),
        });
        rule
    }

    #[tokio::test]
    async fn gemini_existing_rule_moves_only_dedicated_connections_and_tracks_its_pool() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[1, 2]);
        router.configure(cfg.clone());
        let rpc = "geminiweb-pa.clients6.google.com";
        let old = router.open_tunnel(Scope::Default, rpc, Via::Direct);
        let mail = router.open_tunnel(Scope::Default, "mail.google.com", Via::Direct);
        old.touch();
        mail.touch();
        cfg.rules = compile(&[pool_rule(5, "gemini.google.com\naistudio.google.com")]);
        cfg.rule_pools.insert(5, Arc::from([1, 2]));
        router.configure(cfg.clone());
        let hosts = [
            "gemini.google.com",
            rpc,
            "gemini.gstatic.com",
            "geminiweb-pa.googleapis.com",
        ];
        for host in hosts {
            assert_eq!(via(&router, host), Some(Via::Proxy(1)), "{host}");
        }
        tokio::time::timeout(Duration::from_millis(200), old.closed())
            .await
            .unwrap();
        assert!(!mail.is_stale());
        for host in [
            "www.google.com",
            "accounts.google.com",
            "mail.google.com",
            "other.clients6.google.com",
            "geminiweb-pa.clients6.google.com.example",
            "other.gemini.gstatic.com",
            "www.gstatic.com",
        ] {
            assert_eq!(via(&router, host), Some(Via::Direct), "{host}");
        }
        cfg.rule_pools.insert(5, Arc::from([2]));
        router.configure(cfg.clone());
        for host in hosts {
            assert_eq!(via(&router, host), Some(Via::Proxy(2)));
        }
        cfg.rule_pools.clear();
        router.configure(cfg.clone());
        for host in hosts {
            assert!(matches!(
                router.decide(Scope::Default, host),
                Decision::Block {
                    why: BlockWhy::RuleProxyUnavailable(5)
                }
            ));
        }
        cfg.rules.clear();
        router.configure(cfg);
        assert_eq!(via(&router, rpc), Some(Via::Direct));
    }

    #[test]
    fn gemini_companions_respect_explicit_routes_and_the_winning_page_rule() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[1, 2]);
        let mut page = rule(1, "gemini.google.com", RuleAction::Proxy, Some(1));
        cfg.rules = compile(&[
            page.clone(),
            rule(
                2,
                "=geminiweb-pa.clients6.google.com",
                RuleAction::Direct,
                None,
            ),
            rule(3, "gstatic.com", RuleAction::Block, None),
            rule(4, "geminiweb-pa.googleapis.com", RuleAction::Proxy, Some(2)),
        ]);
        router.configure(cfg.clone());
        assert_eq!(
            via(&router, "geminiweb-pa.clients6.google.com"),
            Some(Via::Direct)
        );
        assert_eq!(via(&router, "gemini.gstatic.com"), None);
        assert_eq!(
            via(&router, "geminiweb-pa.googleapis.com"),
            Some(Via::Proxy(2))
        );
        for action in [RuleAction::Direct, RuleAction::Block] {
            cfg.rules = compile(&[rule(0, "gemini.google.com", action, None), page.clone()]);
            router.configure(cfg.clone());
            assert_eq!(via(&router, "gemini.gstatic.com"), Some(Via::Direct));
        }
        page.pattern = "=gemini.google.com".into();
        cfg.rules = compile(&[page.clone()]);
        router.configure(cfg.clone());
        assert_eq!(
            via(&router, "geminiweb-pa.clients6.google.com"),
            Some(Via::Direct)
        );
        page.pattern = "gemini.google.com".into();
        page.enabled = false;
        cfg.rules = compile(&[page]);
        router.configure(cfg);
        assert_eq!(via(&router, "gemini.gstatic.com"), Some(Via::Direct));
    }

    #[test]
    fn ranked_rule_stays_on_healthy_member_until_removed_or_down() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[1, 2, 3]);
        cfg.rules = compile(&[pool_rule(5, "work.example")]);
        cfg.rule_pools.insert(5, Arc::from([1, 2]));
        cfg.latency.insert(1, 25);
        router.configure(cfg.clone());
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(1)));
        cfg.rule_pools.insert(5, Arc::from([2, 1]));
        cfg.latency.insert(2, 10);
        router.configure(cfg.clone());
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(1)));
        for _ in 0..cfg.failover.failure_threshold {
            router.mark_checked(1, false, "offline");
        }
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(2)));
        cfg.rule_pools.insert(5, Arc::from([3]));
        router.configure(cfg);
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(3)));
    }

    #[test]
    fn a_pool_rule_retries_and_recovers_without_using_the_default_proxy() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2, 3]);
        cfg.selected = Some(3);
        cfg.kill_switch = false;
        cfg.failover.failure_threshold = 1;
        cfg.rules = compile(&[pool_rule(5, "work.example")]);
        cfg.rule_pools.insert(5, Arc::from([1, 2]));
        router.configure(cfg);

        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(1)));
        assert_eq!(
            router
                .peek_retry(Scope::Default, "work.example", &[1])
                .via(),
            Some(Via::Proxy(2))
        );
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(1)));
        assert_eq!(via(&router, "other.example"), Some(Via::Proxy(3)));

        fail(&router, 1, 1);
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(2)));
        fail(&router, 2, 1);
        assert!(matches!(
            router.decide(Scope::Default, "work.example"),
            Decision::Block {
                why: BlockWhy::RuleProxyUnavailable(5)
            }
        ));
        assert_eq!(via(&router, "other.example"), Some(Via::Proxy(3)));

        router.mark_checked(1, true, "");
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(1)));
    }

    #[test]
    fn a_pool_rule_does_not_count_towards_default_rotation() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Rotation, &[1, 2]);
        cfg.rotation.every_connections = 1;
        cfg.rules = compile(&[pool_rule(5, "work.example")]);
        cfg.rule_pools.insert(5, Arc::from([1]));
        router.configure(cfg);
        assert_eq!(router.status().current, Some(1));
        for _ in 0..3 {
            assert_eq!(via(&router, "work.example"), Some(Via::Proxy(1)));
            assert_eq!(router.status().current, Some(1));
        }
        assert_eq!(via(&router, "other.example"), Some(Via::Proxy(1)));
        assert_eq!(via(&router, "other.example"), Some(Via::Proxy(2)));
    }

    #[test]
    fn pinned_scope_never_leaves_its_proxy() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[1, 2]);
        cfg.kill_switch = false;
        cfg.rules = compile(&[rule(1, "example.com", RuleAction::Direct, None)]);
        router.configure(cfg);
        // Rules, the local bypass and the mode do not apply.
        for host in ["example.com", "192.168.1.1", "other.example"] {
            assert_eq!(
                router.decide(Scope::Pinned(2), host).via(),
                Some(Via::Proxy(2)),
                "{host}"
            );
        }
        // Loopback (OAuth callbacks, local dev servers) still goes direct when
        // bypass_local is enabled, because a remote proxy cannot reach 127.0.0.1.
        for host in ["localhost", "127.0.0.1", "::1"] {
            assert_eq!(
                router.decide(Scope::Pinned(2), host).via(),
                Some(Via::Direct),
                "{host}"
            );
        }
        // Even when the proxy keeps failing, the tab is never sent direct.
        fail(&router, 2, 5);
        assert_eq!(
            router.decide(Scope::Pinned(2), "example.com").via(),
            Some(Via::Proxy(2))
        );
        assert!(matches!(
            router.decide(Scope::Pinned(99), "example.com"),
            Decision::Block {
                why: BlockWhy::PinnedProxyUnavailable
            }
        ));
    }

    /// A connection is routed when it starts and registered when it is
    /// established. A route change in between must still reach it.
    #[test]
    fn a_connection_established_after_the_route_changed_is_stale_from_the_start() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.failover.backups = vec![2];
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        // Routed through proxy 1...
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        // ...which fails over to 2 while the connection is still opening.
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));
        let late = router.open_tunnel(Scope::Default, "example.com", Via::Proxy(1));
        assert!(late.stale.load(Ordering::Relaxed));
        // It is closed as soon as it is idle, like any connection on an old
        // route; one on the current route is left alone.
        let current = router.open_tunnel(Scope::Default, "example.com", Via::Proxy(2));
        assert!(!current.stale.load(Ordering::Relaxed));
        assert_eq!(router.reap_idle_stale(Duration::ZERO), 1);
    }

    /// With a mandatory proxy and nothing usable left, a connection that
    /// finishes opening on a route that is no longer allowed is told to
    /// close at once.
    #[test]
    fn a_connection_established_on_a_route_that_is_now_refused_is_closed() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), None);
        let late = router.open_tunnel(Scope::Default, "example.com", Via::Proxy(1));
        assert!(late.stale.load(Ordering::Relaxed));
        // The permit to close is already there for whoever waits on it.
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_time()
            .build()
            .unwrap();
        runtime.block_on(async {
            tokio::time::timeout(Duration::from_secs(2), late.close.notified())
                .await
                .expect("told to close");
        });
    }

    /// The user pressing "try again" should not have to wait for the
    /// scheduled re-check of a proxy that may already be back.
    #[test]
    fn a_refused_connection_brings_the_re_check_forward() {
        let router = Router::new();
        let log = events(&router);
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        fail(&router, 1, 1);
        let wanted = || {
            log.lock()
                .unwrap()
                .iter()
                .filter(|event| matches!(event, RouterEvent::RetestWanted { .. }))
                .count()
        };
        // Refused right after the failure: the proxy has only just been
        // found down, checking it again at once would tell nothing new.
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Block {
                why: BlockWhy::KillSwitch
            }
        ));
        assert_eq!(wanted(), 0);
        // A few seconds later a refusal asks for a check - once, however
        // many connections are refused in the meantime.
        let earlier = Instant::now()
            .checked_sub(Router::DEMAND_RETEST + Duration::from_secs(1))
            .expect("the clock has run for a few seconds");
        router.dynamic().health.get_mut(&1).unwrap().down_at = Some(earlier);
        for host in ["example.com", "example.org", "example.net"] {
            assert!(matches!(
                router.decide(Scope::Default, host),
                Decision::Block { .. }
            ));
        }
        assert_eq!(wanted(), 1);
        assert!(log
            .lock()
            .unwrap()
            .contains(&RouterEvent::RetestWanted { proxies: vec![1] }));
        // A destination that never needed the proxy asks for nothing.
        assert_eq!(via(&router, "192.168.1.1"), Some(Via::Direct));
        assert_eq!(wanted(), 1);
    }

    #[test]
    fn kill_switch_blocks_when_the_only_proxy_dies() {
        let router = Router::new();
        let log = events(&router);
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.failover.failure_threshold = 2;
        router.configure(cfg);

        // One failure is not enough.
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        fail(&router, 1, 1);
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Block {
                why: BlockWhy::KillSwitch
            }
        ));
        let status = router.status();
        assert!(status.blocked && !status.direct_fallback);
        assert_eq!(status.down, vec![1]);
        let log = log.lock().unwrap().clone();
        assert!(log.contains(&RouterEvent::Exhausted { direct: false }));
        assert!(log
            .iter()
            .any(|e| matches!(e, RouterEvent::ProxyDown { proxy: 1, .. })));
        // Local destinations still work: they never needed the proxy.
        assert_eq!(via(&router, "192.168.1.1"), Some(Via::Direct));
    }

    #[test]
    fn without_kill_switch_the_fallback_is_direct_and_reported() {
        let router = Router::new();
        let log = events(&router);
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.kill_switch = false;
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        fail(&router, 1, 1);
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Direct {
                why: Why::DirectFallback
            }
        ));
        assert!(router.status().direct_fallback);
        assert!(log
            .lock()
            .unwrap()
            .contains(&RouterEvent::Exhausted { direct: true }));
    }

    #[test]
    fn failures_of_the_destination_do_not_count_against_the_proxy() {
        let router = Router::new();
        router.configure(config(ProxyMode::Fixed, &[1]));
        for _ in 0..10 {
            router.report(1, Err(&target_fault()));
        }
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        assert!(router.status().down.is_empty());
    }

    #[test]
    fn a_success_resets_the_failure_count() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.failover.failure_threshold = 3;
        router.configure(cfg);
        fail(&router, 1, 2);
        router.report(1, Ok(()));
        fail(&router, 1, 2);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
    }

    #[test]
    fn rejected_credentials_take_a_proxy_down_at_once() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.failover.failure_threshold = 5;
        router.configure(cfg);
        let err = ConnectError::new(FailureKind::AuthFailed, Stage::Proxy, "rejected");
        router.report(1, Err(&err));
        assert_eq!(router.status().down, vec![1]);
        assert_eq!(router.proxy_error(1).as_deref(), Some("rejected"));
    }

    #[test]
    fn failover_walks_the_backups_in_order() {
        let router = Router::new();
        let log = events(&router);
        let mut cfg = config(ProxyMode::Fixed, &[1, 2, 3, 4]);
        cfg.failover.backups = vec![3, 2];
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);

        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(3)));
        assert!(router.status().failed_over);
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Proxy {
                why: Why::Failover,
                ..
            }
        ));
        fail(&router, 3, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));
        // 4 is not a backup: after 2 nothing is left.
        fail(&router, 2, 1);
        assert_eq!(via(&router, "example.com"), None);
        let switches: Vec<_> = log
            .lock()
            .unwrap()
            .iter()
            .filter_map(|e| match e {
                RouterEvent::Switched { from, to, reason } => Some((*from, *to, *reason)),
                _ => None,
            })
            .collect();
        assert_eq!(
            switches,
            vec![
                (None, Some(1), SwitchReason::Config),
                (Some(1), Some(3), SwitchReason::Failure),
                (Some(3), Some(2), SwitchReason::Failure),
                (Some(2), None, SwitchReason::Failure),
            ]
        );
    }

    #[test]
    fn failover_uses_the_group_of_the_selected_proxy() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2, 3, 4]);
        cfg.groups = [(1, "EU"), (2, "US"), (3, "EU"), (4, "EU")]
            .into_iter()
            .map(|(id, g)| (id, g.to_string()))
            .collect();
        cfg.failover.failure_threshold = 1;
        router.configure(cfg.clone());
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(3)));

        // With grouping off and no explicit backups there is no failover.
        let router = Router::new();
        cfg.failover.use_group = false;
        router.configure(cfg.clone());
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), None);

        // Failover disabled entirely.
        let router = Router::new();
        cfg.failover.use_group = true;
        cfg.failover.enabled = false;
        router.configure(cfg);
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), None);
    }

    #[test]
    fn a_config_change_does_not_get_stuck_reverting_to_a_still_down_selected_proxy() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2, 3]);
        cfg.groups = [(1, "EU"), (2, "EU"), (3, "US")]
            .into_iter()
            .map(|(id, g)| (id, g.to_string()))
            .collect();
        cfg.failover.use_group = true;
        cfg.failover.failure_threshold = 1;
        router.configure(cfg.clone());
        // 1 fails over to 2 (its only group-mate).
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));

        // Regrouped - as `proxy.set_group` could do - so 2 is no longer a
        // backup for 1, but 3 now is, and 1 itself is still down. This is
        // not a failure report (no `fail()` here), just a `configure()`
        // triggered by the unrelated config edit.
        cfg.groups = [(1, "EU"), (2, "US"), (3, "EU")]
            .into_iter()
            .map(|(id, g)| (id, g.to_string()))
            .collect();
        router.configure(cfg.clone());
        // Must move to the new, healthy, group-eligible backup - not revert
        // to 1 (still down) just because 2 stopped being eligible, and not
        // get stuck on 2 (no longer eligible) either.
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(3)));

        // If nothing healthy is eligible at all, the kill switch engages
        // rather than reverting to the still-down selected proxy.
        fail(&router, 3, 1);
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Block {
                why: BlockWhy::KillSwitch
            }
        ));
        router.configure(cfg);
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Block {
                why: BlockWhy::KillSwitch
            }
        ));
    }

    #[test]
    fn recovery_returns_to_the_selected_proxy() {
        let router = Router::new();
        let log = events(&router);
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.failover.backups = vec![2];
        cfg.failover.failure_threshold = 1;
        router.configure(cfg.clone());
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));

        router.mark_checked(1, true, "");
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        assert!(!router.status().failed_over);
        assert!(log.lock().unwrap().contains(&RouterEvent::Switched {
            from: Some(2),
            to: Some(1),
            reason: SwitchReason::Recovered
        }));

        // With "return to primary" off the backup stays in use.
        let router = Router::new();
        cfg.failover.return_to_primary = false;
        router.configure(cfg);
        fail(&router, 1, 1);
        router.mark_checked(1, true, "");
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));
    }

    #[test]
    fn recovery_lifts_the_kill_switch_block() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.failover.backups = vec![2];
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        fail(&router, 1, 1);
        fail(&router, 2, 1);
        assert!(router.status().blocked);
        // The backup comes back first.
        router.mark_checked(2, true, "");
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));
        assert!(!router.status().blocked);
    }

    #[test]
    fn reconfiguring_keeps_failover_state_but_a_new_selection_resets_it() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.failover.backups = vec![2];
        cfg.failover.failure_threshold = 1;
        router.configure(cfg.clone());
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));

        // An unrelated change (a rule was added) must not flip back to the
        // dead proxy.
        cfg.rules = compile(&[rule(1, "x.example", RuleAction::Direct, None)]);
        router.configure(cfg.clone());
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));

        // Choosing a proxy explicitly gives it a fresh start.
        cfg.selected = Some(2);
        router.configure(cfg.clone());
        cfg.selected = Some(1);
        router.configure(cfg);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        assert!(router.status().down.is_empty());
    }

    #[test]
    fn deleting_the_selected_proxy_engages_the_kill_switch() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        router.configure(cfg.clone());
        cfg.proxies.clear();
        cfg.order.clear();
        router.configure(cfg.clone());
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Block {
                why: BlockWhy::KillSwitch
            }
        ));
        cfg.kill_switch = false;
        router.configure(cfg);
        assert!(matches!(
            router.decide(Scope::Default, "example.com"),
            Decision::Direct {
                why: Why::DirectFallback
            }
        ));
    }

    #[test]
    fn a_decision_made_while_a_reconfigure_is_mid_flight_never_mixes_the_old_and_new_config() {
        use std::{sync::mpsc, thread, time::Duration};
        let router = Router::new();
        router.configure(config(ProxyMode::Fixed, &[1]));
        let (ready_tx, ready_rx) = mpsc::channel::<()>();
        let (go_tx, go_rx) = mpsc::channel::<()>();
        let configuring = {
            let router = router.clone();
            thread::spawn(move || {
                router.configure_with(config(ProxyMode::Fixed, &[2]), false, move || {
                    // `compiled` now names proxy 2; `dynamic.current` is
                    // still proxy 1, from before this reconfigure - the
                    // one window a decision must never see as a pair.
                    let _ = ready_tx.send(());
                    let _ = go_rx.recv();
                });
            })
        };
        ready_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        let (decision_tx, decision_rx) = mpsc::channel();
        let deciding = {
            let router = router.clone();
            thread::spawn(move || {
                let _ = decision_tx.send(router.decide(Scope::Default, "example.com"));
            })
        };
        // A decision made correctly cannot have resolved yet: it needs the
        // very lock this still-paused reconfigure holds from before it
        // swapped `compiled`, and only releases once `dynamic` has caught
        // up to match.
        assert!(
            decision_rx
                .recv_timeout(Duration::from_millis(300))
                .is_err(),
            "decided while compiled already named proxy 2 but dynamic still pointed at proxy 1"
        );
        go_tx.send(()).unwrap();
        configuring.join().unwrap();
        let decision = decision_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        deciding.join().unwrap();
        // Only visible once the reconfigure fully completed: proxy 2, the
        // only one `compiled` and `dynamic` ever agreed on together.
        assert!(matches!(
            decision,
            Decision::Proxy { ref upstream, .. } if upstream.id == 2
        ));
    }

    fn rotation(ids: &[i64]) -> Config {
        let mut cfg = config(ProxyMode::Rotation, ids);
        cfg.selected = None;
        cfg
    }

    #[test]
    fn round_robin_rotation() {
        let router = Router::new();
        router.configure(rotation(&[1, 2, 3]));
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(2));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(3));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(1));
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        // Not in rotation mode: nothing happens.
        let fixed = Router::new();
        fixed.configure(config(ProxyMode::Fixed, &[1, 2]));
        assert_eq!(fixed.rotate(SwitchReason::Manual), None);
    }

    #[test]
    fn rotation_pools() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2, 3, 4]);
        cfg.favorites = [2, 4].into_iter().collect();
        cfg.rotation.pool = RotationPool::Favorites;
        router.configure(cfg.clone());
        assert_eq!(router.status().pool, vec![2, 4]);

        cfg.groups = [(1, "A"), (2, "B"), (3, "A")]
            .into_iter()
            .map(|(id, g)| (id, g.to_string()))
            .collect();
        cfg.rotation.pool = RotationPool::Group { group: "A".into() };
        router.configure(cfg.clone());
        assert_eq!(router.status().pool, vec![1, 3]);

        // An explicit list keeps its order and ignores missing proxies.
        cfg.rotation.pool = RotationPool::List {
            ids: vec![4, 99, 1, 4],
        };
        router.configure(cfg.clone());
        assert_eq!(router.status().pool, vec![4, 1]);
        // The proxy in use stays in use while it is still in the pool.
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));

        // An empty pool with the kill switch on blocks.
        cfg.rotation.pool = RotationPool::Group {
            group: "none".into(),
        };
        router.configure(cfg);
        assert_eq!(via(&router, "example.com"), None);
        assert!(router.status().blocked);
    }

    #[test]
    fn rotation_skips_dead_proxies_and_rotates_on_failure() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2, 3]);
        cfg.failover.failure_threshold = 1;
        router.configure(cfg.clone());
        // 2 dies while 1 is current: it is skipped later.
        fail(&router, 2, 1);
        assert_eq!(router.rotate(SwitchReason::Interval), Some(3));
        // The current one dies: the rotation moves on by itself.
        fail(&router, 3, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        // All dead: blocked rather than direct.
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), None);
        // One recovers.
        router.mark_checked(2, true, "");
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));

        // With rotation on failure off, the dead proxy stays current (and is
        // never replaced by a direct connection) - but `status()` must
        // still say so: it is the only thing that tells the toolbar and the
        // Proxy Manager popup that every request is actually failing.
        let router = Router::new();
        cfg.rotation.on_failure = false;
        router.configure(cfg);
        fail(&router, 1, 1);
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        let status = router.status();
        assert_eq!(status.current, Some(1));
        assert!(
            status.blocked,
            "a dead, stuck-current proxy must be reported blocked"
        );
        assert!(!status.direct_fallback);
    }

    #[test]
    fn rotation_by_connection_count() {
        let router = Router::new();
        let log = events(&router);
        let mut cfg = rotation(&[1, 2]);
        cfg.rotation.every_connections = 3;
        router.configure(cfg);
        let seen: Vec<_> = (0..8)
            .map(|_| via(&router, "example.com").unwrap())
            .collect();
        assert_eq!(
            seen,
            vec![
                Via::Proxy(1),
                Via::Proxy(1),
                Via::Proxy(1),
                Via::Proxy(2),
                Via::Proxy(2),
                Via::Proxy(2),
                Via::Proxy(1),
                Via::Proxy(1),
            ]
        );
        assert!(log.lock().unwrap().contains(&RouterEvent::Switched {
            from: Some(1),
            to: Some(2),
            reason: SwitchReason::Connections
        }));
        // Connections that do not use the rotation (rules, local) are not
        // counted.
        for _ in 0..10 {
            via(&router, "localhost");
        }
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
    }

    #[test]
    fn lowest_latency_strategy() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2, 3]);
        cfg.rotation.strategy = RotationStrategy::LowestLatency;
        cfg.latency = [(1, 300), (2, 80), (3, 120)].into_iter().collect();
        router.configure(cfg);
        // Starts on the fastest; rotating moves to the fastest of the others.
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(2)));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(3));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(2));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(3));
    }

    #[test]
    fn random_strategy_never_repeats_the_current_proxy() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2, 3, 4]);
        cfg.rotation.strategy = RotationStrategy::Random;
        router.configure(cfg);
        let mut current = via(&router, "example.com");
        for _ in 0..50 {
            let next = router.rotate(SwitchReason::Manual).map(Via::Proxy);
            assert!(next.is_some());
            assert_ne!(next, current);
            current = next;
        }
    }

    #[test]
    fn per_site_rotation_is_stable_per_site_and_spreads_sites() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2, 3, 4]);
        cfg.rotation.sticky_per_site = true;
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);

        // Hosts of one site share a proxy, and keep it.
        let first = via(&router, "www.example.com").unwrap();
        for host in ["example.com", "api.example.com", "cdn.img.example.com"] {
            for _ in 0..3 {
                assert_eq!(via(&router, host), Some(first), "{host}");
            }
        }
        // Many sites use more than one proxy.
        let sites: Vec<String> = (0..60).map(|i| format!("site{i}.example")).collect();
        let before: Vec<Via> = sites.iter().map(|s| via(&router, s).unwrap()).collect();
        let distinct: HashSet<Via> = before.iter().copied().collect();
        assert!(distinct.len() >= 3, "{distinct:?}");

        // When one proxy dies, only its sites move.
        let Via::Proxy(dead) = before[0] else {
            panic!()
        };
        fail(&router, dead, 1);
        let after: Vec<Via> = sites.iter().map(|s| via(&router, s).unwrap()).collect();
        for (was, now) in before.iter().zip(&after) {
            if *was == Via::Proxy(dead) {
                assert_ne!(now, was);
            } else {
                assert_eq!(now, was);
            }
        }
        // A rotation reshuffles the assignment.
        router.rotate(SwitchReason::Interval);
        let reshuffled: Vec<Via> = sites.iter().map(|s| via(&router, s).unwrap()).collect();
        assert_ne!(reshuffled, after);
    }

    #[test]
    fn sticky_rotation_engages_the_kill_switch_once_the_whole_pool_is_down() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2]);
        cfg.rotation.sticky_per_site = true;
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        // Both proxies down: sticky-per-site must not fall back to
        // rendezvous-hashing over dead proxies just to keep a site's
        // affinity - the kill switch is what every other mode engages here.
        fail(&router, 1, 1);
        fail(&router, 2, 1);
        for host in ["example.com", "other.example", "a-third.example"] {
            assert!(
                matches!(
                    router.decide(Scope::Default, host),
                    Decision::Block {
                        why: BlockWhy::KillSwitch
                    }
                ),
                "{host}: {:?}",
                router.decide(Scope::Default, host)
            );
        }
        assert!(router.status().blocked);
    }

    #[test]
    fn retest_schedule() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.failover.failure_threshold = 1;
        cfg.failover.retest_secs = 5;
        router.configure(cfg);
        fail(&router, 1, 1);
        // Just went down: not due yet.
        assert!(router.due_for_retest().is_empty());
        // Pretend it went down a while ago.
        {
            let mut dynamic = router.dynamic();
            let health = dynamic.health.get_mut(&1).unwrap();
            health.down_at = Some(Instant::now() - Duration::from_secs(6));
        }
        assert_eq!(router.due_for_retest(), vec![1]);
        // Handed out once per interval.
        assert!(router.due_for_retest().is_empty());
    }

    #[test]
    fn failed_check_respects_failure_threshold_before_marking_down() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2]);
        cfg.failover.backups = vec![2];
        cfg.failover.failure_threshold = 2;
        router.configure(cfg);

        // One failed probe must not bring down or fail over off a working proxy.
        router.mark_checked(1, false, "timeout");
        assert!(router.status().down.is_empty());
        assert_eq!(router.status().current, Some(1));

        // Hitting the threshold marks it down and fails over cleanly.
        router.mark_checked(1, false, "timeout");
        assert_eq!(router.status().down, vec![1]);
        assert_eq!(router.status().current, Some(2));
    }

    #[test]
    fn host_problems_are_remembered_briefly() {
        let router = Router::new();
        let problem = HostProblem {
            code: "kill_switch".into(),
            message: "blocked".into(),
            proxy: Some("Paris".into()),
        };
        router.note_problem("example.com", problem.clone());
        assert_eq!(router.problem_for("example.com"), Some(problem));
        assert_eq!(router.problem_for("other.example"), None);
        router.clear_problem("example.com");
        assert_eq!(router.problem_for("example.com"), None);
        // Bounded.
        for i in 0..(PROBLEM_MEMORY + 20) {
            router.note_problem(
                &format!("h{i}.example"),
                HostProblem {
                    code: "x".into(),
                    message: String::new(),
                    proxy: None,
                },
            );
        }
        assert_eq!(router.dynamic().problems.len(), PROBLEM_MEMORY);
        assert!(router.problem_for("h0.example").is_none());
    }

    #[tokio::test]
    async fn tunnels_on_an_old_route_are_retired_when_idle() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2]);
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);

        let busy = router.open_tunnel(Scope::Default, "busy.example", Via::Proxy(1));
        let idle = router.open_tunnel(Scope::Default, "idle.example", Via::Proxy(1));
        let pinned = router.open_tunnel(Scope::Pinned(1), "tab.example", Via::Proxy(1));
        let local = router.open_tunnel(Scope::Default, "localhost", Via::Direct);
        assert_eq!(router.open_tunnel_count(), 4);

        router.rotate(SwitchReason::Interval);
        // Connections of the default route through the old proxy are stale;
        // the tab's own proxy and local connections are not affected.
        assert!(busy.is_stale() && idle.is_stale());
        assert!(!pinned.is_stale() && !local.is_stale());
        assert_eq!(router.status().stale_tunnels, 2);

        // Only the idle one is closed; a transfer in progress continues.
        tokio::time::sleep(Duration::from_millis(60)).await;
        busy.touch();
        assert_eq!(router.reap_idle_stale(Duration::from_millis(40)), 1);
        tokio::time::timeout(Duration::from_millis(200), idle.closed())
            .await
            .expect("the idle tunnel is told to close");
        assert!(
            tokio::time::timeout(Duration::from_millis(50), busy.closed())
                .await
                .is_err()
        );

        // Rotating back makes the busy one current again.
        router.rotate(SwitchReason::Interval);
        assert!(!busy.is_stale());

        busy.bytes_up.store(100, Ordering::Relaxed);
        busy.bytes_down.store(900, Ordering::Relaxed);
        drop(busy);
        drop(idle);
        assert_eq!(router.open_tunnel_count(), 2);
        let traffic = router.traffic();
        assert_eq!(traffic[&Via::Proxy(1)].connections, 3);
        assert_eq!(traffic[&Via::Proxy(1)].bytes_down, 900);
    }

    #[tokio::test]
    async fn a_new_proxy_rule_closes_only_its_matching_direct_tunnels_immediately() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Direct, &[1]);
        router.configure(cfg.clone());
        let work = router.open_tunnel(Scope::Default, "work.example", Via::Direct);
        let other = router.open_tunnel(Scope::Default, "other.example", Via::Direct);
        work.touch();
        other.touch();
        cfg.rules = compile(&[rule(1, "work.example", RuleAction::Proxy, Some(1))]);
        router.configure(cfg);
        assert_eq!(via(&router, "work.example"), Some(Via::Proxy(1)));
        assert!(!other.is_stale());
        tokio::time::timeout(Duration::from_millis(200), work.closed())
            .await
            .unwrap();
        let late = router.open_tunnel(Scope::Default, "work.example", Via::Direct);
        tokio::time::timeout(Duration::from_millis(200), late.closed())
            .await
            .unwrap();
        assert!(tokio::time::timeout(Duration::ZERO, other.closed())
            .await
            .is_err());
    }

    #[tokio::test]
    async fn tunnels_that_are_no_longer_allowed_close_at_once() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1]);
        cfg.kill_switch = false;
        cfg.failover.failure_threshold = 1;
        router.configure(cfg.clone());
        fail(&router, 1, 1);
        // Direct fallback is in effect.
        let direct = router.open_tunnel(Scope::Default, "example.com", Via::Direct);
        direct.touch();
        assert!(!direct.is_stale());

        // The user turns the kill switch on: the direct connection must not
        // be allowed to linger, busy or not.
        cfg.kill_switch = true;
        router.configure(cfg);
        tokio::time::timeout(Duration::from_millis(200), direct.closed())
            .await
            .expect("closed immediately");
    }

    #[test]
    fn hashing_spreads_and_is_seeded() {
        let a = fnv1a(1, "example.com", 1);
        assert_ne!(a, fnv1a(1, "example.com", 2));
        assert_ne!(a, fnv1a(2, "example.com", 1));
        assert_ne!(a, fnv1a(1, "example.org", 1));
        assert_eq!(a, fnv1a(1, "example.com", 1));
    }

    #[test]
    fn round_robin_wraps_skipping_down_and_block_still_beats_loopback() {
        let router = Router::new();
        let mut cfg = rotation(&[1, 2, 3, 4]);
        cfg.failover.failure_threshold = 1;
        cfg.rules = compile(&[
            rule(10, "127.0.0.1", RuleAction::Block, None),
            rule(11, "localhost", RuleAction::Proxy, Some(1)),
        ]);
        router.configure(cfg);
        fail(&router, 2, 1);
        fail(&router, 4, 1);
        assert_eq!(router.rotate(SwitchReason::Manual), Some(3));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(1));

        // Explicit Block beats loopback bypass; Proxy rule defers to loopback bypass.
        assert!(matches!(
            router.decide(Scope::Default, "127.0.0.1"),
            Decision::Block {
                why: BlockWhy::Rule(10)
            }
        ));
        assert!(matches!(
            router.decide(Scope::Default, "localhost"),
            Decision::Direct { why: Why::Local }
        ));
    }

    #[test]
    fn pick_next_handles_all_strategies_single_member_and_all_down_fallback() {
        // Single-member pool returns itself.
        let router = Router::new();
        router.configure(rotation(&[7]));
        assert_eq!(router.rotate(SwitchReason::Manual), None);
        assert_eq!(router.status().current, Some(7));

        // LowestLatency skips down members and excludes `after`.
        let mut cfg = rotation(&[1, 2, 3]);
        cfg.rotation.strategy = RotationStrategy::LowestLatency;
        cfg.failover.failure_threshold = 1;
        cfg.latency.insert(1, 50);
        cfg.latency.insert(2, 10);
        cfg.latency.insert(3, 25);
        router.configure(cfg);
        assert_eq!(router.status().current, Some(2));
        assert_eq!(router.rotate(SwitchReason::Manual), Some(3));
        fail(&router, 2, 1);
        assert_eq!(router.rotate(SwitchReason::Manual), Some(1));

        // All down falls back to cycling pool members in order (with RoundRobin).
        let mut cfg = rotation(&[10, 20, 30]);
        cfg.rotation.strategy = RotationStrategy::RoundRobin;
        cfg.failover.failure_threshold = 1;
        router.configure(cfg);
        fail(&router, 10, 1);
        fail(&router, 20, 1);
        fail(&router, 30, 1);
        let prev = router.status().current;
        let picked = router.rotate(SwitchReason::Manual).unwrap();
        assert!([10, 20, 30].contains(&picked));
        assert_ne!(Some(picked), prev);
    }

    #[test]
    fn site_hash_and_member_score_avalanche_and_distribute_evenly() {
        let base = site_hash(0x5eed_0a11, "example.com");
        assert_eq!(base, site_hash(0x5eed_0a11, "example.com"));
        assert_ne!(base, site_hash(0x5eed_0a12, "example.com"));
        assert_ne!(base, site_hash(0x5eed_0a11, "example.org"));

        // Single-bit flips in member IDs (including 0, -1, extremes) avalanche strongly.
        let ids = [0i64, 1, 2, -1, i64::MAX, i64::MIN];
        for id in ids {
            let flipped = id ^ 1;
            let diff = (member_score(base, id) ^ member_score(base, flipped)).count_ones();
            assert!(
                diff >= 16,
                "weak avalanche for id={id}: {diff} bits flipped"
            );
        }

        // Uniform distribution across 8 members over 1,000 synthetic sites.
        let members: Vec<i64> = (101..=108).collect();
        let mut counts = vec![0usize; members.len()];
        let mut initial = Vec::with_capacity(1000);
        for i in 0..1000 {
            let site = format!("site-{i}.example");
            let hash = site_hash(0x5eed_0a11, &site);
            let (idx, &winner) = members
                .iter()
                .enumerate()
                .max_by_key(|&(_, &id)| member_score(hash, id))
                .unwrap();
            counts[idx] += 1;
            initial.push((site, winner));
        }
        for (idx, count) in counts.iter().enumerate() {
            assert!(
                (60..=210).contains(count),
                "skewed bucket for member {}: {count}/1000",
                members[idx]
            );
        }

        // Rendezvous minimal disruption: removing one member only moves its sites.
        let removed = members[3];
        let remaining: Vec<i64> = members.into_iter().filter(|&id| id != removed).collect();
        for (site, was) in initial {
            let hash = site_hash(0x5eed_0a11, &site);
            let now = *remaining
                .iter()
                .max_by_key(|&&id| member_score(hash, id))
                .unwrap();
            if was == removed {
                assert_ne!(now, removed);
            } else {
                assert_eq!(now, was, "{site} moved unexpectedly");
            }
        }
    }

    #[test]
    fn ipv6_cidr_and_wildcard_rules_match_boundaries_and_precedence() {
        let router = Router::new();
        let mut cfg = config(ProxyMode::Fixed, &[1, 2, 3]);
        cfg.bypass_local = true;
        cfg.rules = compile(&[
            rule(1, "::1", RuleAction::Block, None),
            rule(2, "2001:db8::/32", RuleAction::Proxy, Some(2)),
            rule(3, "fd00::/8", RuleAction::Proxy, Some(3)),
            rule(4, "192.168.1.0/24", RuleAction::Proxy, Some(2)),
            rule(5, "10.0.0.5", RuleAction::Proxy, Some(3)),
            rule(6, "=exact.example.com", RuleAction::Direct, None),
            rule(7, "*.example.com", RuleAction::Proxy, Some(2)),
            rule(8, "*cdn*", RuleAction::Proxy, Some(3)),
            rule(9, "<local>", RuleAction::Direct, None),
        ]);
        router.configure(cfg);

        // Explicit IPv6 block overrides bypass_local.
        assert!(matches!(
            router.decide(Scope::Default, "::1"),
            Decision::Block {
                why: BlockWhy::Rule(1)
            }
        ));
        // IPv6 CIDR inside/outside boundaries (compressed & expanded).
        assert_eq!(via(&router, "2001:db8::1"), Some(Via::Proxy(2)));
        assert_eq!(
            via(&router, "2001:0db8:ffff:0000:0000:0000:0000:0001"),
            Some(Via::Proxy(2))
        );
        assert_eq!(via(&router, "2001:db9::1"), Some(Via::Proxy(1)));
        // ULA IPv6 rule beats local bypass.
        assert_eq!(via(&router, "fd12:3456::1"), Some(Via::Proxy(3)));
        assert_eq!(via(&router, "fe80::1"), Some(Via::Direct));

        // IPv4 CIDR boundary & IPv4-mapped IPv6 equivalence.
        assert_eq!(via(&router, "192.168.1.255"), Some(Via::Proxy(2)));
        assert_eq!(via(&router, "::ffff:192.168.1.10"), Some(Via::Proxy(2)));
        assert_eq!(via(&router, "192.168.2.1"), Some(Via::Direct));
        assert_eq!(via(&router, "::ffff:10.0.0.5"), Some(Via::Proxy(3)));

        // Wildcard vs exact precedence.
        assert_eq!(via(&router, "exact.example.com"), Some(Via::Direct));
        assert_eq!(via(&router, "sub.example.com"), Some(Via::Proxy(2)));
        assert_eq!(via(&router, "a.b.example.com"), Some(Via::Proxy(2)));
        assert_eq!(via(&router, "example.com"), Some(Via::Proxy(1)));
        assert_eq!(via(&router, "evil-example.com"), Some(Via::Proxy(1)));
        assert_eq!(via(&router, "static-cdn-1.other.net"), Some(Via::Proxy(3)));
        assert_eq!(via(&router, "intranet"), Some(Via::Direct));
    }
}
