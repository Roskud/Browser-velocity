//! IPC commands of the Performance page.

use serde_json::{json, Value};

use crate::{
    app::shell::{state::Responder, Core},
    browser::{handlers::Handled, window::BrowserWindow},
    tabs::lifecycle::LifecycleAction,
    ui::ipc::CmdError,
};

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    command: &str,
    raw: &Value,
    _responder: Responder,
) -> Handled {
    match command {
        "perf.snapshot" => {
            let engine = core.engine_processes();
            let summary = super::engine::EngineSummary::of(&engine);
            let mut process = json!(super::current_process_usage());
            if let Some(obj) = process.as_object_mut() {
                obj.insert("kind".into(), json!("host"));
            }
            let mut snapshot = json!({
                "uptime_ms": core.metrics.uptime_ms(),
                "counters": core.metrics.counters(),
                "process": process,
                "engine_processes": engine,
                "engine_summary": summary,
                "database": core.db.stats(),
                "tabs": win.strip.len(),
                "tab_report": super::tabs::TabReport::collect(win.strip.tabs(), |tab| {
                    win.manual_discard_action(tab) != LifecycleAction::Keep
                }),
                "gpu": gpu_state(core),
                "system_memory": system_memory(core),
            });
            if let Some(cursor) = raw.get("timeline") {
                let since = <[u64; 2] as serde::Deserialize>::deserialize(cursor).ok();
                snapshot["timeline"] = json!(core.metrics.timeline(since));
            } else {
                // Older clients expect complete lists in chronological order.
                snapshot["startup"] = json!(core.metrics.marks());
                snapshot["navigations"] =
                    json!(core.metrics.recent_navigations(super::PAGE_NAVIGATIONS));
            }
            Some(Ok(snapshot))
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
