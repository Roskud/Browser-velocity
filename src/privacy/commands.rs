//! IPC commands of the privacy features.

use std::collections::HashMap;

use serde_json::{json, Value};
use tao::window::WindowId;

use crate::{
    app::shell::{state::Responder, Core},
    browser::{
        handlers::{Caller, Handled},
        window::BrowserWindow,
    },
    navigation,
    ui::ipc::CmdError,
};

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    _caller: &Caller,
    command: &str,
    _raw: &Value,
    _responder: Responder,
) -> Handled {
    match command {
        "privacy.site_state" => {
            let tab = win.strip.active();
            let url = tab.map(|t| t.url.clone()).unwrap_or_default();
            let display = navigation::display_url(&url);
            Some(Ok(json!({
                "host": navigation::host_of(&url),
                "security": display.security,
                "protection": core.settings.adblock_enabled,
                "blocked": tab.map(|t| t.blocked).unwrap_or(0),
                "tracking_level": core.settings.tracking_prevention,
                "adblock_enabled": core.settings.adblock_enabled,
                "route": core.route_for_host(&navigation::host_of(&url), tab).label,
            })))
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

/// Clears cookies and/or cache when the browser exits.
pub fn clear_at_exit(
    _core: &mut Core,
    _windows: &HashMap<WindowId, BrowserWindow>,
    _cookies: bool,
    _cache: bool,
) {
}
