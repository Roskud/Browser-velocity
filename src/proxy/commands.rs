//! IPC commands of the Proxy Manager.

use serde_json::Value;

use crate::{
    app::shell::{state::Responder, Core},
    browser::{
        handlers::{Caller, Handled},
        window::BrowserWindow,
    },
    ui::ipc::CmdError,
};

pub fn handle(
    _win: &mut BrowserWindow,
    core: &mut Core,
    _caller: &Caller,
    command: &str,
    _raw: &Value,
    _responder: Responder,
) -> Handled {
    match command {
        "proxy.state" => Some(Ok(core.proxy.state(&core.settings))),
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}
