//! `--diagnose`: checks whether the web engine can start on this machine.
//!
//! Opens a plain window with a plain WebView - nothing of the browser's own
//! configuration - and reports how far it got and how long each step took.
//! When Velocity does not start, this separates "the WebView2 Runtime does
//! not work in this session" from "Velocity's configuration breaks it".
//!
//! The report goes to `diagnose.json` in the data folder (and to the log).
//! `VELOCITY_DIAGNOSE_MODE` selects variants, combined with dashes:
//! `child` (child WebView as the browser uses), `hidden` (window shown only
//! after the WebView exists), `inloop` (WebView created from inside the event
//! loop instead of before it starts).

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
    watchdog::arm(Duration::from_secs(60), move |stage, running| {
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

#[cfg(not(windows))]
fn probe(_mode: &str, root: &Path, facts: Value) -> i32 {
    // The engine probe is specific to WebView2; elsewhere report the facts.
    watchdog::disarm();
    write_report(
        root,
        &json!({ "ok": true, "probe": "skipped (not Windows)", "facts": facts }),
    );
    0
}

#[cfg(windows)]
fn probe(mode: &str, root: &Path, facts: Value) -> i32 {
    use std::time::Instant;
    use tao::{
        dpi::LogicalSize,
        event::{Event, StartCause, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder},
        window::WindowBuilder,
    };
    use wry::{PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtWindows};

    enum ProbeEvent {
        Loaded,
    }

    let child = mode.contains("child");
    let hidden = mode.contains("hidden");
    let in_loop = mode.contains("inloop");
    let fail = |root: &Path, facts: &Value, error: String| {
        watchdog::disarm();
        write_report(
            root,
            &json!({ "ok": false, "error": error, "stages": stages(), "facts": facts }),
        );
        3
    };

    watchdog::stage("probe_event_loop");
    let event_loop = EventLoopBuilder::<ProbeEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    watchdog::stage("probe_window");
    let window = match WindowBuilder::new()
        .with_title("Velocity diagnose")
        .with_inner_size(LogicalSize::new(800.0, 600.0))
        .with_visible(!hidden)
        .build(&event_loop)
    {
        Ok(window) => window,
        Err(err) => return fail(root, &facts, format!("cannot create a window: {err}")),
    };

    let data_dir = root.join("probe-webview");
    let _ = std::fs::create_dir_all(&data_dir);
    // Built on first use: before the loop, or on its first iteration.
    let create = move |window: &tao::window::Window| -> Result<(WebView, u64, u64), String> {
        watchdog::stage("probe_environment");
        let started = Instant::now();
        let environment = crate::webview::win::create_environment(
            &data_dir,
            "--disable-features=msWebOOUI,msPdfOOUI",
            Duration::from_secs(40),
        )?;
        let environment_ms = started.elapsed().as_millis() as u64;
        watchdog::stage("probe_webview");
        let started = Instant::now();
        let loaded = proxy.clone();
        let builder = WebViewBuilder::new()
            .with_environment(environment)
            .with_html("<!doctype html><title>probe</title><h1>Velocity diagnose</h1>")
            .with_on_page_load_handler(move |event, _url| {
                if matches!(event, PageLoadEvent::Finished) {
                    let _ = loaded.send_event(ProbeEvent::Loaded);
                }
            });
        let webview = if child {
            builder
                .with_bounds(wry::Rect {
                    position: wry::dpi::LogicalPosition::new(0.0, 0.0).into(),
                    size: wry::dpi::LogicalSize::new(800.0, 600.0).into(),
                })
                .build_as_child(window)
        } else {
            builder.build(window)
        }
        .map_err(|err| format!("cannot create a WebView: {err}"))?;
        let webview_ms = started.elapsed().as_millis() as u64;
        watchdog::stage("probe_page_load");
        Ok((webview, environment_ms, webview_ms))
    };

    let mut created: Option<(WebView, u64, u64)> = None;
    if !in_loop {
        match create(&window) {
            Ok(result) => created = Some(result),
            Err(err) => return fail(root, &facts, err),
        }
        if hidden {
            window.set_visible(true);
        }
    }
    let mut create = Some(create);
    let root = root.to_path_buf();
    let started = Instant::now();
    event_loop.run(move |event, _target, control_flow| {
        *control_flow = ControlFlow::Wait;
        match event {
            Event::NewEvents(StartCause::Init) if created.is_none() => {
                if let Some(create) = create.take() {
                    match create(&window) {
                        Ok(result) => {
                            created = Some(result);
                            if hidden {
                                window.set_visible(true);
                            }
                        }
                        Err(err) => {
                            *control_flow = ControlFlow::ExitWithCode(fail(&root, &facts, err));
                        }
                    }
                }
            }
            Event::UserEvent(ProbeEvent::Loaded) => {
                watchdog::stage("probe_done");
                watchdog::disarm();
                let (_, environment_ms, webview_ms) = created
                    .as_ref()
                    .map_or((None, 0, 0), |c| (Some(()), c.1, c.2));
                write_report(
                    &root,
                    &json!({
                        "ok": true,
                        "environment_ms": environment_ms,
                        "webview_ms": webview_ms,
                        "page_loaded_after_ms": started.elapsed().as_millis() as u64,
                        "stages": stages(),
                        "facts": facts,
                    }),
                );
                *control_flow = ControlFlow::ExitWithCode(0);
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::ExitWithCode(1);
            }
            _ => {}
        }
    })
}
