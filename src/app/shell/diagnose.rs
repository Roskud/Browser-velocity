//! `--diagnose`: checks whether the web engine (CEF) can start on this machine.
//!
//! Runs the engine check and reports how far it got and how long each step
//! took. The report goes to `diagnose.json` in the data folder (and to the log).

use std::{path::Path, time::Duration};

use serde_json::{json, Value};

use super::{platform, watchdog};
use crate::app::{args::Args, logging, paths::AppPaths};

fn write_report(dir: &Path, report: &Value) {
    let text = serde_json::to_string_pretty(report).unwrap_or_default();
    tracing::info!(report = %report, "diagnose result");
    let _ = std::fs::create_dir_all(dir);
    if let Err(err) = std::fs::write(dir.join("diagnose.json"), &text) {
        tracing::error!(%err, "cannot write the diagnose report");
    }
    eprintln!("{text}");
}

fn stages() -> Value {
    watchdog::history()
        .into_iter()
        .map(|(name, at_ms)| json!({ "stage": name, "at_ms": at_ms }))
        .collect()
}

pub fn run(args: &Args) -> i32 {
    let root = match &args.user_data_dir {
        Some(dir) => dir.clone(),
        None => std::env::temp_dir().join(format!("velocity-diagnose-{}", std::process::id())),
    };
    let paths = AppPaths::at(root.clone());
    logging::init(Some(&paths.logs_dir()), tracing::Level::DEBUG, true);
    let mode = std::env::var("VELOCITY_DIAGNOSE_MODE").unwrap_or_else(|_| "plain".into());
    let facts = json!({
        "version": crate::VERSION,
        "mode": mode,
        "os": platform::os_description(),
        "session": platform::session_facts(),
        "engine": crate::webview::engine_description(),
        "engine_version": crate::webview::engine_version(),
    });
    tracing::info!(facts = %facts, "diagnose");

    let report_dir = root.clone();
    let stuck_facts = facts.clone();
    let timeout = Duration::from_secs(120);
    watchdog::arm(timeout, move |stage, running| {
        write_report(
            &report_dir,
            &json!({
                "ok": false,
                "stuck_at": stage,
                "stuck_for_ms": running.as_millis() as u64,
                "stages": stages(),
                "facts": stuck_facts,
            }),
        );
        std::process::exit(4);
    });
    probe(&mode, &root, facts)
}

#[cfg(all(windows, feature = "cef-engine"))]
fn probe(_mode: &str, root: &Path, _facts: Value) -> i32 {
    // The outer watchdog remains armed if initialization or the UI loop
    // stalls before the CEF check can enforce its own 90-second deadline.
    watchdog::stage("cef_diagnose");
    crate::webview::cef::check::run(&root.join("diagnose.json"))
}

#[cfg(not(windows))]
fn probe(_mode: &str, root: &Path, facts: Value) -> i32 {
    // The engine probe is specific to Windows CEF; elsewhere report the facts.
    watchdog::disarm();
    write_report(
        root,
        &json!({ "ok": true, "probe": "skipped (not Windows)", "facts": facts }),
    );
    0
}
