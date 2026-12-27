//! Persisted proxy configuration (part of the profile settings).

use serde::{Deserialize, Serialize};

/// How the profile's default network context reaches the internet.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyMode {
    /// No proxy at all.
    #[default]
    Direct,
    /// Whatever Windows is configured to use (WinINET settings, including
    /// auto-detect and system PAC). Handled natively by WebView2.
    System,
    /// One selected proxy profile.
    Fixed,
    /// A pool of proxy profiles, rotated according to [`RotationSettings`].
    Rotation,
    /// A PAC script fetched from a URL and evaluated by WebView2 itself.
    Pac,
}

impl ProxyMode {
    /// Modes that route through the local Velocity gateway.
    pub fn uses_gateway(self) -> bool {
        matches!(self, ProxyMode::Fixed | ProxyMode::Rotation)
    }

    /// Modes in which traffic is expected to leave through a proxy.
    pub fn is_proxied(self) -> bool {
        matches!(
            self,
            ProxyMode::Fixed | ProxyMode::Rotation | ProxyMode::Pac
        )
    }
}

/// When the local gateway is placed between WebView2 and the network.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum ProxyEngine {
    /// Use the gateway as soon as the profile has proxy profiles or routing
    /// rules; otherwise let WebView2 connect natively (zero overhead).
    #[default]
    Auto,
    /// Always route through the gateway so proxies can be switched instantly.
    Always,
}

/// Which proxies take part in rotation.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RotationPool {
    /// Every proxy profile.
    #[default]
    All,
    /// Proxies marked as favorite.
    Favorites,
    /// Proxies in one group.
    Group { group: String },
    /// An explicit ordered list of proxy ids.
    List { ids: Vec<i64> },
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum RotationStrategy {
    #[default]
    RoundRobin,
    Random,
    /// Prefer the proxy with the lowest measured latency (from the last test).
    LowestLatency,
}

/// Automatic proxy rotation. Rotation only ever affects *new* connections;
/// established tunnels keep the proxy they were opened through.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct RotationSettings {
    pub pool: RotationPool,
    pub strategy: RotationStrategy,
    /// Rotate every N seconds (0 = off). Minimum effective value is 10.
    pub interval_secs: u32,
    /// Daily local times ("HH:MM") at which to rotate.
    pub schedule: Vec<String>,
    /// Rotate when the current proxy stops working.
    pub on_failure: bool,
    /// Custom rule: rotate after this many new connections (0 = off).
    pub every_connections: u32,
    /// Custom rule: pin one proxy from the pool to each site for the session,
    /// so a site keeps seeing the same exit address.
    pub sticky_per_site: bool,
    /// Skip proxies whose last test failed.
    pub skip_unhealthy: bool,
}

impl Default for RotationSettings {
    fn default() -> Self {
        Self {
            pool: RotationPool::All,
            strategy: RotationStrategy::RoundRobin,
            interval_secs: 0,
            schedule: Vec::new(),
            on_failure: true,
            every_connections: 0,
            sticky_per_site: false,
            skip_unhealthy: true,
        }
    }
}

/// Automatic failover to backup proxies.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(default)]
pub struct FailoverSettings {
    pub enabled: bool,
    /// Ordered backup proxy ids, tried first.
    pub backups: Vec<i64>,
    /// After the explicit backups, also try proxies from the primary's group.
    pub use_group: bool,
    /// Consecutive proxy-level failures before the proxy is declared down.
    pub failure_threshold: u32,
    /// How often (seconds) a failed primary is re-tested.
    pub retest_secs: u32,
    /// Switch back to the primary once it works again.
    pub return_to_primary: bool,
}

impl Default for FailoverSettings {
    fn default() -> Self {
        Self {
            enabled: true,
            backups: Vec::new(),
            use_group: true,
            failure_threshold: 2,
            retest_secs: 60,
            return_to_primary: true,
        }
    }
}

/// Subscription row id, ISO region, creation time. SQLite may reuse a
/// deleted subscription id, so never identify a subscription by id alone.
pub type CountryKey = (i64, String, i64);

/// Parses a "HH:MM" schedule entry into minutes after local midnight.
pub fn parse_schedule_time(value: &str) -> Option<u32> {
    let (h, m) = value.trim().split_once(':')?;
    if h.is_empty()
        || m.len() != 2
        || h.len() > 2
        || !h.bytes().all(|b| b.is_ascii_digit())
        || !m.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let h: u32 = h.parse().ok()?;
    let m: u32 = m.parse().ok()?;
    (h < 24 && m < 60).then_some(h * 60 + m)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn schedule_time_parsing() {
        assert_eq!(parse_schedule_time("00:00"), Some(0));
        assert_eq!(parse_schedule_time("9:05"), Some(545));
        assert_eq!(parse_schedule_time(" 23:59 "), Some(1439));
        assert_eq!(parse_schedule_time("24:00"), None);
        assert_eq!(parse_schedule_time("12:60"), None);
        assert_eq!(parse_schedule_time("12"), None);
        assert_eq!(parse_schedule_time("ab:cd"), None);
        assert_eq!(parse_schedule_time("12:5"), None);
        assert_eq!(parse_schedule_time("+9:05"), None);
        assert_eq!(parse_schedule_time("9:+5"), None);
        assert_eq!(parse_schedule_time("-1:00"), None);
        assert_eq!(parse_schedule_time("12:00:00"), None);
        assert_eq!(parse_schedule_time("١٢:٣٠"), None);
    }

    #[test]
    fn mode_classification() {
        assert!(!ProxyMode::Direct.uses_gateway());
        assert!(!ProxyMode::System.uses_gateway());
        assert!(ProxyMode::Fixed.uses_gateway());
        assert!(ProxyMode::Rotation.uses_gateway());
        assert!(!ProxyMode::Pac.uses_gateway());
        assert!(ProxyMode::Pac.is_proxied());
        assert!(!ProxyMode::System.is_proxied());
    }

    #[test]
    fn settings_roundtrip_with_defaults() {
        let parsed: RotationSettings = serde_json::from_str(r#"{"interval_secs": 300}"#).unwrap();
        assert_eq!(parsed.interval_secs, 300);
        assert!(parsed.on_failure);
        let pool: RotationPool = serde_json::from_str(r#"{"kind":"group","group":"EU"}"#).unwrap();
        assert_eq!(pool, RotationPool::Group { group: "EU".into() });
    }
}
