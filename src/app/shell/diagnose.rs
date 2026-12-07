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
//! after the WebView exists), `inloop` (WebView created on the first loop
//! iteration instead of before the loop starts), and `second-user` /
//! `second-timer` / `second-cleared`, which create a second WebView once the
//! first page has loaded - from a user event, from a timer wake-up, or from
//! `MainEventsCleared`. The last one is how it was found that WebViews must
//! not be created in `MainEventsCleared` on Windows.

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

    #[cfg(all(windows, not(feature = "cef-engine")))]
    if crate::webview::win::runtime_version().is_none() {
        tracing::error!("the WebView2 Runtime is not installed");
        write_report(
            &root,
            &json!({
                "ok": false,
                "error": "webview2_runtime_missing",
                "detail": "The Microsoft Edge WebView2 Runtime is not installed.",
                "facts": facts,
            }),
        );
        return super::EXIT_NO_RUNTIME;
    }

    let report_dir = root.clone();
    let stuck_facts = facts.clone();
    let timeout = if cfg!(all(windows, feature = "cef-engine")) {
        Duration::from_secs(120)
    } else {
        Duration::from_secs(60)
    };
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
    // The engine probe is specific to WebView2; elsewhere report the facts.
    watchdog::disarm();
    write_report(
        root,
        &json!({ "ok": true, "probe": "skipped (not Windows)", "facts": facts }),
    );
    0
}

#[cfg(all(windows, not(feature = "cef-engine")))]
fn probe(mode: &str, root: &Path, facts: Value) -> i32 {
    use std::time::Instant;
    use tao::{
        dpi::LogicalSize,
        event::{Event, StartCause, WindowEvent},
        event_loop::{ControlFlow, EventLoopBuilder, EventLoopProxy},
        window::{Window, WindowBuilder},
    };
    use wry::{
        PageLoadEvent, WebView, WebViewBuilder, WebViewBuilderExtWindows, WebViewExtWindows,
    };

    enum ProbeEvent {
        /// The page of view `0` (first) or `1` (second) finished loading.
        Loaded(u8),
        CreateSecond,
    }

    /// Where the second WebView is created, once the first page has loaded.
    #[derive(Clone, Copy, PartialEq)]
    enum Second {
        None,
        /// In the handler of a user event.
        User,
        /// On a timer wake-up (`NewEvents`).
        Timer,
        /// In `MainEventsCleared`.
        Cleared,
    }

    struct Probe {
        root: std::path::PathBuf,
        facts: Value,
        child: bool,
        proxy: EventLoopProxy<ProbeEvent>,
        views: Vec<WebView>,
        environment_ms: u64,
        first_ms: u64,
        second_ms: Option<u64>,
        started: Instant,
    }

    impl Probe {
        fn fail(&self, error: String) -> i32 {
            watchdog::disarm();
            write_report(
                &self.root,
                &json!({ "ok": false, "error": error, "stages": stages(), "facts": self.facts }),
            );
            3
        }

        fn page(&self, index: u8) -> WebViewBuilder<'static> {
            let loaded = self.proxy.clone();
            WebViewBuilder::new()
                .with_html("<!doctype html><title>probe</title><h1>Velocity diagnose</h1>")
                .with_on_page_load_handler(move |event, _url| {
                    if matches!(event, PageLoadEvent::Finished) {
                        let _ = loaded.send_event(ProbeEvent::Loaded(index));
                    }
                })
        }

        fn bounds(y: f64) -> wry::Rect {
            wry::Rect {
                position: wry::dpi::LogicalPosition::new(0.0, y).into(),
                size: wry::dpi::LogicalSize::new(800.0, 300.0).into(),
            }
        }

        fn create_first(&mut self, window: &Window) -> Result<(), String> {
            watchdog::stage("probe_environment");
            let started = Instant::now();
            let data_dir = self.root.join("probe-webview");
            let _ = std::fs::create_dir_all(&data_dir);
            let environment = crate::webview::win::create_environment(
                &data_dir,
                "--disable-features=msWebOOUI,msPdfOOUI",
                false,
                Duration::from_secs(40),
            )?;
            self.environment_ms = started.elapsed().as_millis() as u64;
            watchdog::stage("probe_webview");
            let started = Instant::now();
            let builder = self.page(0).with_environment(environment);
            let webview = if self.child {
                builder
                    .with_bounds(Self::bounds(0.0))
                    .build_as_child(window)
            } else {
                builder.build(window)
            }
            .map_err(|err| format!("cannot create a WebView: {err}"))?;
            self.first_ms = started.elapsed().as_millis() as u64;
            self.views.push(webview);
            watchdog::stage("probe_page_load");
            Ok(())
        }

        fn create_second(&mut self, window: &Window, stage: &'static str) -> Result<(), String> {
            watchdog::stage(stage);
            let started = Instant::now();
            let environment = self
                .views
                .first()
                .map(|view| view.environment())
                .ok_or("no first WebView")?;
            let webview = self
                .page(1)
                .with_environment(environment)
                .with_bounds(Self::bounds(300.0))
                .build_as_child(window)
                .map_err(|err| format!("cannot create the second WebView: {err}"))?;
            self.second_ms = Some(started.elapsed().as_millis() as u64);
            self.views.push(webview);
            watchdog::stage("probe_second_page_load");
            Ok(())
        }

        fn finish(&self) -> i32 {
            watchdog::stage("probe_done");
            watchdog::disarm();
            write_report(
                &self.root,
                &json!({
                    "ok": true,
                    "environment_ms": self.environment_ms,
                    "webview_ms": self.first_ms,
                    "second_webview_ms": self.second_ms,
                    "total_ms": self.started.elapsed().as_millis() as u64,
                    "stages": stages(),
                    "facts": self.facts,
                }),
            );
            0
        }
    }

    let hidden = mode.contains("hidden");
    let in_loop = mode.contains("inloop");
    let second = if mode.contains("second-user") {
        Second::User
    } else if mode.contains("second-timer") {
        Second::Timer
    } else if mode.contains("second-cleared") {
        Second::Cleared
    } else {
        Second::None
    };

    watchdog::stage("probe_event_loop");
    let event_loop = EventLoopBuilder::<ProbeEvent>::with_user_event().build();
    let mut probe = Probe {
        root: root.to_path_buf(),
        facts,
        child: mode.contains("child") || second != Second::None,
        proxy: event_loop.create_proxy(),
        views: Vec::new(),
        environment_ms: 0,
        first_ms: 0,
        second_ms: None,
        started: Instant::now(),
    };
    watchdog::stage("probe_window");
    let window = match WindowBuilder::new()
        .with_title("Velocity diagnose")
        .with_inner_size(LogicalSize::new(800.0, 600.0))
        .with_visible(!hidden)
        .build(&event_loop)
    {
        Ok(window) => window,
        Err(err) => return probe.fail(format!("cannot create a window: {err}")),
    };
    if !in_loop {
        if let Err(err) = probe.create_first(&window) {
            return probe.fail(err);
        }
        if hidden {
            window.set_visible(true);
        }
    }

    // Set when the second view should be created in the matching context.
    let mut second_due: Option<Instant> = None;
    let mut second_in_cleared = false;
    event_loop.run(move |event, _target, control_flow| {
        *control_flow = match second_due {
            Some(due) => ControlFlow::WaitUntil(due),
            None => ControlFlow::Wait,
        };
        let outcome: Option<Result<(), String>> = match event {
            Event::NewEvents(StartCause::Init) if probe.views.is_empty() => {
                let created = probe.create_first(&window);
                if hidden {
                    window.set_visible(true);
                }
                Some(created)
            }
            Event::NewEvents(_) if second_due.is_some_and(|due| Instant::now() >= due) => {
                second_due = None;
                *control_flow = ControlFlow::Wait;
                Some(probe.create_second(&window, "probe_second_webview_on_timer"))
            }
            Event::MainEventsCleared if second_in_cleared => {
                second_in_cleared = false;
                Some(probe.create_second(&window, "probe_second_webview_in_main_events_cleared"))
            }
            Event::UserEvent(ProbeEvent::CreateSecond) => {
                Some(probe.create_second(&window, "probe_second_webview_in_user_event"))
            }
            Event::UserEvent(ProbeEvent::Loaded(0)) => {
                match second {
                    Second::None => *control_flow = ControlFlow::ExitWithCode(probe.finish()),
                    Second::User => {
                        let _ = probe.proxy.send_event(ProbeEvent::CreateSecond);
                    }
                    Second::Timer => {
                        let due = Instant::now() + Duration::from_millis(50);
                        second_due = Some(due);
                        *control_flow = ControlFlow::WaitUntil(due);
                    }
                    Second::Cleared => second_in_cleared = true,
                }
                None
            }
            Event::UserEvent(ProbeEvent::Loaded(_)) => {
                *control_flow = ControlFlow::ExitWithCode(probe.finish());
                None
            }
            Event::WindowEvent {
                event: WindowEvent::CloseRequested,
                ..
            } => {
                *control_flow = ControlFlow::ExitWithCode(1);
                None
            }
            _ => None,
        };
        if let Some(Err(err)) = outcome {
            *control_flow = ControlFlow::ExitWithCode(probe.fail(err));
        }
    })
}
