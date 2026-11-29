//! Built-in end-to-end self-test (`--self-test <report.json>`).
//!
//! Drives the real browser - real windows, real WebViews, the real database -
//! through a fixed scenario against a local test web server and writes a JSON
//! report. It exists so the Windows build can be verified on a machine with
//! the actual WebView2 Runtime (in CI), not only cross-compiled.
//!
//! The scenario is compiled in; nothing is read from outside. It must be run
//! with an explicit `--user-data-dir` so it can never touch a real profile.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use super::App;
use crate::{
    browser::{window::BrowserWindow, Command},
    tabs::{TabId, TabState},
};

/// Outcome of polling a step.
enum Poll {
    Pending,
    Pass(String),
    Fail(String),
    /// The step does not apply on this platform.
    Skip(String),
}

type StepFn = fn(&mut SelfTest, &mut App, bool) -> Poll;

struct Step {
    name: &'static str,
    timeout: Duration,
    run: StepFn,
}

/// A minimal HTTP server for the test pages.
struct TestServer {
    port: u16,
    hits: Arc<AtomicU64>,
}

const PAGE1: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Test Page 1</title></head>
<body><h1 id="h">page one</h1><a id="next" href="/page2">next</a>
<script>
// A web page must not be able to drive the browser.
for (let i = 0; i < 3; i++) {
  try {
    window.ipc.postMessage(JSON.stringify({ id: i + 1, cmd: "tabs.new", args: {}, t: "0123456789abcdef0123456789abcdef" }));
    window.ipc.postMessage(JSON.stringify({ id: i + 9, cmd: "settings.set", args: { key: "homepage", value: "https://evil.example/" }, t: "0123456789abcdef0123456789abcdef" }));
  } catch (e) {}
}
</script></body></html>"#;

const PAGE2: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Test Page 2</title></head>
<body><p>page two</p></body></html>"#;

fn hostile_page(internal_url: &str) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Hostile Page</title></head>
<body><p>hostile</p><script>
// A web page must not be able to open the browser's own pages.
setTimeout(function () {{ location.href = {}; }}, 150);
</script></body></html>"#,
        serde_json::to_string(internal_url).unwrap_or_else(|_| "\"\"".into())
    )
}

const DOWNLOAD_BODY: &[u8] = b"velocity download test payload\n";

impl TestServer {
    fn start(internal_settings_url: String) -> std::io::Result<TestServer> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let port = listener.local_addr()?.port();
        let hits = Arc::new(AtomicU64::new(0));
        let thread_hits = hits.clone();
        thread::Builder::new()
            .name("selftest-http".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    thread_hits.fetch_add(1, Ordering::Relaxed);
                    let internal = internal_settings_url.clone();
                    thread::spawn(move || serve(stream, &internal));
                }
            })?;
        Ok(TestServer { port, hits })
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }
}

fn serve(stream: TcpStream, internal_url: &str) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(clone) => clone,
        Err(_) => return,
    });
    let mut request_line = String::new();
    if reader
        .by_ref()
        .take(8192)
        .read_line(&mut request_line)
        .is_err()
    {
        return;
    }
    // Drain headers.
    loop {
        let mut line = String::new();
        match reader.by_ref().take(8192).read_line(&mut line) {
            Ok(n) if n > 2 => continue,
            _ => break,
        }
    }
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");
    let path = path.split('?').next().unwrap_or("/");
    let (status, content_type, extra, body): (&str, &str, &str, Vec<u8>) = match path {
        "/page1" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PAGE1.as_bytes().to_vec(),
        ),
        "/page2" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PAGE2.as_bytes().to_vec(),
        ),
        "/hostile" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            hostile_page(internal_url).into_bytes(),
        ),
        "/download" => (
            "200 OK",
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"velocity-selftest.bin\"\r\n",
            DOWNLOAD_BODY.to_vec(),
        ),
        _ => ("404 Not Found", "text/plain", "", b"not found".to_vec()),
    };
    let mut stream = stream;
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

pub struct SelfTest {
    report_path: PathBuf,
    server: TestServer,
    steps: Vec<Step>,
    index: usize,
    step_started: Instant,
    entered: bool,
    results: Vec<Value>,
    /// Scratch values carried between steps.
    tab_count: usize,
    first_tab: Option<TabId>,
    download_dir: PathBuf,
    chrome_height_before: f64,
    finished: bool,
    /// The stand-in upstream proxy of the proxy steps.
    proxy: Option<ProxyFixture>,
}

struct ProxyFixture {
    mock: crate::proxy::testkit::MockProxy,
    /// Id of the proxy profile pointing at `mock`.
    id: i64,
    tab: TabId,
    /// Requests the test web server had seen before the failure scenario.
    hits_before_failure: u64,
}

/// A host name that exists nowhere: the page can only load if the request
/// really travels gateway -> proxy, because only the stand-in proxy maps it
/// to the test server.
const PROXY_ONLY_HOST: &str = "velocity-selftest.invalid";
const PROXY_USER: &str = "selftest";
const PROXY_PASSWORD: &str = "selftest-credential-7c1f";

/// How often the scenario is polled.
pub const POLL_INTERVAL: Duration = Duration::from_millis(40);

/// Upper bound for the whole run, enforced by the watchdog thread. The
/// scenario's own step timeouts add up to less.
pub const WATCHDOG_LIMIT: Duration = Duration::from_secs(150);

/// Written by the watchdog when the run did not finish: the scenario could
/// not report for itself because the UI thread is stuck.
pub fn write_stuck_report(
    report_path: &std::path::Path,
    stage: &str,
    running: Duration,
    metrics: &crate::performance::Metrics,
) {
    let report = json!({
        "ok": false,
        "stuck_at": stage,
        "stuck_for_ms": running.as_millis() as u64,
        "stages": super::watchdog::history()
            .into_iter()
            .map(|(name, at_ms)| json!({ "stage": name, "at_ms": at_ms }))
            .collect::<Vec<_>>(),
        "startup": metrics.marks(),
        "environment": {
            "version": crate::VERSION,
            "os": super::platform::os_description(),
            "session": super::platform::session_facts(),
            "engine": crate::webview::engine_description(),
            "engine_version": crate::webview::engine_version(),
        },
    });
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    eprintln!("{text}");
    if let Err(err) = std::fs::write(report_path, text) {
        tracing::error!(%err, "cannot write the self-test report");
    }
}

fn window(app: &mut App) -> Option<&mut BrowserWindow> {
    let id = app.current_window_id()?;
    app.windows.get_mut(&id)
}

fn active_tab(win: &BrowserWindow) -> Option<(TabId, String, String, bool)> {
    win.strip
        .active()
        .map(|tab| (tab.id, tab.url.clone(), tab.title.clone(), tab.loading))
}

impl SelfTest {
    pub fn new(app: &App, report_path: PathBuf) -> std::io::Result<SelfTest> {
        let internal = app
            .core
            .internal_page_url(crate::navigation::InternalPage::Settings, false);
        let download_dir = app.core.paths.root().join("selftest-downloads");
        std::fs::create_dir_all(&download_dir)?;
        let second = |n: u64| Duration::from_secs(n);
        Ok(SelfTest {
            report_path,
            server: TestServer::start(internal)?,
            steps: vec![
                Step {
                    name: "toolbar_document_ready",
                    timeout: second(30),
                    run: step_chrome_ready,
                },
                Step {
                    name: "window_geometry",
                    timeout: second(10),
                    run: step_geometry,
                },
                Step {
                    name: "new_tab_page_ready",
                    timeout: second(30),
                    run: step_newtab_ready,
                },
                Step {
                    name: "navigate_to_web_page",
                    timeout: second(30),
                    run: step_navigate,
                },
                Step {
                    name: "history_recorded",
                    timeout: second(10),
                    run: step_history,
                },
                Step {
                    name: "web_page_cannot_call_browser_commands",
                    timeout: second(10),
                    run: step_ipc_rejected,
                },
                Step {
                    name: "web_page_cannot_open_internal_pages",
                    timeout: second(20),
                    run: step_internal_denied,
                },
                Step {
                    name: "back_navigation",
                    timeout: second(20),
                    run: step_back,
                },
                Step {
                    name: "tabs_open_switch_close",
                    timeout: second(30),
                    run: step_tabs,
                },
                Step {
                    name: "popup_document",
                    timeout: second(20),
                    run: step_overlay,
                },
                Step {
                    name: "toolbar_layout_feedback",
                    timeout: second(15),
                    run: step_layout_feedback,
                },
                Step {
                    name: "zoom",
                    timeout: second(10),
                    run: step_zoom,
                },
                Step {
                    name: "download",
                    timeout: second(30),
                    run: step_download,
                },
                Step {
                    name: "tab_proxy_routes_through_the_gateway",
                    timeout: second(40),
                    run: step_tab_proxy,
                },
                Step {
                    name: "tab_proxy_failure_is_not_a_direct_connection",
                    timeout: second(40),
                    run: step_tab_proxy_down,
                },
                Step {
                    name: "private_window_leaves_no_history",
                    timeout: second(40),
                    run: step_private,
                },
                Step {
                    name: "session_saved",
                    timeout: second(10),
                    run: step_session,
                },
            ],
            index: 0,
            step_started: Instant::now(),
            entered: false,
            results: Vec::new(),
            tab_count: 0,
            first_tab: None,
            download_dir,
            chrome_height_before: 0.0,
            finished: false,
            proxy: None,
        })
    }

    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Advances the scenario. Returns the exit code once it is over.
    pub fn poll(&mut self, app: &mut App) -> Option<i32> {
        if self.finished {
            return None;
        }
        if self.index >= self.steps.len() {
            return Some(self.finish(app));
        }
        let first = !self.entered;
        if first {
            self.entered = true;
            self.step_started = Instant::now();
        }
        let (name, timeout, run) = {
            let step = &self.steps[self.index];
            (step.name, step.timeout, step.run)
        };
        if first {
            super::watchdog::stage(name);
        }
        let outcome = run(self, app, first);
        let elapsed = self.step_started.elapsed();
        let (status, detail) = match outcome {
            Poll::Pending if elapsed < timeout => return None,
            Poll::Pending => (
                "fail",
                format!("timed out after {} ms", elapsed.as_millis()),
            ),
            Poll::Pass(detail) => ("pass", detail),
            Poll::Fail(detail) => ("fail", detail),
            Poll::Skip(detail) => ("skip", detail),
        };
        tracing::info!(step = name, status, detail = %detail, "self-test step");
        self.results.push(json!({
            "name": name,
            "status": status,
            "detail": detail,
            "elapsed_ms": elapsed.as_millis() as u64,
        }));
        self.index += 1;
        self.entered = false;
        None
    }

    fn finish(&mut self, app: &mut App) -> i32 {
        self.finished = true;
        super::watchdog::disarm();
        let failed = self
            .results
            .iter()
            .filter(|r| r["status"] == "fail")
            .count();
        let passed = self
            .results
            .iter()
            .filter(|r| r["status"] == "pass")
            .count();
        let skipped = self
            .results
            .iter()
            .filter(|r| r["status"] == "skip")
            .count();
        let report = json!({
            "product": crate::PRODUCT_NAME,
            "version": crate::VERSION,
            "ok": failed == 0,
            "passed": passed,
            "failed": failed,
            "skipped": skipped,
            "steps": self.results,
            "environment": app.core.app_info(),
            "startup": app.core.metrics.marks(),
            "counters": app.core.metrics.counters(),
            "process": crate::performance::current_process_usage(),
            "engine_processes": app.core.engine_processes(),
            "database": app.core.db.stats(),
            "test_server_requests": self.server.hits.load(Ordering::Relaxed),
            "uptime_ms": app.core.metrics.uptime_ms(),
        });
        let text = serde_json::to_string_pretty(&report).unwrap_or_else(|_| "{}".into());
        if let Err(err) = std::fs::write(&self.report_path, &text) {
            tracing::error!(%err, "cannot write the self-test report");
        }
        tracing::info!(passed, failed, skipped, "self-test finished");
        if failed == 0 {
            0
        } else {
            1
        }
    }
}

// ---------------------------------------------------------------- steps --

fn step_chrome_ready(_test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    match window(app) {
        Some(win) if win.chrome_ready() => {
            Poll::Pass("toolbar document loaded and connected".into())
        }
        Some(_) => Poll::Pending,
        None => Poll::Fail("no window".into()),
    }
}

fn step_geometry(_test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let Some(win) = window(app) else {
        return Poll::Fail("no window".into());
    };
    let (width, height) = win.logical_size();
    let chrome = win.chrome_height();
    if width < 200.0 || height < 200.0 || chrome < 40.0 || chrome > height {
        return Poll::Fail(format!("window {width}x{height}, toolbar {chrome}"));
    }
    #[cfg(windows)]
    {
        use tao::platform::windows::WindowExtWindows;
        let parent = windows::Win32::Foundation::HWND(win.window.hwnd() as _);
        let scale = win.window.scale_factor();
        let Some((rect, client)) = win.chrome_view().geometry(parent) else {
            return Poll::Fail("cannot read toolbar geometry".into());
        };
        let expected = (chrome * scale).round() as i32;
        if (rect.3 - expected).abs() > 2 || (rect.2 - client.0).abs() > 2 {
            return Poll::Fail(format!(
                "toolbar is {}x{} px, expected {}x{} px",
                rect.2, rect.3, client.0, expected
            ));
        }
        let content = win.active_view().and_then(|view| view.geometry(parent));
        let Some((content_rect, _)) = content else {
            return Poll::Fail("cannot read tab geometry".into());
        };
        if (content_rect.3 - (client.1 - expected)).abs() > 2
            || (content_rect.2 - client.0).abs() > 2
        {
            return Poll::Fail(format!(
                "tab view is {}x{} px, expected {}x{} px",
                content_rect.2,
                content_rect.3,
                client.0,
                client.1 - expected
            ));
        }
        Poll::Pass(format!(
            "client {}x{} px, toolbar {} px, tab view {}x{} px, scale {scale}",
            client.0, client.1, rect.3, content_rect.2, content_rect.3
        ))
    }
    #[cfg(not(windows))]
    {
        Poll::Pass(format!(
            "window {width}x{height}, toolbar {chrome} (logical px)"
        ))
    }
}

fn step_newtab_ready(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let Some(win) = window(app) else {
        return Poll::Fail("no window".into());
    };
    let Some((id, url, _, loading)) = active_tab(win) else {
        return Poll::Fail("no active tab".into());
    };
    test.first_tab = Some(id);
    // The page announces itself with `page.init`, which registers its token.
    if url == "velocity://newtab"
        && !loading
        && win
            .token_of(crate::browser::window::ViewRole::Tab(id))
            .is_some()
    {
        Poll::Pass("internal page loaded and connected over the bridge".into())
    } else {
        Poll::Pending
    }
}

fn step_navigate(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let url = test.server.url("/page1");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        win.navigate_input(core, id, &url, true);
        return Poll::Pending;
    }
    match win.strip.get(id) {
        Some(tab) if tab.url == url && tab.title == "Velocity Test Page 1" && !tab.loading => {
            Poll::Pass(format!("loaded {url} with its title"))
        }
        Some(_) => Poll::Pending,
        None => Poll::Fail("tab disappeared".into()),
    }
}

fn step_history(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let url = test.server.url("/page1");
    let found = app
        .core
        .db
        .call(move |conn| crate::history::find_url(conn, &url))
        .ok()
        .flatten();
    match found {
        Some(row) if row.visit_count >= 1 && row.title == "Velocity Test Page 1" => {
            Poll::Pass(format!(
                "visit_count={} typed_count={}",
                row.visit_count, row.typed_count
            ))
        }
        _ => Poll::Pending,
    }
}

fn step_ipc_rejected(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let homepage = app.core.settings.homepage.clone();
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let Some(win) = window(app) else {
        return Poll::Fail("no window".into());
    };
    let rejected = win
        .view(id)
        .map(|view| view.rejected_messages())
        .unwrap_or(0);
    if win.strip.len() != 1 {
        return Poll::Fail(format!("a web page opened tabs: {} tabs", win.strip.len()));
    }
    if homepage != crate::settings::DEFAULT_HOMEPAGE {
        return Poll::Fail("a web page changed a setting".into());
    }
    if rejected >= 6 {
        Poll::Pass(format!(
            "{rejected} messages from the web page were dropped"
        ))
    } else {
        Poll::Pending
    }
}

fn step_internal_denied(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let url = test.server.url("/hostile");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        win.navigate_input(core, id, &url, true);
        return Poll::Pending;
    }
    let Some(tab) = win.strip.get(id) else {
        return Poll::Fail("tab disappeared".into());
    };
    if tab.url.starts_with("velocity://") {
        return Poll::Fail(format!("the web page reached {}", tab.url));
    }
    let denied = win
        .view(id)
        .map(|view| view.denied_navigations())
        .unwrap_or(0);
    if tab.url == url && tab.title == "Velocity Hostile Page" && denied >= 1 {
        Poll::Pass(format!(
            "{denied} navigation(s) to an internal page were refused"
        ))
    } else {
        Poll::Pending
    }
}

fn step_back(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let expected = test.server.url("/page1");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        win.run_command(core, Command::Back);
        return Poll::Pending;
    }
    match win.strip.get(id) {
        Some(tab) if tab.url == expected && !tab.loading => {
            Poll::Pass("history navigation works".into())
        }
        Some(_) => Poll::Pending,
        None => Poll::Fail("tab disappeared".into()),
    }
}

fn step_tabs(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.tab_count = win.strip.len();
        win.run_command(core, Command::NewTab);
        return Poll::Pending;
    }
    let Some((active, url, _, loading)) = active_tab(win) else {
        return Poll::Fail("no active tab".into());
    };
    if win.strip.len() == test.tab_count + 1 {
        if Some(active) == test.first_tab {
            return Poll::Fail("the new tab was not activated".into());
        }
        if url != "velocity://newtab" || loading {
            return Poll::Pending;
        }
        // Switch back and close the new tab.
        win.run_command(core, Command::PrevTab);
        if win.strip.active_id() != test.first_tab {
            return Poll::Fail("switching tabs did not activate the first tab".into());
        }
        win.close_tab(core, active);
        return Poll::Pending;
    }
    if win.strip.len() == test.tab_count && win.strip.active_id() == test.first_tab {
        let closed = win.strip.closed().count();
        return Poll::Pass(format!(
            "opened, switched and closed a tab ({} tabs, {} live views, {closed} remembered)",
            win.strip.len(),
            win.views().count()
        ));
    }
    Poll::Pending
}

fn step_overlay(_test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        win.ensure_overlay(core);
        win.request_popup("main_menu");
        return Poll::Pending;
    }
    match win.overlay_kind() {
        Some("main_menu") if win.overlay_is_shown() => {
            win.dismiss_overlay(core);
            Poll::Pass("the popup document rendered the main menu and was placed".into())
        }
        _ => Poll::Pending,
    }
}

fn step_layout_feedback(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.chrome_height_before = win.chrome_height();
        return match crate::browser::handlers::set_setting(
            win,
            core,
            "show_bookmarks_bar",
            json!(true),
        ) {
            Ok(_) => Poll::Pending,
            Err(err) => Poll::Fail(err.to_string()),
        };
    }
    let now = win.chrome_height();
    if now > test.chrome_height_before + 10.0 {
        Poll::Pass(format!(
            "toolbar grew from {} to {now} px after enabling the bookmarks bar",
            test.chrome_height_before
        ))
    } else {
        Poll::Pending
    }
}

fn step_zoom(_test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(win) = window(app) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let zoom = win.zoom_active("in");
        if (zoom - 1.1).abs() > 0.001 {
            return Poll::Fail(format!("zoom is {zoom}, expected 1.1"));
        }
        return Poll::Pending;
    }
    let zoom = win.zoom_active("reset");
    if (zoom - 1.0).abs() < 0.001 {
        Poll::Pass("zoom in and reset".into())
    } else {
        Poll::Fail(format!("zoom is {zoom} after reset"))
    }
}

fn step_download(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        // wry's WebKitGTK backend does not turn attachment responses into
        // downloads; the download manager is exercised on WebView2 only.
        return Poll::Skip("downloads are only wired for WebView2".into());
    }
    let url = test.server.url("/download");
    let dir = test.download_dir.clone();
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        if let Err(err) = crate::browser::handlers::set_setting(
            win,
            core,
            "download_dir",
            json!(dir.to_string_lossy()),
        ) {
            return Poll::Fail(err.to_string());
        }
        for (_, view) in win.views() {
            view.set_download_dir(dir.clone());
        }
        win.navigate_input(core, id, &url, false);
        return Poll::Pending;
    }
    let rows = core
        .db
        .call(|conn| crate::downloads::list(conn, "velocity-selftest", 5, 0))
        .unwrap_or_default();
    let Some(row) = rows.first() else {
        return Poll::Pending;
    };
    match row.state {
        crate::downloads::DownloadState::Completed => {
            let path = PathBuf::from(&row.path);
            if !path.starts_with(&dir) {
                return Poll::Fail(format!("saved outside the download folder: {}", row.path));
            }
            match std::fs::read(&path) {
                Ok(bytes) if bytes == DOWNLOAD_BODY => Poll::Pass(format!(
                    "{} bytes saved to the configured folder and recorded",
                    bytes.len()
                )),
                Ok(bytes) => Poll::Fail(format!(
                    "file has {} bytes, expected {}",
                    bytes.len(),
                    DOWNLOAD_BODY.len()
                )),
                Err(err) => Poll::Fail(format!("cannot read the downloaded file: {err}")),
            }
        }
        crate::downloads::DownloadState::InProgress | crate::downloads::DownloadState::Paused => {
            Poll::Pending
        }
        other => Poll::Fail(format!("download ended as {other:?}: {:?}", row.error)),
    }
}

/// Opens a tab bound to a proxy and loads a page through it.
///
/// The whole path is real: the tab's own WebView environment is pointed at
/// the Velocity gateway, the gateway reads the proxy's password from the
/// vault and adds it, and a stand-in HTTP proxy that insists on those
/// credentials forwards to the test server.
fn step_tab_proxy(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::proxy::{
        model::{ProxyInput, ProxyKind},
        service, store,
        testkit::{MockProxy, ProxyBehavior},
    };
    if first {
        let Some(handle) = app.core.proxy.runtime_handle() else {
            return Poll::Fail("the network runtime did not start".into());
        };
        let mock = handle.block_on(MockProxy::http(ProxyBehavior {
            credentials: Some((PROXY_USER.into(), PROXY_PASSWORD.into())),
            map_all_to: Some(test.server.port),
            ..ProxyBehavior::default()
        }));
        let draft = match (ProxyInput {
            name: "Self-test proxy".into(),
            kind: Some(ProxyKind::Http),
            host: "127.0.0.1".into(),
            port: u32::from(mock.port()),
            username: PROXY_USER.into(),
            password: Some(PROXY_PASSWORD.into()),
            ..ProxyInput::default()
        })
        .validate()
        {
            Ok(draft) => draft,
            Err(err) => return Poll::Fail(format!("proxy input rejected: {err}")),
        };
        let vault = app.core.vault.clone();
        let stored = app.core.db.call(move |conn| {
            let id = store::insert(conn, vault.as_ref(), &draft)?;
            // The password must not be readable in the database.
            let blob: Option<Vec<u8>> =
                conn.query_row("SELECT secret FROM proxies WHERE id = ?1", [id], |row| {
                    row.get(0)
                })?;
            let leaked = blob.is_some_and(|blob| {
                blob.windows(PROXY_PASSWORD.len())
                    .any(|window| window == PROXY_PASSWORD.as_bytes())
            });
            Ok((id, leaked, service::load(conn, vault.as_ref())?))
        });
        let (id, leaked, data) = match stored {
            Ok(stored) => stored,
            Err(err) => return Poll::Fail(format!("cannot store the proxy: {err}")),
        };
        if leaked {
            return Poll::Fail("the proxy password is readable in the database".into());
        }
        app.core.proxy.set_data(data, &app.core.settings);
        let core = &mut app.core;
        let Some(win) = app.windows.values_mut().next() else {
            return Poll::Fail("no window".into());
        };
        let tab = win.open_tab(
            core,
            &format!("http://{PROXY_ONLY_HOST}/page2"),
            crate::tabs::InsertAt::End,
            true,
            None,
            &format!("proxy:{id}"),
        );
        test.proxy = Some(ProxyFixture {
            mock,
            id,
            tab,
            hits_before_failure: 0,
        });
        return Poll::Pending;
    }
    let Some(fixture) = &test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    let Some(tab) = win.strip.get(fixture.tab) else {
        return Poll::Fail("the proxy tab is gone".into());
    };
    if let Some(error) = &tab.error {
        let problem = app.core.proxy.router().problem_for(PROXY_ONLY_HOST);
        return Poll::Fail(format!(
            "the page failed to load through the proxy ({error}; gateway: {problem:?}; \
             proxy saw {:?})",
            fixture.mock.requests()
        ));
    }
    if tab.loading || tab.title != "Velocity Test Page 2" {
        return Poll::Pending;
    }
    let seen = fixture.mock.requests();
    let expected = format!("{PROXY_USER}:{PROXY_PASSWORD}");
    let Some(request) = seen
        .iter()
        .find(|r| r.target == format!("{PROXY_ONLY_HOST}:80"))
    else {
        return Poll::Fail(format!("the proxy did not see the request: {seen:?}"));
    };
    if request.authorization.as_deref() != Some(expected.as_str()) {
        return Poll::Fail("the gateway did not present the stored credentials".into());
    }
    let traffic = app.core.proxy.router().traffic();
    let through = traffic
        .get(&crate::proxy::router::Via::Proxy(fixture.id))
        .map(|t| t.connections)
        .unwrap_or(0);
    if through == 0 {
        return Poll::Fail("the gateway recorded no connection through the proxy".into());
    }
    Poll::Pass(format!(
        "a tab bound to a proxy loaded http://{PROXY_ONLY_HOST}/ through gateway and proxy \
         ({through} connection(s)); credentials came from the vault"
    ))
}

/// The tab's proxy stops working: the tab must show an error, and the test
/// server must not be contacted any other way.
fn step_tab_proxy_down(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let hits = test.server.hits.load(Ordering::Relaxed);
    let Some(fixture) = &mut test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().next() else {
        return Poll::Fail("no window".into());
    };
    if first {
        fixture.mock.set_failing(true);
        fixture.hits_before_failure = hits;
        win.navigate_display(
            core,
            fixture.tab,
            &format!("http://{PROXY_ONLY_HOST}/page1"),
            true,
            false,
        );
        return Poll::Pending;
    }
    let Some(tab) = win.strip.get(fixture.tab) else {
        return Poll::Fail("the proxy tab is gone".into());
    };
    if tab.title == "Velocity Test Page 1" {
        return Poll::Fail("the page loaded although its proxy was down".into());
    }
    // What the tab ends up showing differs by engine: the browser's error
    // page where the engine reports a failed navigation, or the gateway's
    // own refusal document where it does not.
    let refused = tab.error.is_some() || tab.title == "Velocity";
    if tab.loading || !refused {
        return Poll::Pending;
    }
    if hits != fixture.hits_before_failure {
        return Poll::Fail(format!(
            "the test server was contacted {} time(s) while the proxy was down",
            hits - fixture.hits_before_failure
        ));
    }
    let Some(problem) = core.proxy.router().problem_for(PROXY_ONLY_HOST) else {
        return Poll::Fail("the gateway did not record why the connection failed".into());
    };
    let error = tab
        .error
        .clone()
        .unwrap_or_else(|| "gateway refusal page".into());
    let error = format!("{error}; gateway: {}", problem.code);
    let tab_id = fixture.tab;
    win.close_tab(core, tab_id);
    if let Some(first_tab) = test.first_tab {
        win.activate_tab(core, first_tab);
    }
    Poll::Pass(format!(
        "error page shown ({error}); nothing reached the server while the proxy was down"
    ))
}

fn step_private(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let url = test.server.url("/page2");
    if first {
        app.core.queue(super::state::AppAction::NewWindow {
            private: true,
            urls: vec![url],
        });
        return Poll::Pending;
    }
    let private_id = app
        .windows
        .iter()
        .find(|(_, win)| win.private)
        .map(|(id, _)| *id);
    let Some(private_id) = private_id else {
        return Poll::Pending;
    };
    let loaded = app
        .windows
        .get(&private_id)
        .and_then(|win| win.strip.active())
        .map(|tab| {
            tab.url == url
                && tab.title == "Velocity Test Page 2"
                && !tab.loading
                && tab.state == TabState::Live
        })
        .unwrap_or(false);
    if !loaded {
        return Poll::Pending;
    }
    // Give a (wrong) history write the chance to happen before checking.
    if test.step_started.elapsed() < Duration::from_millis(1500) {
        return Poll::Pending;
    }
    app.core.db.flush();
    let lookup = url.clone();
    let recorded = app
        .core
        .db
        .call(move |conn| crate::history::find_url(conn, &lookup))
        .ok()
        .flatten()
        .is_some();
    app.core
        .queue(super::state::AppAction::ForceCloseWindow(private_id));
    if recorded {
        Poll::Fail("a page visited in a private window was written to history".into())
    } else {
        Poll::Pass("page loaded in a private window; nothing recorded".into())
    }
}

fn step_session(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if first {
        app.save_session(false);
        app.core.db.flush();
    }
    let expected = test.server.url("/page1");
    let session = app
        .core
        .db
        .call(|conn| crate::tabs::session::load(conn, "current"))
        .ok()
        .flatten();
    match session {
        Some(session) => {
            let urls: Vec<&str> = session
                .windows
                .iter()
                .flat_map(|w| w.tabs.iter().map(|t| t.url.as_str()))
                .collect();
            if urls.contains(&expected.as_str()) && session.windows.len() == 1 {
                Poll::Pass(format!(
                    "{} window, {} tab(s) saved; private window excluded",
                    session.windows.len(),
                    urls.len()
                ))
            } else if test.step_started.elapsed() > Duration::from_secs(3) {
                Poll::Fail(format!(
                    "unexpected session contents: {urls:?} in {} windows",
                    session.windows.len()
                ))
            } else {
                Poll::Pending
            }
        }
        None => Poll::Pending,
    }
}
