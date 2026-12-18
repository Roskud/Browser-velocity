//! IPC commands of the Performance page.

use serde_json::{json, Value};

use crate::{
    app::shell::{state::Responder, Core},
    browser::{handlers::Handled, window::BrowserWindow},
    tabs::lifecycle::LifecycleAction,
    ui::ipc::CmdError,
};

// Match the number of rows rendered on the Performance page.
const NAVIGATION_ROWS: usize = 15;

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    command: &str,
    _raw: &Value,
    _responder: Responder,
) -> Handled {
    match command {
        "perf.snapshot" => {
            let engine = core.engine_processes();
            let summary = super::engine::EngineSummary::of(&engine);
            Some(Ok(json!({
                "uptime_ms": core.metrics.uptime_ms(),
                "startup": core.metrics.marks(),
                "navigations": core.metrics.recent_navigations(NAVIGATION_ROWS),
                "counters": core.metrics.counters(),
                "process": super::current_process_usage(),
                "engine_processes": engine,
                "engine_summary": summary,
                "database": core.db.stats(),
                "tabs": win.strip.len(),
                "tab_report": super::tabs::TabReport::collect(win.strip.tabs(), |tab| {
                    win.manual_discard_action(tab) != LifecycleAction::Keep
                }),
                "views": win.views().count(),
                "gpu": gpu_state(core),
                "system_memory": system_memory(core),
            })))
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

/// The memory of the system, and whether the browser takes it for short:
/// then background tabs are put to sleep and unloaded (`App::relieve_memory`).
fn system_memory(core: &Core) -> Value {
    match core.system_memory() {
        Some(memory) => json!({
            "total_mb": memory.total_mb,
            "available_mb": memory.available_mb,
            // As the browser acts on it, or as the reading is now.
            "short": core.memory_short || super::memory::is_short(memory),
        }),
        None => Value::Null,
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
