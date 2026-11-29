//! IPC commands of the Performance page.

use serde_json::{json, Value};

use crate::{
    app::shell::{state::Responder, Core},
    browser::{handlers::Handled, window::BrowserWindow},
    ui::ipc::CmdError,
};

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    command: &str,
    _raw: &Value,
    _responder: Responder,
) -> Handled {
    match command {
        "perf.snapshot" => Some(Ok(json!({
            "uptime_ms": core.metrics.uptime_ms(),
            "startup": core.metrics.marks(),
            "navigations": core.metrics.navigations(),
            "counters": core.metrics.counters(),
            "process": super::current_process_usage(),
            "engine_processes": core.engine_processes(),
            "database": core.db.stats(),
            "tabs": win.strip.len(),
            "views": win.views().count(),
        }))),
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}
