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
            "gpu": gpu_state(core),
        }))),
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

/// What the page says about the graphics: the adapters Windows lists, the
/// acceleration setting and whether the engine of the default context runs
/// with it (it is a start argument of the engine: a change of the setting
/// holds from the next start), and how often the engine's GPU process
/// failed in this run. The self-test reads it too.
pub fn gpu_state(core: &Core) -> Value {
    let engine_accelerated = core
        .contexts
        .get(crate::tabs::DEFAULT_CONTEXT)
        .map(|context| {
            !context
                .browser_args
                .split_whitespace()
                .any(|arg| arg == "--disable-gpu")
        });
    json!({
        "acceleration": core.settings.hardware_acceleration,
        "engine_accelerated": engine_accelerated,
        "failures": core.gpu_failures,
        "adapters": super::gpu::adapters(),
    })
}
