//! The proxy service as the rest of the browser sees it.

use std::{sync::Arc, time::Instant};

use serde_json::{json, Value};

use super::config::ProxyMode;
use crate::{
    security::SecretVault, settings::Settings, storage::Db, tabs::Tab, webview::args::NetworkMode,
};

/// Notifications from the proxy machinery to the UI.
#[derive(Debug, Clone, PartialEq)]
pub enum ProxyEvent {
    /// The default route changed (rotation, failover, recovery).
    RouteChanged {
        reason: String,
        from: Option<String>,
        to: Option<String>,
    },
    /// The active proxy is down and nothing could replace it.
    Down { name: String },
    /// A proxy check finished; lists and badges should refresh.
    Checked { proxy_id: i64 },
}

pub type Notifier = Arc<dyn Fn(ProxyEvent) + Send + Sync>;

/// How a host is reached, for display.
pub struct RouteSummary {
    pub label: String,
    pub via_proxy: bool,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub struct ProxyService {}

impl ProxyService {
    pub fn new() -> ProxyService {
        ProxyService::default()
    }

    pub fn start(
        &mut self,
        _db: &Db,
        _settings: &Settings,
        _vault: Arc<dyn SecretVault>,
        _notifier: Notifier,
    ) {
    }

    /// Network mode of the profile's default context.
    pub fn default_network(&self, settings: &Settings) -> NetworkMode {
        match settings.proxy_mode {
            ProxyMode::System => NetworkMode::System,
            ProxyMode::Pac if !settings.proxy_pac_url.is_empty() => {
                NetworkMode::PacUrl(settings.proxy_pac_url.clone())
            }
            _ => NetworkMode::Direct,
        }
    }

    /// Network mode of a named (per-tab proxy) context.
    pub fn context_network(&self, _context: &str) -> NetworkMode {
        NetworkMode::Direct
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        None
    }

    pub fn shutdown(&mut self) {}

    pub fn apply_settings(&mut self, _settings: &Settings) {}

    pub fn exists(&self, _id: i64) -> bool {
        false
    }

    pub fn rotate_now(&mut self) -> Option<String> {
        None
    }

    /// The route chip of the toolbar.
    pub fn chip(&self, settings: &Settings, _active: Option<&Tab>) -> Value {
        let (label, proxied) = match settings.proxy_mode {
            ProxyMode::Direct => ("", false),
            ProxyMode::System => ("System", false),
            ProxyMode::Pac => ("PAC", true),
            _ => ("", false),
        };
        json!({
            "label": label,
            "mode": settings.proxy_mode,
            "proxied": proxied,
            "status": "ok",
            "kill_switch": settings.proxy_is_mandatory(),
            "country": null,
            "tooltip": null,
        })
    }

    pub fn route_summary(
        &self,
        settings: &Settings,
        _host: &str,
        _tab: Option<&Tab>,
    ) -> RouteSummary {
        RouteSummary {
            label: format!("{:?}", settings.proxy_mode),
            via_proxy: false,
            last_error: None,
        }
    }

    /// State for the proxy popup and the Proxy Manager page.
    pub fn state(&self, settings: &Settings) -> Value {
        json!({
            "mode": settings.proxy_mode,
            "active_id": settings.proxy_active_id,
            "kill_switch": settings.proxy_kill_switch,
            "label": "",
            "detail": "",
            "status": "ok",
            "proxies": [],
        })
    }
}
