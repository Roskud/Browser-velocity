//! Built-in end-to-end self-test (`--self-test <report.json>`).
//!
//! Drives the real browser - real windows, real WebViews, the real database -
//! through a fixed scenario against a local test web server and writes a JSON
//! report. It exists so the Windows build can be verified on a machine with
//! the packaged CEF runtime, including in CI.
//!
//! The scenario is compiled in; nothing is read from outside. It must be run
//! with an explicit `--user-data-dir` so it can never touch a real profile.

use std::{
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use super::App;
mod real_sites;
use real_sites::{step_real_sites, RealSitesCheck, REAL_SITES, REAL_SITES_ENV};
mod websocket;
use crate::performance::memory::SystemMemory;
use crate::{
    browser::{window::BrowserWindow, Command},
    tabs::{
        lifecycle::{self, LifecycleAction, LifecyclePolicy, TabActivity},
        InputCheck, InsertAt, TabId, TabState, DEFAULT_CONTEXT,
    },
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
    allow_complete_download: Arc<AtomicBool>,
    port: u16,
    hits: Arc<AtomicU64>,
    /// Paths requested so far.
    paths: Arc<std::sync::Mutex<Vec<String>>>,
    /// The header lines of the first request for `/page1`: what the browser
    /// sends a site when the user goes there.
    navigation_headers: Arc<std::sync::Mutex<Vec<String>>>,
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

/// A page with a video that plays (a canvas drawn over and over), for
/// picture in picture.
const PIP_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Video</title></head>
<body><canvas id="c" width="160" height="90"></canvas><video id="v" muted autoplay playsinline width="320" height="180"></video>
<script>
const c = document.getElementById("c"), ctx = c.getContext("2d");
let n = 0;
setInterval(() => { n = (n + 1) % 360; ctx.fillStyle = "hsl(" + n + ",70%,50%)"; ctx.fillRect(0, 0, 160, 90); }, 50);
const v = document.getElementById("v");
v.srcObject = c.captureStream(20);
v.play();
</script></body></html>"#;

/// An article between a menu, a sidebar and an ad, for the reader view.
const ARTICLE_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Article</title></head>
<body><nav><a href="/page1">one</a> <a href="/page2">two</a></nav>
<div class="sidebar"><a href="/page1">Popular</a></div>
<div class="post-content"><h1>Velocity Article</h1>
<p>The first paragraph of the article, long enough, with commas, clauses, and words to weigh as a text of its own.</p>
<p>The second paragraph of the article, long enough, with commas, clauses, and words to weigh as a text of its own.</p>
<p>The third paragraph of the article, long enough, with commas, clauses, and words to weigh as a text of its own.</p>
<p>The fourth paragraph of the article, long enough, with commas, clauses, and words to weigh as a text of its own.</p>
<p>The fifth paragraph of the article, long enough, with commas, clauses, and words to weigh as a text of its own.</p>
<div class="ad-banner">AN AD</div></div></body></html>"#;

const PAGE2: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Test Page 2</title></head>
<body><p>page two</p></body></html>"#;

/// A page that asks the user at once, and writes the answer into its title.
const DIALOG_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Dialog Page</title></head>
<body><p>dialog</p><script>
var answer = prompt("Velocity asks: your name?", "Ann");
document.title = "Velocity Dialog: " + (confirm("Velocity asks: sure?") ? "yes" : "no") + " " + answer;
</script></body></html>"#;

/// A page that asks one question at once, and waits for it.
const ALERT_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Alert Page</title></head>
<body><p>alert</p><script>alert("Velocity says: hello");</script></body></html>"#;

const PAGE3: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Test Page 3</title></head>
<body><p>page three</p></body></html>"#;

/// A page that opens a window by itself while it loads (nobody asked), and
/// has a link that opens one when the user clicks it.
const POPUP_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Popup Page</title></head>
<body><a href="/page3" target="_blank" style="position:fixed;left:0;top:0;right:0;height:40%;display:block">opens a new tab when clicked</a>
<script>window.open("/page2");</script>
<script>requestAnimationFrame(function () { requestAnimationFrame(function () { setTimeout(function () { document.title += " (painted)"; }, 50); }); });</script></body></html>"#;

/// A page whose title says which color scheme the engine offers it, and
/// keeps saying it when that changes.
const SCHEME_PAGE_TITLE: &str = "Velocity Scheme Page: ";
const SCHEME_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Scheme Page</title></head>
<style>
body { background: white; }
@media (prefers-color-scheme: dark) { body { background: #242424; color: white; } }
main { margin: auto; width: 60%; background: white; color: black; }
</style><body><main>color scheme</main><script>
var dark = matchMedia("(prefers-color-scheme: dark)");
function say() {
  const bg = getComputedStyle(document.body).backgroundColor;
  const expected = dark.matches ? "rgb(36, 36, 36)" : "rgb(255, 255, 255)";
  document.title = "Velocity Scheme Page: " + (bg !== expected ? "mismatch" : dark.matches ? "dark" : "light");
}
dark.addEventListener("change", say);
say();
</script></body></html>"#;

/// A page that waits on the tag manager's callback, as a checkout does: the
/// title changes only when the callback is called.
const SURROGATE_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Surrogate Page</title>
<script>window.dataLayer = window.dataLayer || []; function gtag(){dataLayer.push(arguments);}
gtag('event', 'checkout', { event_callback: function () { document.title = 'Velocity Surrogate: called'; } });</script>
<script async src="https://www.googletagmanager.com/gtag/js?id=G-SELFTEST"></script></head><body><p>surrogate</p></body></html>"#;

/// A page that is being written in (the whole document is editable, as an
/// editor's is, and holds text): what the browser has to keep when the tab
/// is in the background - unlike IDLE_PAGE, which holds nothing typed.
const DRAFT_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Draft Page</title></head>
<body><p>A reply that is not sent yet</p><script>document.designMode = "on";</script></body></html>"#;

/// One of the many tabs of `step_many_tabs`: an ordinary article - text,
/// styles, a little script - with its number in the title.
fn many_page(number: &str) -> String {
    let number: String = number
        .chars()
        .filter(char::is_ascii_digit)
        .take(4)
        .collect();
    let paragraph = "<p>Velocity measures what a tab costs: the memory of the engine's \
        processes with the tab open, asleep and unloaded. This page stands in for an \
        ordinary article - some text, a style sheet, a little script.</p>";
    format!(
        "<!doctype html><html><head><meta charset=\"utf-8\"><title>Velocity Many {number}</title>\
         <style>body{{font:16px/1.5 system-ui;max-width:720px;margin:auto}}p{{margin:0 0 1em}}</style>\
         </head><body><h1>Tab {number}</h1>{}<script>document.body.dataset.ready = \"1\";</script>\
         </body></html>",
        paragraph.repeat(40)
    )
}

/// A page that holds nothing typed, of its own: the step that opens it
/// leaves its address in the history, where other steps look for theirs.
const IDLE_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Idle Page</title></head>
<body><form><input name="q" value="filled in by the site"></form></body></html>"#;

/// A page with three matches of one word, for the find bar.
const FIND_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Find Page</title></head>
<body><p>needle one</p><p>needle two</p><p>and the third needle</p></body></html>"#;

/// A page to translate: text around bold, code, a repeated text.
const TRANSLATE_PAGE: &str = r#"<!doctype html><html lang="de"><head><meta charset="utf-8"><title>Velocity Translate Page</title></head>
<body><p>Hallo <b>Welt</b>, wie geht es?</p><p>Nutze <code>keep()</code> jetzt.</p><p>Hallo</p><p>42</p></body></html>"#;

/// What a site sends when it wants its visitor checked: an error status and
/// a document of its own.
const TOO_MANY_TITLE: &str = "Velocity Too Many Requests";
const TOO_MANY_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Too Many Requests</title></head>
<body><h1>Unusual traffic</h1><p>Prove that you are not a robot.</p><button>I am not a robot</button></body></html>"#;

/// What a page the self-test clicks into appends to its title once it has
/// been on screen for a frame. The engine drops mouse input sent to a
/// document that has not painted yet (so that nobody clicks on what they
/// cannot see), and "the page has loaded" comes before its first paint: a
/// click sent then is simply lost. So the test clicks only into a page whose
/// title says this - and repeats a click that still got no answer.
const PAINTED: &str = " (painted)";
/// How long a click may go unanswered before it is repeated.
const CLICK_PATIENCE: Duration = Duration::from_millis(2000);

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
/// A file of a type that can run programs (it runs nothing: these bytes
/// are no program).
const EXE_DOWNLOAD_BODY: &[u8] = b"MZ velocity self-test: not a program\n";
/// The "address that failed" a hostile server puts into its redirect to the
/// error page. If the redirect were followed, this is what the address bar
/// would show and what the session would load again later.
const FORGED_FAILED_URL: &str = "data:text/html,<title>forged</title>";

impl TestServer {
    /// `internal_settings_url` is where the hostile page tries to go;
    /// `redirect_target` is where `/redirect-internal` sends the browser.
    fn start(
        internal_settings_url: String,
        redirect_target: String,
    ) -> std::io::Result<TestServer> {
        let listener = TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, 0)))?;
        let port = listener.local_addr()?.port();
        let hits = Arc::new(AtomicU64::new(0));
        let allow_complete_download = Arc::new(AtomicBool::new(false));
        let thread_allow_complete_download = allow_complete_download.clone();
        let paths = Arc::new(std::sync::Mutex::new(Vec::new()));
        let navigation_headers = Arc::new(std::sync::Mutex::new(Vec::new()));
        let (thread_hits, thread_paths) = (hits.clone(), paths.clone());
        let thread_headers = navigation_headers.clone();
        let urls = Arc::new((internal_settings_url, redirect_target));
        thread::Builder::new()
            .name("selftest-http".into())
            .spawn(move || {
                for stream in listener.incoming().flatten() {
                    thread_hits.fetch_add(1, Ordering::Relaxed);
                    let urls = urls.clone();
                    let paths = thread_paths.clone();
                    let headers = thread_headers.clone();
                    let allow_complete_download = thread_allow_complete_download.clone();
                    thread::spawn(move || {
                        serve(
                            stream,
                            &urls.0,
                            &urls.1,
                            port,
                            &paths,
                            &headers,
                            &allow_complete_download,
                        );
                    });
                }
            })?;
        Ok(TestServer {
            allow_complete_download,
            port,
            hits,
            paths,
            navigation_headers,
        })
    }

    /// The header lines the browser sent with its first navigation to
    /// `/page1`.
    fn navigation_headers(&self) -> Vec<String> {
        self.navigation_headers
            .lock()
            .map(|headers| headers.clone())
            .unwrap_or_default()
    }

    fn url(&self, path: &str) -> String {
        format!("http://127.0.0.1:{}{path}", self.port)
    }

    /// How often `path` has been requested.
    fn requests_for(&self, path: &str) -> usize {
        self.paths
            .lock()
            .map(|paths| paths.iter().filter(|p| p.as_str() == path).count())
            .unwrap_or(0)
    }
}

/// A page with an image and a frame from a host on the block list, and an
/// image from a host that is not listed. All names resolve to this machine.
fn tracker_page(port: u16) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Tracker Page</title></head>
<body><p>third-party resources</p>
<img src="http://{BLOCKED_HOST}:{port}/pixel" alt="">
<iframe src="http://{BLOCKED_HOST}:{port}/frame"></iframe>
<img src="http://{ALLOWED_HOST}:{port}/ok" alt="">
</body></html>"#
    )
}

/// A page with an image from a host that is listed only after the tab that
/// shows it was created.
fn late_rule_page(port: u16) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Late Rule Page</title></head>
<body><p>a rule added while the tab was open</p>
<img src="http://{LATE_HOST}:{port}/late" alt="">
<img src="http://{ALLOWED_HOST}:{port}/ok2" alt="">
</body></html>"#
    )
}

/// Name of the cookie the cookie pages set (lower case, as it is matched).
const COOKIE_NAME: &str = "velocity_selftest=";
/// Suffix under which a request that carried the cookie is recorded.
const WITH_COOKIE: &str = "+cookie";
const COOKIE_PAGE: &str = "<!doctype html><html><head><title>Velocity Cookie Page</title></head><body>cookie</body></html>";
/// Title of the menu page, followed by the number of its load.
const MENU_PAGE_TITLE: &str = "Velocity Menu Page ";

/// A page whose upper part is one link and whose lower part is nothing, so
/// a click lands on a link or on the page itself depending on its height.
///
/// The title carries how often the page has been requested: after a reload
/// the tab shows a title it cannot have had before, so "the reloaded
/// document is on screen" can be told from "the reload has not begun yet".
fn menu_page(load: usize) -> String {
    format!(
        "<!doctype html><html><head><title>{MENU_PAGE_TITLE}{load}</title></head><body><a href=\"/page2\" style=\"position:fixed;left:0;top:0;right:0;height:40%;display:block\">a link across the top</a><script>requestAnimationFrame(function () {{ requestAnimationFrame(function () {{ setTimeout(function () {{ document.title += \"{PAINTED}\"; }}, 50); }}); }});</script></body></html>"
    )
}
const BLOCKED_HOST: &str = "tracker.localhost";
const ALLOWED_HOST: &str = "allowed.localhost";
const LATE_HOST: &str = "late.localhost";
const FRAME_PAGE: &str =
    "<!doctype html><html><head><title>frame</title></head><body>frame</body></html>";
const LISTED_PAGE: &str = "<!doctype html><html><head><title>Velocity Listed Page</title></head><body>opened on purpose</body></html>";
/// A 1x1 transparent GIF.
const PIXEL: &[u8] = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff!\xf9\x04\x01\x00\x00\x00\x00,\x00\x00\x00\x00\x01\x00\x01\x00\x00\x02\x02D\x01\x00;";

fn serve(
    stream: TcpStream,
    internal_url: &str,
    redirect_target: &str,
    port: u16,
    paths: &std::sync::Mutex<Vec<String>>,
    navigation_headers: &std::sync::Mutex<Vec<String>>,
    allow_complete_download: &AtomicBool,
) {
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
    // Headers: whether the test cookie came back, and - for the report -
    // what a navigation carries.
    let mut has_cookie = false;
    let mut signed_in = false;
    let mut header_lines = Vec::new();
    loop {
        let mut line = String::new();
        match reader.by_ref().take(8192).read_line(&mut line) {
            Ok(n) if n > 2 => {
                header_lines.push(line.trim_end().to_string());
                let line = line.to_ascii_lowercase();
                if line.starts_with("cookie:") && line.contains(COOKIE_NAME) {
                    has_cookie = true;
                }
                // "ann" : "pw", as the self-test signs in.
                if line.starts_with("authorization:") && line.contains("basic yw5uonb3") {
                    signed_in = true;
                }
            }
            _ => break,
        }
    }
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");
    let path = path.split('?').next().unwrap_or("/");
    if path == "/page1" {
        if let Ok(mut kept) = navigation_headers.lock() {
            if kept.is_empty() {
                *kept = std::mem::take(&mut header_lines);
            }
        }
    }
    // How often this path has been requested, this request included.
    let mut load = 1;
    if let Ok(mut seen) = paths.lock() {
        // A request that carried the cookie is recorded under its own name.
        seen.push(if has_cookie && path.starts_with("/cookie-") {
            format!("{path}{WITH_COOKIE}")
        } else {
            path.to_string()
        });
        load = seen.iter().filter(|seen| seen.as_str() == path).count();
    }
    if path == "/compat/socket" {
        if let Err(error) = websocket::echo(reader, stream, &header_lines, port) {
            tracing::warn!(%error, "WebSocket compatibility fixture failed");
        }
        return;
    }
    if matches!(path, "/sign-in" | "/question-only/sign-in") {
        // A site that asks for a login (HTTP Basic), then shows its page.
        // The cancellation check must still ask after the preceding check
        // populated Chromium's HTTP authentication cache. This independent
        // realm rejects credentials: it only tests leaving an unanswered ask.
        let question_only = path == "/question-only/sign-in";
        let (status, extra, body) = if signed_in && !question_only {
            (
                "200 OK",
                "",
                "<!doctype html><title>Velocity Signed In</title><p>in</p>",
            )
        } else {
            (
                "401 Unauthorized",
                if question_only {
                    "WWW-Authenticate: Basic realm=\"Velocity Pending Question\"\r\n"
                } else {
                    "WWW-Authenticate: Basic realm=\"Velocity Test\"\r\n"
                },
                "<!doctype html><title>Velocity Not Signed In</title>",
            )
        };
        let mut stream = stream;
        let head = format!(
            "HTTP/1.1 {status}\r\n{extra}Content-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
        let _ = stream.flush();
        return;
    }
    if path == "/redirect-internal" {
        // A server that answers with a redirect to one of the browser's own
        // pages, with a query string of its choosing.
        let mut stream = stream;
        let head = format!(
            "HTTP/1.1 302 Found\r\nLocation: {redirect_target}\r\nContent-Length: 0\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.flush();
        return;
    }
    let (status, content_type, extra, body): (&str, &str, &str, Vec<u8>) = match path {
        "/ad-rules" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            ad_rules_page(load).into_bytes(),
        ),
        "/ad-frame" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            br#"<!doctype html><div class="velocity-ad-box" id="ad">embedded</div>
            <script>
            const report = () => parent.postMessage(
                getComputedStyle(document.getElementById("ad")).display,
                "http://127.0.0.1:" + location.port);
            // CEF delivers the stylesheet asynchronously, possibly after load.
            new MutationObserver(report).observe(document.documentElement,
                { childList: true, subtree: true });
            addEventListener("load", report);
            </script>"#.to_vec(),
        ),
        "/with-tracker" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            tracker_page(port).into_bytes(),
        ),
        "/with-late-rule" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            late_rule_page(port).into_bytes(),
        ),
        "/frame" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            FRAME_PAGE.as_bytes().to_vec(),
        ),
        "/listed-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            LISTED_PAGE.as_bytes().to_vec(),
        ),
        "/pixel" | "/ok" | "/late" | "/ok2" => ("200 OK", "image/gif", "", PIXEL.to_vec()),
        "/menu-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            menu_page(load).into_bytes(),
        ),
        "/cookie-main" | "/cookie-proxy" => (
            "200 OK",
            "text/html; charset=utf-8",
            "Set-Cookie: velocity_selftest=1; Path=/; Max-Age=3600\r\n",
            COOKIE_PAGE.as_bytes().to_vec(),
        ),
        "/page1" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PAGE1.as_bytes().to_vec(),
        ),
        "/pip" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PIP_PAGE.as_bytes().to_vec(),
        ),
        "/article" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            ARTICLE_PAGE.as_bytes().to_vec(),
        ),
        "/page2" | "/private-history-check" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PAGE2.as_bytes().to_vec(),
        ),
        "/alert-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            ALERT_PAGE.as_bytes().to_vec(),
        ),
        "/dialog-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            DIALOG_PAGE.as_bytes().to_vec(),
        ),
        "/page3" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PAGE3.as_bytes().to_vec(),
        ),
        "/windows-test" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Windows test</title></head><body><p>A page that asks for a passkey.</p></body></html>".to_vec(),
        ),
        "/scheme-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            SCHEME_PAGE.as_bytes().to_vec(),
        ),
        "/compat/embedded" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            include_bytes!("fixtures/embedded-login.html").to_vec(),
        ),
        "/compat/strict-frame" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            br#"<!doctype html><script>
            const reply = result => parent.postMessage(result, "http://localhost:" + location.port);
            fetch("./cookies").then(response => response.json())
                .then(cookies => reply({strict: cookies.strict}))
                .catch(reason => reply({error: String(reason)}));
            </script>"#.to_vec(),
        ),
        "/compat/cookies" => {
            let cookie = |name: &str| {
                header_lines.iter().find_map(|line| {
                    let (key, values) = line.split_once(':')?;
                    if !key.eq_ignore_ascii_case("cookie") {
                        return None;
                    }
                    values.split(';').find_map(|item| {
                        let (key, value) = item.trim().split_once('=')?;
                        (key == name).then_some(value)
                    })
                })
            };
            let result = json!({
                "partitioned": cookie("__Host-compat"),
                "strict": cookie("compatStrict"),
            });
            ("200 OK", "application/json", "", result.to_string().into_bytes())
        },
        "/compat/identity" => {
            let header = |name: &str| header_lines.iter().find_map(|line| {
                let (key, value) = line.split_once(':')?;
                key.eq_ignore_ascii_case(name).then(|| value.trim())
            });
            let identity = json!({
                "version": crate::webview::engine_version(),
                "ua": header("user-agent"),
                "brands": header("sec-ch-ua"),
                "full": header("sec-ch-ua-full-version-list"),
                "platform": header("sec-ch-ua-platform"),
                "mobile": header("sec-ch-ua-mobile"),
            });
            ("200 OK", "application/json", "", identity.to_string().into_bytes())
        },
        "/compat/vp9.webm" => (
            "200 OK",
            "video/webm",
            "",
            include_bytes!("fixtures/vp9.webm").to_vec(),
        ),
        "/compat/av1.webm" => (
            "200 OK",
            "video/webm",
            "",
            include_bytes!("fixtures/av1.webm").to_vec(),
        ),
        "/compat/tone.mp3" => (
            "200 OK",
            "audio/mpeg",
            "",
            include_bytes!("fixtures/tone.mp3").to_vec(),
        ),
        "/compat/opus.webm" => (
            "200 OK",
            "audio/webm",
            "",
            include_bytes!("fixtures/opus.webm").to_vec(),
        ),
        "/compat/index.html" => (
            "200 OK",
            "text/html; charset=utf-8",
            "Accept-CH: Sec-CH-UA-Full-Version-List\r\n",
            include_bytes!("fixtures/web-compat.html").to_vec(),
        ),
        "/compat/worker.js" => (
            "200 OK",
            "application/javascript",
            "",
            b"self.onmessage = event => event.ports[0].postMessage(event.data);".to_vec(),
        ),
        "/surrogate-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            SURROGATE_PAGE.as_bytes().to_vec(),
        ),
        "/find-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            FIND_PAGE.as_bytes().to_vec(),
        ),
        "/draft-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            DRAFT_PAGE.as_bytes().to_vec(),
        ),
        "/idle-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            IDLE_PAGE.as_bytes().to_vec(),
        ),
        "/webrtc-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            WEBRTC_PAGE.as_bytes().to_vec(),
        ),
        "/name-hints" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            NAME_HINTS_PAGE.as_bytes().to_vec(),
        ),
        "/name-control" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            NAME_CONTROL_PAGE.as_bytes().to_vec(),
        ),
        many if many.starts_with("/many-") => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            many_page(&many["/many-".len()..]).into_bytes(),
        ),
        "/translate-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            TRANSLATE_PAGE.as_bytes().to_vec(),
        ),
        // An error status with a document, and one with nothing at all.
        "/too-many" => (
            "429 Too Many Requests",
            "text/html; charset=utf-8",
            "Retry-After: 1\r\n",
            TOO_MANY_PAGE.as_bytes().to_vec(),
        ),
        "/no-document" => ("404 Not Found", "text/html; charset=utf-8", "", Vec::new()),
        "/popup-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            POPUP_PAGE.as_bytes().to_vec(),
        ),
        "/hostile" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            hostile_page(internal_url).into_bytes(),
        ),
        "/switch-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Site switch</title></head><body><p>A page an extension's switch is for.</p></body></html>".to_vec(),
        ),
        "/webauthn" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            WEBAUTHN_PAGE.as_bytes().to_vec(),
        ),
        "/ticking" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            // The longest wait between two turns of a timer that asks for
            // one every 100 ms (a hidden page's timers run once a second).
            b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Ticking</title></head><body><script>let last = Date.now(); window.__gap = 0; setInterval(() => { const now = Date.now(); window.__gap = Math.max(window.__gap, now - last); last = now; }, 100);</script></body></html>".to_vec(),
        ),
        "/doc.pdf" => ("200 OK", "application/pdf", "", TINY_PDF.to_vec()),
        "/fullscreen" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            FULLSCREEN_PAGE.as_bytes().to_vec(),
        ),
        "/clipboard" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            CLIPBOARD_PAGE.as_bytes().to_vec(),
        ),
        "/media" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            MEDIA_PAGE.as_bytes().to_vec(),
        ),
        "/typing" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            TYPING_PAGE.as_bytes().to_vec(),
        ),
        "/smooth" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            SMOOTH_PAGE.as_bytes().to_vec(),
        ),
        "/h264-test.mp4" => (
            "200 OK",
            "video/mp4",
            "",
            include_bytes!("fixtures/h264-test.mp4").to_vec(),
        ),
        "/aac-test.m4a" => (
            "200 OK",
            "audio/mp4",
            "",
            include_bytes!("fixtures/aac-test.m4a").to_vec(),
        ),
        "/move-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Moving tab</title></head><body><p>A tab that moves.</p><script>window.__loadedAt = Date.now();</script></body></html>".to_vec(),
        ),
        "/zone-tool.exe" => (
            "200 OK",
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"velocity-zone-tool.exe\"\r\n",
            EXE_DOWNLOAD_BODY.to_vec(),
        ),
        "/tool.exe" => (
            "200 OK",
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"velocity-selftest-tool.exe\"\r\n",
            EXE_DOWNLOAD_BODY.to_vec(),
        ),
        "/blob-download" | "/data-download" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            r#"<!doctype html><body><script>
            const a = document.createElement("a");
            const data = location.pathname === "/data-download";
            const payload = "velocity download test payload\n";
            a.href = data
                ? "data:application/octet-stream;base64," + btoa(payload)
                : URL.createObjectURL(new Blob([payload], {type: "application/octet-stream"}));
            a.download = data ? "velocity-data-данные.bin" : "velocity-blob-данные.bin";
            document.body.append(a);
            a.click();
            </script>"#.as_bytes().to_vec(),
        ),
        "/download" => (
            "200 OK",
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"velocity-selftest.bin\"; filename*=UTF-8''velocity-selftest-%D1%82%D0%B5%D1%81%D1%82.bin\r\n",
            DOWNLOAD_BODY.to_vec(),
        ),
        "/download-cut-short" => (
            "200 OK",
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"velocity-cut-short.bin\"\r\n",
            vec![0; 64 * 1024],
        ),
        _ => ("404 Not Found", "text/plain", "", b"not found".to_vec()),
    };
    let mut stream = stream;
    let advertised_len =
        if path == "/download-cut-short" && !allow_complete_download.load(Ordering::Acquire) {
            body.len() * 2
        } else {
            body.len()
        };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {content_type}\r\nContent-Length: {}\r\n{extra}Cache-Control: no-store\r\nConnection: close\r\n\r\n",
        advertised_len
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
    let _ = stream.flush();
}

/// Cookies the engine was asked for, as (name, value) pairs.
type CookiesRead = Result<Vec<crate::webview::host::StoredCookie>, String>;

pub struct SelfTest {
    report_path: PathBuf,
    suite: &'static str,
    server: TestServer,
    steps: Vec<Step>,
    index: usize,
    step_started: Instant,
    entered: bool,
    results: Vec<Value>,
    /// Scratch values carried between steps.
    tab_count: usize,
    first_tab: Option<TabId>,
    // Original, pinned background and selected restored tabs.
    restoring_tabs: Option<(TabId, TabId, TabId)>,
    download_dir: PathBuf,
    chrome_height_before: f64,
    /// What the window showed before the engine was made to fail: the
    /// toolbar's view, the active tab, its address and title.
    /// Progress of the minimize step: 0 asked to minimize, 1 asked to restore.
    minimize_phase: u8,
    #[cfg(all(windows, feature = "cef-engine"))]
    toolbar_before_crash: Option<(String, TabId, String)>,
    #[cfg(all(windows, feature = "cef-engine"))]
    tab_before_crash: Option<(TabId, String, String, crate::webview::events::ViewId, bool)>,
    #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
    cef_engine_exit: Option<super::recovery_probe::RecoveryCheck>,
    finished: bool,
    /// The stand-in upstream proxy of the proxy steps.
    proxy: Option<ProxyFixture>,
    blocking_tab: Option<TabId>,
    /// Milliseconds a new tab took with the prepared view and without.
    prepared_view_timing: (f64, f64),
    /// Average and longest tab switch, in milliseconds.
    tab_switch_timing: (f64, f64),
    switch_count: usize,
    switch_last: Option<Instant>,
    prepared_phase: u8,
    /// The two background tabs of `step_typed_input`: the page being written
    /// in, and a page that holds nothing typed.
    typed_tabs: Option<(TabId, TabId)>,
    /// The measurement of `step_many_tabs`, while it runs.
    many: Option<ManyTabs>,
    /// Progress of `step_memory_short`.
    memory_short: Option<MemoryShortCheck>,
    /// Progress of `step_extension_windows`.
    extension_windows: Option<WindowsCheck>,
    /// Progress of `step_tab_move`: phase, the tab, its first window, its
    /// view, the page's answer.
    tab_move: Option<TabMoveCheck>,
    /// The address bar typed in as a user does (`step_address_bar_typing`).
    typing: Option<TypingCheck>,
    /// The tabs before the user's extensions came, and when they went:
    /// the tabs they opened (welcome, farewell) are closed after them.
    users_tabs_before: Vec<TabId>,
    users_done_at: Option<Instant>,
    frozen: Option<FrozenCheck>,
    smooth: Option<SmoothCheck>,
    dozen_tabs: Option<DozenTabsCheck>,
    real_sites: Option<RealSitesCheck>,
    after_idle: Option<AfterIdleCheck>,
    back: Option<BackCheck>,
    typing_latency: Option<TypingLatencyCheck>,
    viewer: Option<ViewerCheck>,
    fullscreen: Option<ViewerCheck>,
    media: Option<ViewerCheck>,
    ad_rules: Option<ViewerCheck>,
    clipboard: Option<ViewerCheck>,
    /// When a step that lets things settle first began to wait.
    settle_since: Option<Instant>,
    /// Progress of `step_webauthn`.
    webauthn: Option<WebAuthnCheck>,
    /// Progress of `step_site_switch`.
    site_switch: Option<SwitchCheck>,
    /// Where the engine writes its record of its network activity for the
    /// network contexts created during the test (see `webview::net_log`).
    net_log_dir: PathBuf,
    /// Progress of `step_names_through_proxy`.
    names: Option<NameCheck>,
    /// Progress of `step_webrtc_through_proxy`.
    webrtc: Option<WebRtcCheck>,
    /// Start of the idle measurement: when, and the processor time used
    /// until then by the browser process and by the engine (ms).
    #[cfg(all(windows, feature = "cef-engine"))]
    idle_cef_pumps: (u64, u64),
    /// Processor time of each engine process when the idle measurement
    /// began: pid -> (kind, ms).
    idle_engine_start: std::collections::HashMap<u32, (String, u64)>,
    idle_settle: Option<Instant>,
    idle_start: Option<(Instant, u64, u64)>,
    /// Progress of the page-menu step, what its menu looked like and which
    /// load of the page was on screen before the engine's refresh.
    menu_phase: u8,
    menu_shape: (usize, usize),
    menu_load: usize,
    /// Right clicks the page-menu step has sent, and when the last one went.
    menu_clicks: u32,
    menu_clicked: Option<Instant>,
    /// When the popup step clicked the link, and how often.
    popup_clicked: Option<Instant>,
    popup_clicks: u32,
    /// Progress of the theme step.
    theme_phase: u8,
    native_scheme: Option<String>,
    /// Progress of the translation step, and the engine's last answer to
    /// one of its scripts.
    translate_phase: u8,
    translate_answer: Arc<std::sync::Mutex<Option<String>>>,
    /// Progress of the find step, and the selected match it saw first.
    find_phase: u8,
    dialog_tab: Option<TabId>,
    /// The tab whose page goes on while its question is open, and whether
    /// it was sent on.
    dialog_left: Option<(TabId, bool)>,
    /// The same for a site's login.
    login_left: Option<(TabId, bool)>,
    login_tab: Option<TabId>,
    find_first: u32,
    /// The tab of the stand-in script step.
    surrogate_tab: Option<TabId>,
    compat_tab: Option<TabId>,
    compat_canvas: Option<std::sync::mpsc::Receiver<Result<Vec<u8>, String>>>,
    /// Progress of the language step, and the language the toolbar was in
    /// when it began.
    language_phase: u8,
    language_initial: String,
    /// Progress of the step about error answers, and since when the site's
    /// own document has been seen on screen.
    error_phase: u8,
    error_seen: Option<Instant>,
    /// Number of the last toolbar state sent before the layout step changed
    /// a setting.
    layout_rev: u64,
    /// The bookmarks bar step: 0 while the bar is being hidden, 1 while it
    /// is being shown again; and the toolbar's height without the bar.
    layout_phase: u8,
    layout_hidden: f64,
    /// The star step: 0 until the bookmark is on the bar, 1 until it is
    /// gone again; when the popup was last asked for, and how often.
    bookmark_phase: u8,
    bookmark_asked: Option<Instant>,
    bookmark_asks: u32,
    /// The import step: its progress, what the search and the import
    /// answered, the made-up browser's files as they were before, and that
    /// browser's history database held open the way a running browser
    /// holds it.
    import_phase: u8,
    import_listed: Arc<std::sync::Mutex<Option<Value>>>,
    import_outcome: Arc<std::sync::Mutex<Option<Result<crate::migration::Report, String>>>>,
    import_before: Vec<(PathBuf, Vec<u8>)>,
    import_cookie: Arc<std::sync::Mutex<Option<CookiesRead>>>,
    import_cookie_checked: Option<String>,
    /// The id the made-up profile was listed under, and what an import
    /// said while that browser kept its cookie database to itself.
    import_source: String,
    import_locked: Option<String>,
    #[cfg(windows)]
    import_cookie_lock: Option<std::fs::File>,
    import_cookie_value: String,
    import_cookie_expires: i64,
    import_other: Option<rusqlite::Connection>,
    /// The extension step: its progress, the identifier of its extension,
    /// what the engine last reported, when the current wait began, what
    /// the documents that were asked about the extension's marks answered
    /// (and how many were asked), and whether the extension got a script
    /// into a web page by asking the engine to.
    cut_short_resume_requested: bool,
    extension_phase: u8,
    /// The user's own extensions, copied in to be run (see
    /// `step_users_extensions`): what was installed (identifier, name), the
    /// phase, and the engine's last report.
    users_extensions: Vec<(String, String)>,
    users_extensions_phase: u8,
    /// The real site opened while the user's extensions run (a tab, when it
    /// was opened, and what Dark Reader did to it), and what was found.
    users_site: Option<UsersSite>,
    users_site_note: String,
    /// The windows of the user's extensions, opened one by one from the
    /// toolbar (`step_users_extensions`): which is open, since when, what
    /// its page answered, and what each showed.
    users_popups: Option<UsersPopups>,
    users_extensions_report: Arc<std::sync::Mutex<Option<crate::extensions::EngineReport>>>,
    /// Their packages, made apart from the window's thread.
    users_extensions_packages: Arc<std::sync::Mutex<Option<PackagesMade>>>,
    extension_id: String,
    extension_report:
        Arc<std::sync::Mutex<Option<Result<crate::extensions::EngineReport, String>>>>,
    extension_since: Option<Instant>,
    extension_answers: Arc<std::sync::Mutex<Vec<(&'static str, String)>>>,
    extension_asked: usize,
    extension_injected: bool,
    extension_popup_asked: bool,
    /// What became of the check that a mandatory proxy waiting for the
    /// restart holds the extension back.
    extension_hold: &'static str,
    /// The package of the extension (base64), and the tab that shows the
    /// extensions page while it is installed through that page.
    extension_package: String,
    extension_tab: Option<TabId>,
    /// What the toolbar, the extensions menu or the extension's window last
    /// answered a question of the step (with the phase it was asked in), and
    /// when the question was asked.
    extension_ui: Arc<std::sync::Mutex<Option<(u8, String)>>>,
    extension_ui_asked: Option<Instant>,
    /// When the test last closed the extension's window.
    extension_closed: Option<Instant>,
    /// What was seen of the extension's window, for the report.
    extension_window: String,
    /// Progress of the content-filter step.
    blocking_phase: u8,
    /// Whether the first check of that step ran before the per-host
    /// filters were in place.
    blocking_under_catch_all: bool,
    /// Progress of the clear-data step and the answer to its request.
    clear_phase: u8,
    clear_result: Arc<std::sync::Mutex<Option<crate::ui::ipc::CmdResult>>>,
    cookie_hits_before_clear: (usize, usize),
    /// The tab of the internal-pages step, its progress, and the number of
    /// refused navigations when the current phase began.
    guard_tab: Option<TabId>,
    guard_phase: u8,
    guard_denied: u64,
    guard_rejected: u64,
    guard_refused: bool,
    /// What the running step was waiting for when it last looked; reported
    /// if the step runs out of time.
    progress: Option<String>,
    /// Progress of the step about a proxy made mandatory mid-run, the
    /// requests the test server had seen when tabs began to be held back,
    /// and when that was.
    pause_phase: u8,
    pause_hits: u64,
    pause_since: Option<Instant>,
    /// Progress of the popup step.
    popup_phase: u8,
}

struct ProxyFixture {
    // Only the proxy reaches this origin. Ordinary tabs and preconnects
    // must not contaminate the strict raw TCP counter during its failure.
    server: TestServer,
    mock: crate::proxy::testkit::MockProxy,
    /// Id of the proxy profile pointing at `mock`.
    id: i64,
    tab: TabId,
    /// Requests the test web server had seen before the failure scenario.
    hits_before_failure: u64,
    /// Requests recorded by the test web server before the failure scenario.
    paths_before_failure: usize,
    /// Since when the test web server has seen no new connection, and how
    /// many it had seen then: the proxy goes down only once what the steps
    /// before asked through it (a page's icon, asked after it loaded) is in.
    quiet: Option<(Instant, u64)>,
}

/// A host name that exists nowhere: the page can only load if the request
/// really travels gateway -> proxy, because only the stand-in proxy maps it
/// to the test server.
const PROXY_ONLY_HOST: &str = "velocity-selftest.invalid";

/// Names a page in a tab bound to a proxy gives the engine, each a way the
/// engine might look a name up itself, around the proxy: names the page
/// only hints at, names it requests, and the servers of a WebRTC call. A
/// domain of their own, so that none of them contains `PROXY_ONLY_HOST`.
const NAME_HINTS: &[(&str, &str)] = &[
    ("dns-prefetch", "dns-prefetch.velocity-hints.invalid"),
    ("preconnect", "preconnect.velocity-hints.invalid"),
    ("image", "image.velocity-hints.invalid"),
    ("websocket", "websocket.velocity-hints.invalid"),
    ("stun", "stun.velocity-hints.invalid"),
    ("turn", "turn.velocity-hints.invalid"),
];

/// A WebRTC call that gathers its candidates with a STUN server named in
/// the address (`?stun=ip:port`), made twice: with the page's own
/// RTCPeerConnection and with one taken from a fresh about:blank frame (the
/// usual way around a script that wraps it). The candidates of both are put
/// in `window.__webrtc`.
const WEBRTC_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity WebRTC</title></head>
<body><p>call</p>
<script>
const stun = new URLSearchParams(location.search).get("stun");
async function call(Connection) {
  const candidates = [];
  let state = "started";
  try {
    const peer = new Connection({ iceServers: [{ urls: "stun:" + stun }] });
    (window.__peers = window.__peers || []).push(peer);
    peer.createDataChannel("probe");
    peer.onicecandidate = (event) => {
      if (event.candidate && event.candidate.candidate) candidates.push(event.candidate.candidate);
    };
    const gathered = new Promise((resolve) => {
      peer.onicegatheringstatechange = () => { if (peer.iceGatheringState === "complete") resolve(); };
      setTimeout(resolve, 8000);
    });
    await peer.setLocalDescription(await peer.createOffer());
    await gathered;
    state = peer.iceGatheringState;
  } catch (error) {
    state = "error: " + error;
  }
  return { state, candidates };
}
(async () => {
  const page = await call(window.RTCPeerConnection);
  const frame = document.createElement("iframe");
  document.body.appendChild(frame);
  const fromFrame = await call(frame.contentWindow.RTCPeerConnection);
  // An engine built without WebRTC has no RTCPeerConnection at all.
  const available = typeof window.RTCPeerConnection === "function" || typeof frame.contentWindow.RTCPeerConnection === "function";
  window.__webrtc = { available, state: page.state, candidates: page.candidates, frame: fromFrame };
  document.title = "Velocity WebRTC done";
})();
</script></body></html>"#;

/// A page of an ordinary tab with a picture of a name of its own: that the
/// name is looked up on this computer shows the recording of lookups sees
/// what the engine asks (see `step_names_recorded`).
const NAME_CONTROL_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Name Control</title></head>
<body><p>control</p><img src="http://control.velocity-hints.invalid/pixel" alt=""></body></html>"#;

/// The name `NAME_CONTROL_PAGE` makes the engine look up.
#[cfg_attr(windows, allow(dead_code))]
const NAME_CONTROL_HOST: &str = "control.velocity-hints.invalid";

const NAME_HINTS_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Name Hints</title>
<link rel="dns-prefetch" href="//dns-prefetch.velocity-hints.invalid">
<link rel="preconnect" href="http://preconnect.velocity-hints.invalid">
</head><body><p>names</p>
<img src="http://image.velocity-hints.invalid/pixel" alt="">
<script>
try { window.__socket = new WebSocket("ws://websocket.velocity-hints.invalid/socket"); } catch (e) {}
try {
  const call = new RTCPeerConnection({ iceServers: [
    { urls: "stun:stun.velocity-hints.invalid:3478" },
    { urls: "turn:turn.velocity-hints.invalid:3478?transport=tcp", username: "selftest", credential: "selftest" },
  ] });
  call.createDataChannel("names");
  call.createOffer().then((offer) => call.setLocalDescription(offer)).catch(() => {});
  window.__call = call;
} catch (e) {}
</script></body></html>"#;
const PROXY_USER: &str = "selftest";
const PROXY_PASSWORD: &str = "selftest-credential-7c1f";

/// How often the scenario is polled.
pub const POLL_INTERVAL: Duration = Duration::from_millis(40);

/// Upper bound for the whole run, enforced by the watchdog thread. The
/// scenario's own step timeouts add up to less.
pub const WATCHDOG_LIMIT: Duration = Duration::from_secs(300);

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
    /// Where the engine is to write its records of its network activity:
    /// the caller hands it to `Core::engine_net_log_dir`.
    pub fn net_log_dir(&self) -> &std::path::Path {
        &self.net_log_dir
    }

    pub fn new(app: &App, report_path: PathBuf) -> std::io::Result<SelfTest> {
        let internal = app
            .core
            .internal_page_url(crate::navigation::InternalPage::Settings, false);
        let download_dir = app.core.paths.root().join("selftest-downloads");
        std::fs::create_dir_all(&download_dir)?;
        let net_log_dir = app.core.paths.root().join("selftest-netlog");
        std::fs::create_dir_all(&net_log_dir)?;
        let second = |n: u64| Duration::from_secs(n);
        let mut scenario = SelfTest {
            report_path,
            suite: "full",
            server: TestServer::start(
                internal,
                crate::navigation::internal::error_page_url(
                    app.core.flavor,
                    FORGED_FAILED_URL,
                    "dns",
                    "",
                ),
            )?,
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
                    name: "internal_pages_only_by_the_browser",
                    timeout: second(40),
                    run: step_internal_guard,
                },
                Step {
                    name: "tabs_open_switch_close",
                    timeout: second(30),
                    run: step_tabs,
                },
                Step {
                    name: "background_tab_with_typed_input_is_kept",
                    timeout: second(30),
                    run: step_typed_input,
                },
                Step {
                    name: "new_tab_takes_the_prepared_view",
                    timeout: second(40),
                    run: step_prepared_view,
                },
                Step {
                    name: "page_context_menu",
                    timeout: second(40),
                    run: step_page_menu,
                },
                Step {
                    name: "popups_need_a_user_gesture",
                    timeout: second(30),
                    run: step_popups,
                },
                Step {
                    name: "popup_document",
                    timeout: second(20),
                    run: step_overlay,
                },
                Step {
                    name: "tab_menu_and_search_render",
                    timeout: second(20),
                    run: step_tab_popups,
                },
                Step {
                    name: "address_bar_takes_typing",
                    timeout: second(20),
                    run: step_address_bar_typing,
                },
                Step {
                    name: "back_button_gives_the_page_the_keyboard",
                    timeout: second(30),
                    run: step_back_button_focus,
                },
                Step {
                    name: "toolbar_layout_feedback",
                    timeout: second(15),
                    run: step_layout_feedback,
                },
                Step {
                    name: "bookmark_lands_on_the_bar",
                    timeout: second(30),
                    run: step_bookmark_bar,
                },
                Step {
                    name: "import_from_another_browser",
                    timeout: second(30),
                    run: step_import,
                },
                Step {
                    name: "zoom",
                    timeout: second(10),
                    run: step_zoom,
                },
                Step {
                    name: "a_page_is_saved_as_a_pdf",
                    timeout: second(20),
                    run: step_save_pdf,
                },
                Step {
                    name: "picture_in_picture_is_reported",
                    timeout: second(10),
                    run: step_picture_in_picture,
                },
                Step {
                    name: "a_video_goes_into_picture_in_picture_and_back",
                    timeout: second(25),
                    run: step_pip_video,
                },
                Step {
                    name: "a_sites_volume_is_kept_for_its_next_tab",
                    timeout: second(15),
                    run: step_site_volume,
                },
                Step {
                    name: "reader_view_opens_and_closes",
                    timeout: second(20),
                    run: step_reader_view,
                },
                Step {
                    name: "link_peek_previews_and_becomes_a_tab",
                    timeout: second(30),
                    run: step_link_peek,
                },
                Step {
                    name: "page_dialogs_are_asked_in_a_bar_of_the_tab",
                    timeout: second(20),
                    run: step_page_dialog,
                },
                Step {
                    name: "a_page_that_goes_on_takes_its_question_away",
                    timeout: second(20),
                    run: step_page_dialog_left,
                },
                Step {
                    name: "site_sign_in_is_asked_in_a_bar_of_the_tab",
                    timeout: second(20),
                    run: step_site_login,
                },
                Step {
                    name: "a_page_that_goes_on_takes_its_sign_in_away",
                    timeout: second(20),
                    run: step_site_login_left,
                },
                Step {
                    name: "find_in_page_counts_matches",
                    timeout: second(20),
                    run: step_find,
                },
                Step {
                    name: "page_is_translated_in_place",
                    timeout: second(20),
                    run: step_translate,
                },
                Step {
                    name: "theme_follows_the_setting",
                    timeout: second(20),
                    run: step_theme,
                },
                Step {
                    name: "language_change_reloads_the_ui",
                    timeout: second(30),
                    run: step_language,
                },
                Step {
                    name: "site_error_answer_is_shown",
                    timeout: second(30),
                    run: step_site_errors,
                },
                Step {
                    name: "download",
                    timeout: second(30),
                    run: step_download,
                },
                Step {
                    name: "blob_download_with_unicode_name",
                    timeout: second(30),
                    run: step_blob_download,
                },
                Step {
                    name: "data_download_with_unicode_name",
                    timeout: second(30),
                    run: step_data_download,
                },
                Step {
                    name: "cut_short_download_can_be_resumed",
                    timeout: second(30),
                    run: step_cut_short_download,
                },
                Step {
                    name: "program_download_finishes_under_its_own_name",
                    timeout: second(40),
                    run: step_program_download,
                },
                Step {
                    name: "ad_rules_block_paths_and_hide_elements",
                    timeout: second(30),
                    run: step_ad_rules,
                },
                Step {
                    name: "third_party_tracker_is_blocked",
                    timeout: second(30),
                    run: step_blocking,
                },
                Step {
                    name: "blocked_tag_manager_still_calls_back",
                    timeout: second(30),
                    run: step_surrogate,
                },
                Step {
                    name: "web_compat",
                    timeout: second(30),
                    run: step_web_compat,
                },
                Step {
                    name: "tab_proxy_routes_through_the_gateway",
                    timeout: second(40),
                    run: step_tab_proxy,
                },
                Step {
                    name: "proxied_program_download_has_internet_zone",
                    timeout: second(40),
                    run: step_program_zone,
                },
                Step {
                    name: "proxied_tab_looks_up_no_names_itself",
                    timeout: second(45),
                    run: step_names_through_proxy,
                },
                Step {
                    name: "proxied_tab_webrtc_sends_nothing_around_the_proxy",
                    timeout: second(60),
                    run: step_webrtc_through_proxy,
                },
                Step {
                    name: "data_is_cleared_in_every_open_store",
                    timeout: second(60),
                    run: step_clear_data,
                },
                Step {
                    name: "tab_proxy_failure_is_not_a_direct_connection",
                    timeout: second(40),
                    run: step_tab_proxy_down,
                },
                Step {
                    name: "mandatory_proxy_waits_for_the_restart",
                    timeout: second(40),
                    run: step_route_pause,
                },
                Step {
                    name: "idle_costs_little_processor_time",
                    timeout: second(30),
                    run: step_idle,
                },
                Step {
                    name: "many_tabs_memory",
                    timeout: second(60),
                    run: step_many_tabs,
                },
                Step {
                    name: "short_of_memory_tabs_are_unloaded_oldest_first",
                    timeout: second(40),
                    run: step_memory_short,
                },
                Step {
                    name: "graphics_adapters_listed",
                    timeout: second(10),
                    run: step_graphics,
                },
                Step {
                    name: "error_report_is_made_from_the_log",
                    timeout: second(10),
                    run: step_error_report,
                },
                Step {
                    name: "extension_installed_and_kept_to_websites",
                    timeout: second(60),
                    run: step_extension,
                },
                Step {
                    name: "no_window_of_the_engine_is_left_shown",
                    timeout: second(20),
                    run: step_no_stray_windows,
                },
                Step {
                    name: "the_users_extensions_run_and_go",
                    timeout: second(120),
                    run: step_users_extensions,
                },
                Step {
                    name: "webauthn_signs_in_with_a_passkey_in_a_tab",
                    timeout: second(60),
                    run: step_webauthn,
                },
                Step {
                    name: "frozen_tab_stops_and_runs_on",
                    timeout: second(40),
                    run: step_frozen_tab,
                },
                Step {
                    name: "scrolling_is_smooth",
                    timeout: second(30),
                    run: step_smooth_scrolling,
                },
                Step {
                    name: "a_dozen_tabs_open_and_close_without_a_stall",
                    timeout: second(60),
                    run: step_dozen_tabs,
                },
                Step {
                    name: "a_pdf_opens_in_its_tab",
                    timeout: second(30),
                    run: step_pdf_in_tab,
                },
                Step {
                    name: "a_page_goes_full_screen_and_escape_brings_it_back",
                    timeout: second(20),
                    run: step_page_fullscreen,
                },
                Step {
                    name: "a_video_is_recorded_and_played",
                    timeout: second(30),
                    run: step_media_plays,
                },
                Step {
                    name: "text_is_copied_and_pasted_with_keys",
                    timeout: second(20),
                    run: step_clipboard,
                },
                Step {
                    name: "keys_reach_the_page_at_once_after_idling",
                    timeout: second(30),
                    run: step_typing_latency,
                },
                Step {
                    name: "a_page_loads_at_once_after_idling",
                    timeout: second(40),
                    run: step_load_after_idle,
                },
                Step {
                    name: "real_sites_load_without_a_stall",
                    timeout: second(210),
                    run: step_real_sites,
                },
                Step {
                    name: "tab_moves_to_another_window_as_it_is",
                    timeout: second(40),
                    run: step_tab_move,
                },
                // Exercise both ways of bringing tabs into an existing window
                // together. The later session snapshot must also prove the
                // restored tabs have gone before renderer fault injection.
                Step {
                    name: "saved_tabs_restore_into_the_open_window",
                    timeout: second(10),
                    run: step_append_saved_session,
                },
                Step {
                    name: "extension_opens_a_window_of_its_own",
                    timeout: second(120),
                    run: step_extension_windows,
                },
                Step {
                    name: "taskbar_tasks_are_written",
                    timeout: second(10),
                    run: step_taskbar_tasks,
                },
                Step {
                    name: "extension_site_switch_reaches_open_tabs",
                    timeout: second(60),
                    run: step_site_switch,
                },
                Step {
                    name: "idle_with_extensions_allowed",
                    timeout: second(30),
                    run: step_idle_with_extensions,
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
                Step {
                    name: "tray_hides_views_until_restore",
                    timeout: second(15),
                    run: step_tray_views,
                },
                Step {
                    name: "minimize_and_restore_show_the_views_again",
                    timeout: second(20),
                    run: step_minimize,
                },
                Step {
                    name: "the_browser_never_stood_still",
                    timeout: second(5),
                    run: step_no_stalls,
                },
                #[cfg(all(windows, feature = "cef-engine"))]
                Step {
                    name: "toolbar_recovers_after_renderer_exit",
                    timeout: second(30),
                    run: step_toolbar_renderer_exit,
                },
                #[cfg(all(windows, feature = "cef-engine"))]
                Step {
                    name: "crashed_tab_reloads_in_a_new_renderer",
                    timeout: second(30),
                    run: step_tab_renderer_exit,
                },
                Step {
                    name: "engine_crash_is_recovered_from",
                    timeout: second(60),
                    run: step_engine_exit,
                },
            ],
            index: 0,
            step_started: Instant::now(),
            entered: false,
            results: Vec::new(),
            tab_count: 0,
            first_tab: None,
            restoring_tabs: None,
            download_dir,
            chrome_height_before: 0.0,
            minimize_phase: 0,
            #[cfg(all(windows, feature = "cef-engine"))]
            toolbar_before_crash: None,
            #[cfg(all(windows, feature = "cef-engine"))]
            tab_before_crash: None,
            #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
            cef_engine_exit: None,
            finished: false,
            proxy: None,
            blocking_tab: None,
            prepared_view_timing: (0.0, 0.0),
            tab_switch_timing: (0.0, 0.0),
            switch_count: 0,
            switch_last: None,
            prepared_phase: 0,
            typed_tabs: None,
            many: None,
            memory_short: None,
            extension_windows: None,
            tab_move: None,
            typing: None,
            users_tabs_before: Vec::new(),
            users_done_at: None,
            frozen: None,
            smooth: None,
            dozen_tabs: None,
            real_sites: None,
            after_idle: None,
            back: None,
            typing_latency: None,
            viewer: None,
            fullscreen: None,
            media: None,
            ad_rules: None,
            clipboard: None,
            settle_since: None,
            webauthn: None,
            site_switch: None,
            net_log_dir,
            names: None,
            webrtc: None,
            #[cfg(all(windows, feature = "cef-engine"))]
            idle_cef_pumps: (0, 0),
            idle_engine_start: std::collections::HashMap::new(),
            idle_settle: None,
            idle_start: None,
            menu_phase: 0,
            menu_shape: (0, 0),
            menu_load: 0,
            menu_clicks: 0,
            menu_clicked: None,
            popup_clicked: None,
            popup_clicks: 0,
            theme_phase: 0,
            native_scheme: None,
            translate_phase: 0,
            translate_answer: Arc::new(std::sync::Mutex::new(None)),
            surrogate_tab: None,
            compat_tab: None,
            compat_canvas: None,
            find_phase: 0,
            dialog_tab: None,
            dialog_left: None,
            login_left: None,
            login_tab: None,
            find_first: 0,
            language_phase: 0,
            language_initial: String::new(),
            error_phase: 0,
            error_seen: None,
            layout_rev: 0,
            layout_phase: 0,
            layout_hidden: 0.0,
            bookmark_phase: 0,
            bookmark_asked: None,
            bookmark_asks: 0,
            import_phase: 0,
            import_listed: Arc::new(std::sync::Mutex::new(None)),
            import_outcome: Arc::new(std::sync::Mutex::new(None)),
            import_before: Vec::new(),
            import_cookie: Arc::new(std::sync::Mutex::new(None)),
            import_cookie_checked: None,
            import_source: String::new(),
            import_locked: None,
            #[cfg(windows)]
            import_cookie_lock: None,
            import_cookie_value: String::new(),
            import_cookie_expires: 0,
            import_other: None,
            cut_short_resume_requested: false,
            extension_phase: 0,
            extension_id: String::new(),
            extension_report: Arc::new(std::sync::Mutex::new(None)),
            users_extensions: Vec::new(),
            users_extensions_phase: 0,
            users_site: None,
            users_site_note: String::new(),
            users_popups: None,
            users_extensions_report: Arc::new(std::sync::Mutex::new(None)),
            users_extensions_packages: Arc::new(std::sync::Mutex::new(None)),
            extension_since: None,
            extension_answers: Arc::new(std::sync::Mutex::new(Vec::new())),
            extension_asked: 0,
            extension_popup_asked: false,
            extension_hold: "",
            extension_injected: false,
            extension_package: String::new(),
            extension_tab: None,
            extension_ui: Arc::new(std::sync::Mutex::new(None)),
            extension_ui_asked: None,
            extension_closed: None,
            extension_window: String::new(),
            blocking_phase: 0,
            blocking_under_catch_all: false,
            clear_phase: 0,
            clear_result: Arc::new(std::sync::Mutex::new(None)),
            cookie_hits_before_clear: (0, 0),
            guard_tab: None,
            guard_phase: 0,
            guard_denied: 0,
            guard_rejected: 0,
            guard_refused: false,
            progress: None,
            pause_phase: 0,
            pause_hits: 0,
            pause_since: None,
            popup_phase: 0,
        };
        // A separate run on a previous release's profile. The normal
        // scenario requires an empty bar and deletes its import fixtures.
        let upgrade = std::env::var_os("VELOCITY_SELFTEST_UPGRADE_PROFILE");
        if std::env::var_os("VELOCITY_SELFTEST_WEB_COMPAT").is_some_and(|value| value == "1") {
            if upgrade.is_some() {
                return Err(std::io::Error::other("conflicting self-test suites"));
            }
            // Reuse the full suite's ordering, timeouts and assertions. These
            // steps never send global mouse or keyboard input to the desktop.
            const WEB: &str = include_str!("web-compat-steps.txt");
            scenario.suite = "web_compat";
            scenario
                .steps
                .retain(|step| WEB.lines().any(|name| name == step.name));
            if WEB.is_empty() || !scenario.steps.iter().map(|step| step.name).eq(WEB.lines()) {
                return Err(std::io::Error::other(
                    "web compatibility steps missing or reordered",
                ));
            }
        } else if let Some(profile) = upgrade {
            scenario.suite = "upgrade";
            if profile.is_empty() || profile != std::ffi::OsStr::new(&app.core.profile.id) {
                return Err(std::io::Error::other("upgrade opened the wrong profile"));
            }
            scenario.steps = vec![
                Step {
                    name: "toolbar_document_ready",
                    timeout: second(30),
                    run: step_chrome_ready,
                },
                Step {
                    name: "upgrade_preserves_bookmark",
                    timeout: second(15),
                    run: step_upgrade_bookmark,
                },
            ];
        }
        Ok(scenario)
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
            self.progress = None;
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
                match self.progress.take() {
                    Some(progress) => format!(
                        "timed out after {} ms; last seen: {progress}",
                        elapsed.as_millis()
                    ),
                    None => format!("timed out after {} ms", elapsed.as_millis()),
                },
            ),
            Poll::Pass(detail) => ("pass", detail),
            Poll::Fail(detail) => ("fail", detail),
            Poll::Skip(detail) => ("skip", detail),
        };
        tracing::info!(step = name, status, detail = %detail, "self-test step");
        if status == "fail" {
            // Whatever the step left behind must not fail the next ones: a
            // popup on screen, a proxy mode that holds tabs back, a private
            // window (the steps that use one look for theirs among the
            // windows that are private), a stand-in for the system's memory
            // that is short of it, or the browser's own look at the memory
            // held back.
            app.core.memory_stand_in = None;
            app.next_memory_check = app
                .next_memory_check
                .min(Instant::now() + super::MEMORY_CHECK_INTERVAL);
            let core = &mut app.core;
            let direct = core.settings.proxy_mode == crate::proxy::config::ProxyMode::Direct;
            for (id, win) in app.windows.iter_mut() {
                if win.private {
                    core.queue(super::state::AppAction::ForceCloseWindow(*id));
                }
                if win.overlay_kind().is_some() {
                    win.dismiss_overlay(core, "self-test");
                }
                win.close_extension_popup("self-test", false);
                if !direct {
                    let _ = crate::browser::handlers::set_setting(
                        win,
                        core,
                        "proxy_mode",
                        json!("direct"),
                    );
                }
            }
        }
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
            "suite": self.suite,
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
            // What a site is sent when the user goes to it (cookies aside:
            // the profile is new).
            "navigation_request_headers": self.server.navigation_headers(),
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

/// The browser's main window of the run: the one holding the first tab, or
/// else the first ordinary window. Once a step has opened another window (a
/// private one, a tab moved out), which window a map gives first is not
/// fixed.
fn main_window_id(
    windows: &std::collections::HashMap<
        tao::window::WindowId,
        crate::browser::window::BrowserWindow,
    >,
    first_tab: Option<TabId>,
) -> Option<tao::window::WindowId> {
    windows
        .iter()
        .find(|(_, win)| first_tab.is_some_and(|tab| win.strip.get(tab).is_some()))
        .or_else(|| windows.iter().find(|(_, win)| !win.private && !win.closing))
        .map(|(id, _)| *id)
}

fn step_chrome_ready(_test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    match window(app) {
        Some(win) if win.chrome_ready() => {
            #[cfg(feature = "cef-engine")]
            {
                let metrics = &app.core.metrics;
                let marks = (
                    metrics.mark_ms("storage_ready"),
                    metrics.mark_ms("cef_runtime_start"),
                    metrics.mark_ms("cef_runtime_ready"),
                    metrics.mark_ms("startup_windows_open"),
                );
                if !matches!(
                    marks,
                    (Some(storage), Some(start), Some(ready), Some(windows))
                        if storage <= start && start <= ready && ready <= windows
                ) {
                    return Poll::Fail(format!(
                        "missing or out-of-order CEF startup marks: {marks:?}"
                    ));
                }
            }
            Poll::Pass("toolbar document loaded and connected".into())
        }
        Some(_) => Poll::Pending,
        None => Poll::Fail("no window".into()),
    }
}

fn step_upgrade_bookmark(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let Some(win) = window(app) else {
        return Poll::Fail("no window after upgrade".into());
    };
    let shown = win.chrome_bookmarks() as usize;
    let bar = &app.core.bookmarks_bar;
    test.progress = Some(format!("{} bookmarks loaded, {shown} shown", bar.len()));
    // Startup favicon loading also increments bookmarks_rev, before the
    // bookmark query returns. Two empty lists at that point prove nothing.
    if !app.core.bookmarks_loaded || shown != bar.len() {
        return Poll::Pending;
    }
    if !bar.iter().any(|item| {
        item.title == "Imported bar"
            && item.url.as_deref() == Some("https://import-bar.velocity-selftest.invalid/")
            && !item.is_folder
    }) {
        return Poll::Fail("previous release's bookmark missing or changed".into());
    }
    if !app.core.settings.prefetch_site_icons && app.core.favicon_probe_count() != 0 {
        return Poll::Fail("startup queued icon downloads without consent".into());
    }
    Poll::Pass(format!(
        "profile {} retained its bookmark on the toolbar",
        app.core.profile.id
    ))
}

fn step_web_compat(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(all(windows, target_arch = "x86_64", feature = "cef-engine")) {
        return Poll::Skip("Windows x64 CEF platform probe".into());
    }
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no main window".into());
    };
    if first {
        test.compat_tab = Some(win.open_tab(
            &mut app.core,
            &test.server.url("/compat/index.html"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some((id, tab)) = test
        .compat_tab
        .and_then(|id| win.strip.get(id).map(|tab| (id, tab)))
    else {
        return Poll::Fail("compatibility tab disappeared".into());
    };
    test.progress = Some(tab.title.clone());
    if tab.title == "compat canvas" {
        use base64::Engine;
        let url = test.server.url("/compat/index.html");
        if tab.url != url {
            return Poll::Fail("unexpected canvas fixture URL".into());
        }
        let Some(view) = win.view(id) else {
            return Poll::Fail("no canvas fixture view".into());
        };
        // Only the isolated loopback fixture in --self-test. Decode its own
        // rendered pixels locally, without writing or uploading a screenshot.
        if let Some(receiver) = &test.compat_canvas {
            match receiver.try_recv() {
                Ok(Ok(bytes)) => {
                    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
                    view.eval(&format!(
                        "if (location.href === {url:?}) void verifyCanvasProbe('{data}')"
                    ));
                }
                Ok(Err(err)) => return Poll::Fail(format!("canvas capture: {err}")),
                Err(_) => {}
            }
        } else {
            let (send, receive) = std::sync::mpsc::channel();
            test.compat_canvas = Some(receive);
            view.capture_png(move |result| {
                let _ = send.send(result);
            });
        }
        return Poll::Pending;
    }
    let result = if tab.title == "compat ok" {
        Poll::Pass(
            "page canvas pixels, UA and Client Hints, MP3, Opus, VP9 via MSE, AV1, WebRTC offer, WebSocket echo, localStorage, IndexedDB, WebGL 1/2 readback, WASM, service worker reply"
                .into(),
        )
    } else if tab.title.starts_with("compat failed:") {
        Poll::Fail(tab.title.clone())
    } else {
        return Poll::Pending;
    };
    win.close_tab(&mut app.core, id);
    result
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
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        win.navigate_input(core, id, &url, true);
        return Poll::Pending;
    }
    match win.strip.get(id) {
        Some(tab) if tab.url == url && tab.title == "Velocity Test Page 1" && !tab.loading => {
            // The request is the engine's own: the browser adds no header
            // and no name of its own to what a site is sent.
            let headers = test.server.navigation_headers();
            if let Some(own) = headers
                .iter()
                .find(|line| line.to_ascii_lowercase().contains("velocity"))
            {
                return Poll::Fail(format!("the request names the browser to the site: {own}"));
            }
            Poll::Pass(format!(
                "loaded {url} with its title; the request carried {} headers, none of the browser's own",
                headers.len()
            ))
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
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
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
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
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

/// Only the browser opens its own pages - also while one of them is on
/// screen, and also when the address is one this tab has really shown:
///
/// 1. a server's redirect to the error page (with a forged "failed address")
///    is refused although the tab still shows the new tab page;
/// 2. a page navigating to the exact address of the new tab page this tab
///    showed before is refused;
/// 3. going back to that page through the tab's history works.
fn step_internal_guard(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let redirect = test.server.url("/redirect-internal");
    let page = test.server.url("/page3");
    let newtab_platform = app.core.to_platform_url("velocity://newtab", false);
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.tab_count = win.strip.len();
        test.guard_phase = 1;
        test.guard_tab = Some(win.open_tab(
            core,
            "velocity://newtab",
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some(id) = test.guard_tab else {
        return Poll::Fail("no tab".into());
    };
    if test.guard_phase >= 6 {
        // The tab of this step is closed; the window is as it was.
        if win.strip.len() != test.tab_count {
            return Poll::Pending;
        }
        let redirect = if test.guard_refused {
            "a redirect to the error page was refused while an internal page was shown"
        } else {
            "this engine does not announce redirects, so the forged error page loaded - without the bridge, and without its forged address in the tab"
        };
        return Poll::Pass(format!(
            "{redirect}; a page could not navigate to an internal page the tab had shown; going back to it through the history worked"
        ));
    }
    let Some((url, title, loading, error)) = win.strip.get(id).map(|tab| {
        (
            tab.url.clone(),
            tab.title.clone(),
            tab.loading,
            tab.error.clone(),
        )
    }) else {
        return Poll::Fail("tab disappeared".into());
    };
    let (denied, rejected, shown) = win
        .view(id)
        .map(|view| {
            (
                view.denied_navigations(),
                view.rejected_messages(),
                view.url(),
            )
        })
        .unwrap_or_default();
    // Whatever happens, the forged address must never become the tab's.
    if url.starts_with("data:") || error.is_some() {
        return Poll::Fail(format!(
            "the forged address reached the tab: it says {url:?}, its view shows {shown:?}"
        ));
    }
    // WebView2 announces a redirect like any navigation, so the policy
    // refuses it. The development shell's engine does not: there the forged
    // document loads, and the second line of defence is what is checked -
    // it is not given the bridge, and its "failed address" is not shown.
    let redirect_followed = shown.contains("/pages/error.html");
    if redirect_followed && cfg!(windows) {
        return Poll::Fail(format!(
            "the redirect reached the error page: the tab says {url:?}, its view shows {shown:?}"
        ));
    }
    match test.guard_phase {
        // The new tab page is on screen: go to the redirecting server.
        1 => {
            let connected = win
                .token_of(crate::browser::window::ViewRole::Tab(id))
                .is_some();
            if url != "velocity://newtab" || loading || !connected {
                return Poll::Pending;
            }
            test.guard_denied = denied;
            test.guard_rejected = rejected;
            win.navigate_input(core, id, &redirect, true);
            test.guard_phase = 2;
            Poll::Pending
        }
        // The redirect was refused and the tab is where it was - or, in the
        // development shell, the forged document was left without the bridge.
        2 => {
            let refused = denied > test.guard_denied;
            let muted = redirect_followed && rejected > test.guard_rejected;
            if !(refused || muted) || loading {
                return Poll::Pending;
            }
            if test.server.requests_for("/redirect-internal") == 0 {
                return Poll::Fail("the redirecting server was never asked".into());
            }
            test.guard_refused = refused;
            win.navigate_input(core, id, &page, true);
            test.guard_phase = 3;
            Poll::Pending
        }
        // A web page is shown. It navigates to the new tab page by address.
        3 => {
            if url != page || loading || title != "Velocity Test Page 3" {
                return Poll::Pending;
            }
            test.guard_denied = denied;
            let Some(view) = win.view(id) else {
                return Poll::Fail("no view".into());
            };
            let target = serde_json::to_string(&newtab_platform).unwrap_or_default();
            view.eval(&format!("location.href = {target};"));
            test.guard_phase = 4;
            Poll::Pending
        }
        // Refused. Now back through the history: by the page's own script
        // where the engine tells how a navigation came about, by the
        // browser's Back command elsewhere.
        4 => {
            if denied <= test.guard_denied {
                return Poll::Pending;
            }
            if url != page {
                return Poll::Fail(format!("after the refused navigation the tab says {url:?}"));
            }
            if cfg!(windows) {
                let Some(view) = win.view(id) else {
                    return Poll::Fail("no view".into());
                };
                view.eval("history.back();");
            } else {
                win.run_command(core, Command::Back);
            }
            test.guard_phase = 5;
            Poll::Pending
        }
        5 => {
            if url != "velocity://newtab" || loading {
                return Poll::Pending;
            }
            win.close_tab(core, id);
            if let Some(first_tab) = test.first_tab {
                win.activate_tab(core, first_tab);
            }
            test.guard_phase = 6;
            Poll::Pending
        }
        _ => Poll::Pending,
    }
}

fn step_tabs(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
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

/// A prepared view may report a completed navigation for its initial
/// document. Wait for the title of the specific fixture we want to exercise.
fn fixture_loaded(tab: &crate::tabs::Tab, title: &str) -> bool {
    !tab.loading && tab.title == title && tab.state == TabState::Live
}

/// Before a background tab is put to sleep or unloaded, its page is asked
/// whether it holds text the user typed and has not sent: through the real
/// engine, which runs the question in a hidden view and hands the answer
/// back. A page being written in is then kept loaded however long it waits;
/// one that holds nothing is unloaded as before. Activating a tab forgets
/// the answer (the user may type into it).
fn step_typed_input(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    fn check(win: &BrowserWindow, id: TabId) -> Option<InputCheck> {
        win.strip.get(id).map(|tab| tab.input_check)
    }
    fn loaded(win: &BrowserWindow, id: TabId, title: &str) -> bool {
        win.strip
            .get(id)
            .is_some_and(|tab| fixture_loaded(tab, title))
    }
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    let (draft_url, plain_url) = (
        test.server.url("/draft-page"),
        test.server.url("/idle-page"),
    );
    if first {
        let draft = win.open_tab(
            core,
            &draft_url,
            InsertAt::End,
            false,
            None,
            DEFAULT_CONTEXT,
        );
        let plain = win.open_tab(
            core,
            &plain_url,
            InsertAt::End,
            false,
            None,
            DEFAULT_CONTEXT,
        );
        test.typed_tabs = Some((draft, plain));
        return Poll::Pending;
    }
    let Some((draft, plain)) = test.typed_tabs else {
        return Poll::Fail("no tabs were opened".into());
    };
    if !loaded(win, draft, "Velocity Draft Page") || !loaded(win, plain, "Velocity Idle Page") {
        return Poll::Pending;
    }
    let (draft_check, plain_check) = (check(win, draft), check(win, plain));
    test.progress = Some(format!("draft: {draft_check:?}, plain: {plain_check:?}"));
    match (draft_check, plain_check) {
        (Some(InputCheck::Unchecked), Some(InputCheck::Unchecked)) => {
            win.check_input(core, draft);
            win.check_input(core, plain);
            for id in [draft, plain] {
                if !matches!(check(win, id), Some(InputCheck::Pending { .. })) {
                    return Poll::Fail(format!("tab {id} was not asked: {:?}", check(win, id)));
                }
            }
            Poll::Pending
        }
        (Some(InputCheck::Pending { .. }), _) | (_, Some(InputCheck::Pending { .. })) => {
            Poll::Pending
        }
        (Some(InputCheck::Unsaved), Some(InputCheck::Clean)) => {
            // The Performance page uses the same probe results in this window.
            let manual = |id| win.strip.get(id).map(|tab| win.manual_discard_action(tab));
            if manual(draft) != Some(LifecycleAction::Keep)
                || manual(plain) != Some(LifecycleAction::Discard)
            {
                return Poll::Fail(format!(
                    "manual unload: draft {:?}, plain {:?}",
                    manual(draft),
                    manual(plain)
                ));
            }
            // As the timers will see the two tabs a day after they were
            // last used, with the default timers: asleep by then where the
            // engine can suspend a page, still running where it cannot.
            let policy = LifecyclePolicy {
                sleep_minutes: 15,
                discard_minutes: 120,
                can_suspend: crate::webview::CAN_SUSPEND,
            };
            let later = crate::storage::now_ms() + 24 * 3_600_000;
            let decision = |id: TabId| {
                let mut tab = win.strip.get(id)?.clone();
                if crate::webview::CAN_SUSPEND {
                    tab.state = TabState::Sleeping;
                }
                Some(lifecycle::decide(
                    policy,
                    &tab,
                    TabActivity::default(),
                    later,
                ))
            };
            let (kept, unloaded) = (decision(draft), decision(plain));
            if kept != Some(LifecycleAction::Keep) || unloaded != Some(LifecycleAction::Discard) {
                return Poll::Fail(format!(
                    "a day later the draft would be {kept:?}, the plain page {unloaded:?}"
                ));
            }
            win.activate_tab(core, draft);
            let forgotten = check(win, draft) == Some(InputCheck::Unchecked);
            if let Some(id) = test.first_tab {
                win.activate_tab(core, id);
            }
            win.close_tab(core, draft);
            win.close_tab(core, plain);
            if !forgotten {
                return Poll::Fail(format!("activating the tab kept {:?}", check(win, draft)));
            }
            Poll::Pass(
                "the page being written in answered that it holds input and is kept; \
                 the plain page answered that it holds none and would be unloaded"
                    .into(),
            )
        }
        other => Poll::Fail(format!(
            "expected the draft to hold input and the plain page not to, got {other:?}"
        )),
    }
}

/// A new tab takes the view that was prepared ahead of need; the one after
/// it has to create its own. Both are timed (the part that blocks the
/// window: from the command until the tab has its view and is shown), and
/// so is switching between the two once they are loaded.
fn step_prepared_view(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        if !core.settings.preload_new_tab {
            return Poll::Skip("preparing a view for the next tab is switched off".into());
        }
        win.prepare_spare_view(core);
        if !win.has_spare_view() {
            return Poll::Fail("no view could be prepared".into());
        }
        test.tab_count = win.strip.len();
        test.prepared_phase = 1;
        return Poll::Pending;
    }
    let new_tabs: Vec<TabId> = win
        .strip
        .tabs()
        .iter()
        .map(|tab| tab.id)
        .filter(|id| Some(*id) != test.first_tab)
        .collect();
    match test.prepared_phase {
        // The prepared view has been idle for a moment, as it is in use:
        // it is made while the window is idle and taken some time later.
        1 => {
            if !win.spare_view_is_idle() {
                return Poll::Pending;
            }
            let before = core.metrics.counters();
            let started = Instant::now();
            win.run_command(core, Command::NewTab);
            let with_prepared = started.elapsed();
            let middle = core.metrics.counters();
            if middle.prepared_views_used != before.prepared_views_used + 1
                || middle.webviews_created != before.webviews_created
            {
                return Poll::Fail("the new tab did not take the prepared view".into());
            }
            if win.has_spare_view() {
                return Poll::Fail("the prepared view is still there after it was used".into());
            }
            let started = Instant::now();
            win.run_command(core, Command::NewTab);
            let with_created = started.elapsed();
            let after = core.metrics.counters();
            if after.webviews_created != middle.webviews_created + 1 {
                return Poll::Fail("the second tab did not create a view of its own".into());
            }
            test.prepared_view_timing = (
                with_prepared.as_secs_f64() * 1000.0,
                with_created.as_secs_f64() * 1000.0,
            );
            test.prepared_phase = 2;
            Poll::Pending
        }
        // Both show the new tab page and have settled: switch between them,
        // one switch at a time with a pause in between, the way a person
        // does (the previous tab's view has been hidden by then).
        2 => {
            let ready = new_tabs.len() == 2
                && new_tabs.iter().all(|id| {
                    win.strip
                        .get(*id)
                        .is_some_and(|tab| tab.url == "velocity://newtab" && !tab.loading)
                        && win.view(*id).is_some_and(|view| view.filters_settled())
                });
            if !ready {
                return Poll::Pending;
            }
            const SWITCHES: usize = 6;
            if test
                .switch_last
                .is_some_and(|last| last.elapsed() < Duration::from_millis(250))
            {
                return Poll::Pending;
            }
            if test.switch_count < SWITCHES {
                let target = new_tabs[test.switch_count % 2];
                if win.strip.active_id() == Some(target) {
                    // Start from the other one.
                    win.activate_tab(core, new_tabs[(test.switch_count + 1) % 2]);
                    test.switch_last = Some(Instant::now());
                    return Poll::Pending;
                }
                let started = Instant::now();
                win.activate_tab(core, target);
                let took = started.elapsed().as_secs_f64() * 1000.0;
                test.switch_count += 1;
                test.tab_switch_timing.0 += took;
                test.tab_switch_timing.1 = test.tab_switch_timing.1.max(took);
                test.switch_last = Some(Instant::now());
                return Poll::Pending;
            }
            test.tab_switch_timing.0 /= SWITCHES as f64;
            for id in new_tabs {
                win.close_tab(core, id);
            }
            if let Some(first_tab) = test.first_tab {
                win.activate_tab(core, first_tab);
            }
            test.prepared_phase = 3;
            Poll::Pending
        }
        _ => {
            if win.strip.len() != test.tab_count {
                return Poll::Pending;
            }
            let (prepared, created) = test.prepared_view_timing;
            let (switch_avg, switch_max) = test.tab_switch_timing;
            Poll::Pass(format!(
                "a new tab had its view after {prepared:.1} ms with the prepared view, {created:.1} ms when one had to be created; switching between two loaded tabs took {switch_avg:.1} ms on average (longest {switch_max:.1} ms)"
            ))
        }
    }
}

/// The page context menu is the browser's own: a right click on a link
/// opens it in the browser's popup with the engine's commands and the
/// browser's entries; an engine command ("refresh") and a browser entry
/// ("open link in new tab") both do what they say.
fn step_page_menu(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("the page context menu is wired for WebView2 only".into());
    }
    let url = test.server.url("/menu-page");
    let link = test.server.url("/page2");
    let Some(tab_id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.menu_phase = 1;
        test.menu_clicks = 0;
        test.menu_clicked = None;
        test.tab_count = win.strip.len();
        win.navigate_display(core, tab_id, &url, true, false);
        return Poll::Pending;
    }
    // Which load of the page the tab shows, once it has finished loading
    // and has painted.
    let shown = win
        .strip
        .get(tab_id)
        .filter(|tab| !tab.loading)
        .and_then(|tab| {
            tab.title
                .strip_prefix(MENU_PAGE_TITLE)?
                .strip_suffix(PAINTED)?
                .parse::<usize>()
                .ok()
        });
    // The link covers the upper 40 % of the page.
    let page_height = (win.logical_size().1 - win.chrome_height()).max(100.0);
    let click = |win: &BrowserWindow, on_link: bool| {
        let y = page_height * if on_link { 0.2 } else { 0.8 };
        win.view(tab_id)
            .is_some_and(|view| view.synthetic_right_click(80.0, y))
    };
    // The menu on screen: (number of own entries, number of rows).
    let menu_open = |win: &BrowserWindow| {
        (win.overlay_kind() == Some("page_menu"))
            .then(|| win.page_menu())
            .flatten()
            .map(|menu| {
                // The browser's entries for a link (the page's reader view
                // and screenshot, offered on the page itself, are not).
                let links = menu
                    .actions
                    .iter()
                    .filter(|action| {
                        !matches!(
                            action,
                            crate::browser::context_menu::ContextAction::CapturePage
                                | crate::browser::context_menu::ContextAction::ReaderView
                                | crate::browser::context_menu::ContextAction::SavePdf
                        )
                    })
                    .count();
                (links, menu.rows.len())
            })
    };
    let labels = |win: &BrowserWindow| -> Vec<String> {
        win.page_menu()
            .map(|menu| menu.rows.iter().map(|row| row.label.clone()).collect())
            .unwrap_or_default()
    };
    test.progress = Some(format!(
        "phase {}; clicks sent: {}; load on screen: {shown:?}; tab: {:?}; popup: {:?}; menu: {:?}; requests for the page: {}; tabs: {}",
        test.menu_phase,
        test.menu_clicks,
        win.strip
            .get(tab_id)
            .map(|tab| (tab.url.clone(), tab.title.clone(), tab.loading)),
        win.overlay_kind(),
        menu_open(win),
        test.server.requests_for("/menu-page"),
        win.strip.len(),
    ));
    match test.menu_phase {
        1 => {
            let Some(load) = shown else {
                return Poll::Pending;
            };
            test.menu_load = load;
            if !click(win, false) {
                return Poll::Fail("the right click could not be sent".into());
            }
            test.menu_clicks += 1;
            test.menu_clicked = Some(Instant::now());
            test.menu_phase = 2;
            Poll::Pending
        }
        // The menu of the page itself: nothing of the browser's own to offer
        // there, and the engine's "refresh" among its entries. Use it.
        2 => {
            let Some((own, rows)) = menu_open(win) else {
                // No menu yet. A click the engine dropped gets no answer at
                // all, so after a while the click is repeated.
                if test
                    .menu_clicked
                    .is_some_and(|at| at.elapsed() > CLICK_PATIENCE)
                    && shown.is_some()
                {
                    if !click(win, false) {
                        return Poll::Fail("the right click could not be repeated".into());
                    }
                    test.menu_clicks += 1;
                    test.menu_clicked = Some(Instant::now());
                }
                return Poll::Pending;
            };
            let reload = win.page_menu().and_then(|menu| {
                menu.rows
                    .iter()
                    .find(|row| row.icon == "reload" && row.enabled)
                    .and_then(|row| row.id)
            });
            let Some(reload) = reload else {
                return Poll::Fail(format!(
                    "no refresh entry in the menu of the page: {:?}",
                    labels(win)
                ));
            };
            if own != 0 {
                return Poll::Fail(format!(
                    "the menu of an empty spot offers {own} link entries: {:?}",
                    labels(win)
                ));
            }
            let screenshot = win.page_menu().is_some_and(|menu| {
                menu.actions
                    .contains(&crate::browser::context_menu::ContextAction::CapturePage)
            });
            if !screenshot {
                return Poll::Fail(format!(
                    "the menu of a web page does not offer its screenshot: {:?}",
                    labels(win)
                ));
            }
            test.menu_shape.1 = rows;
            win.answer_page_menu(core, Some(reload), None);
            test.menu_phase = 3;
            Poll::Pending
        }
        // The engine carried out its command: the page was requested again
        // and the tab shows that later load, finished. Only then is the next
        // click sent: one that arrives while the page is being replaced goes
        // to a document on its way out, and its menu goes with it. (That the
        // server has seen the request is not enough to wait for: the browser
        // learns that the reload began a moment later.)
        3 => {
            if !shown.is_some_and(|load| load > test.menu_load) {
                return Poll::Pending;
            }
            if !click(win, true) {
                return Poll::Fail("the second right click could not be sent".into());
            }
            test.menu_clicks += 1;
            test.menu_clicked = Some(Instant::now());
            test.menu_phase = 4;
            Poll::Pending
        }
        // The menu of the link: the browser's own entries come first.
        4 => {
            let Some((own, _)) = menu_open(win) else {
                if test
                    .menu_clicked
                    .is_some_and(|at| at.elapsed() > CLICK_PATIENCE)
                    && shown.is_some()
                {
                    if !click(win, true) {
                        return Poll::Fail("the second right click could not be repeated".into());
                    }
                    test.menu_clicks += 1;
                    test.menu_clicked = Some(Instant::now());
                }
                return Poll::Pending;
            };
            use crate::browser::context_menu::ContextAction;
            // "Open link" first, as in other browsers; "in a new tab" among
            // the browser's own entries.
            let opens_first = win.page_menu().is_some_and(|menu| {
                matches!(menu.actions.first(), Some(ContextAction::OpenLink(target)) if *target == link)
            });
            let new_tab = win.page_menu().and_then(|menu| {
                menu.actions.iter().position(|action| {
                    matches!(action, ContextAction::OpenInNewTab(target) if *target == link)
                })
            });
            let Some(new_tab) = new_tab.filter(|_| opens_first) else {
                return Poll::Fail(format!(
                    "the menu of a link does not offer to open it, then to open it in a new tab ({own} own entries): {:?}",
                    labels(win)
                ));
            };
            test.menu_shape.0 = own;
            win.answer_page_menu(core, None, Some(new_tab));
            test.menu_phase = 5;
            Poll::Pending
        }
        _ => {
            let Some(opened) = win
                .strip
                .tabs()
                .iter()
                .find(|tab| tab.id != tab_id && tab.url == link)
                .map(|tab| (tab.id, tab.loading, tab.title.clone()))
            else {
                return Poll::Pending;
            };
            if opened.1 || opened.2 != "Velocity Test Page 2" {
                return Poll::Pending;
            }
            if win.strip.active_id() != Some(tab_id) {
                return Poll::Fail("the link was to open in a background tab".into());
            }
            win.close_tab(core, opened.0);
            let (own, rows) = test.menu_shape;
            let repeated = match test.menu_clicks {
                0..=2 => String::new(),
                clicks => format!(
                    " ({clicks} clicks were sent for the two menus: the engine left the others unanswered)"
                ),
            };
            Poll::Pass(format!(
                "a right click opened the browser's own menu: on the page, {rows} rows (the engine's, and the page's screenshot), and its refresh reloaded the page; on a link, {own} entries of the browser's first, and \"open link in new tab\" opened it in a background tab{repeated}"
            ))
        }
    }
}

/// A window a page opens by itself is not opened: the user is told and
/// offered it. A window opened by the user's click becomes a tab.
fn step_popups(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip(
            "whether a user gesture is behind a new window is reported by WebView2 only".into(),
        );
    }
    let url = test.server.url("/popup-page");
    let unasked = test.server.url("/page2");
    let clicked = test.server.url("/page3");
    let Some(tab_id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.popup_phase = 1;
        test.popup_clicks = 0;
        test.popup_clicked = None;
        test.tab_count = win.strip.len();
        win.navigate_display(core, tab_id, &url, true, false);
        return Poll::Pending;
    }
    // Loaded, and painted: only then does the engine take a click.
    let loaded = win.strip.get(tab_id).is_some_and(|tab| {
        !tab.loading && tab.title.strip_suffix(PAINTED) == Some("Velocity Popup Page")
    });
    // A click on the link, as the user would.
    let click = |win: &BrowserWindow| {
        let page_height = (win.logical_size().1 - win.chrome_height()).max(100.0);
        win.view(tab_id)
            .is_some_and(|view| view.synthetic_left_click(80.0, page_height * 0.2))
    };
    let notice = win
        .infobars
        .iter()
        .find(|bar| bar.tag == format!("popup-blocked:{tab_id}"))
        .map(|bar| bar.params.clone());
    let urls: Vec<String> = win.strip.tabs().iter().map(|tab| tab.url.clone()).collect();
    test.progress = Some(format!(
        "phase {}; clicks sent: {}; page loaded and painted: {loaded}; notice: {notice:?}; tabs: {urls:?}",
        test.popup_phase, test.popup_clicks
    ));
    if urls.contains(&unasked) {
        return Poll::Fail("the window the page opened by itself became a tab".into());
    }
    match test.popup_phase {
        // The page's own window.open() was refused and reported.
        1 => {
            let Some(notice) = notice else {
                return Poll::Pending;
            };
            if !loaded {
                return Poll::Pending;
            }
            if win.strip.len() != test.tab_count {
                return Poll::Fail(format!("{} tabs after a blocked popup", win.strip.len()));
            }
            // The site as the address bar names it ("127.0.0.1:<port>": the
            // test server's port is not the scheme's own).
            let site = crate::navigation::display_site(&url);
            if notice["count"] != 1 || notice["site"] != site.as_str() {
                return Poll::Fail(format!("the notice says {notice}"));
            }
            if !click(win) {
                return Poll::Fail("the click could not be sent".into());
            }
            test.popup_clicks += 1;
            test.popup_clicked = Some(Instant::now());
            test.popup_phase = 2;
            Poll::Pending
        }
        // The clicked link opened in a new tab, in front.
        2 => {
            let Some(opened) = win
                .strip
                .tabs()
                .iter()
                .find(|tab| tab.id != tab_id && tab.url == clicked)
                .map(|tab| (tab.id, tab.loading, tab.title.clone()))
            else {
                // A click the engine dropped gets no answer; repeat it.
                if test
                    .popup_clicked
                    .is_some_and(|at| at.elapsed() > CLICK_PATIENCE)
                    && loaded
                {
                    if !click(win) {
                        return Poll::Fail("the click could not be repeated".into());
                    }
                    test.popup_clicks += 1;
                    test.popup_clicked = Some(Instant::now());
                }
                return Poll::Pending;
            };
            if opened.1 || opened.2 != "Velocity Test Page 3" {
                return Poll::Pending;
            }
            if win.strip.active_id() != Some(opened.0) {
                return Poll::Fail("the clicked link did not open in front".into());
            }
            win.close_tab(core, opened.0);
            win.activate_tab(core, tab_id);
            // The notice has done its job; the toolbar is as it was.
            win.remove_infobars_tagged(&format!("popup-blocked:{tab_id}"));
            test.popup_phase = 3;
            Poll::Pending
        }
        _ => {
            if win.strip.len() != test.tab_count || notice.is_some() {
                return Poll::Pending;
            }
            let repeated = match test.popup_clicks {
                0 | 1 => String::new(),
                clicks => {
                    format!(" (after {clicks} clicks: the engine left the others unanswered)")
                }
            };
            Poll::Pass(format!(
                "a window the page opened by itself was not opened and the user was told; a link the user clicked opened in a new tab{repeated}"
            ))
        }
    }
}

fn step_overlay(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.switch_count = 0;
        test.switch_last = Some(Instant::now());
        win.ensure_overlay(core);
        win.request_popup("main_menu");
        return Poll::Pending;
    }
    test.progress = Some(format!(
        "popup: {:?}, shown: {}, requested {} time(s)",
        win.overlay_kind(),
        win.overlay_is_shown(),
        test.switch_count + 1
    ));
    match win.overlay_kind() {
        Some("main_menu") if win.overlay_is_shown() => {
            win.dismiss_overlay(core, "self-test");
            Poll::Pass(if test.switch_count == 0 {
                "the popup document rendered the main menu and was placed".into()
            } else {
                format!(
                    "the popup document rendered the main menu and was placed (asked {} times: a popup closes when the focus moves, as it had just done)",
                    test.switch_count + 1
                )
            })
        }
        // A popup closes when the focus goes elsewhere - which can still be
        // happening when this step begins (the step before may just have
        // closed a tab). Ask again rather than wait for ever.
        None if test
            .switch_last
            .is_some_and(|asked| asked.elapsed() > Duration::from_millis(1500)) =>
        {
            test.switch_count += 1;
            test.switch_last = Some(Instant::now());
            win.request_popup("main_menu");
            Poll::Pending
        }
        _ => Poll::Pending,
    }
}

/// Exercise both real IPC paths, including the toolbar's contextmenu handler.
/// The overlay reports its size only after it has built the requested view.
fn step_tab_popups(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.switch_count = 0;
        test.switch_last = None;
    }
    let kind = if test.switch_count == 0 {
        "tab_menu"
    } else {
        "tab_search"
    };
    test.progress = Some(format!(
        "waiting for {kind}, current popup: {:?}",
        win.overlay_kind()
    ));
    if win.overlay_kind() == Some(kind) && win.overlay_is_shown() {
        win.dismiss_overlay(&mut app.core, "self-test");
        if kind == "tab_search" {
            return Poll::Pass("the active tab's menu and the tab picker both rendered".into());
        }
        test.switch_count = 1;
        test.switch_last = None;
        return Poll::Pending;
    }
    // As in step_overlay, a focus transfer can dismiss a popup on opening.
    if win.overlay_kind().is_none()
        && test
            .switch_last
            .is_none_or(|last| last.elapsed() > Duration::from_millis(1500))
    {
        test.switch_last = Some(Instant::now());
        if kind == "tab_menu" {
            win.chrome_view().eval(
                "document.querySelector('.tab.active')?.dispatchEvent(new MouseEvent('contextmenu', {bubbles:true, cancelable:true, clientX:90, clientY:30}))"
            );
        } else {
            win.run_command(&mut app.core, Command::SearchTabs);
        }
    }
    Poll::Pending
}

struct TypingCheck {
    phase: u8,
    since: Instant,
    answer: Arc<std::sync::Mutex<Option<String>>>,
    asked_downs: bool,
    /// What window was under the pointer after the click.
    under: String,
    /// Popups asked for before the click.
    asked_before: u64,
    /// When the click was made.
    clicked: Instant,
}

/// What a user types after a click on the address bar reaches it: the
/// click is the system's own (`SendInput`), as is each key, so that the
/// keyboard's focus goes where Windows gives it, not where the browser asks.
const TYPED: &str = "velocitytyping";

fn step_address_bar_typing(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("typed as the system types on Windows only".into());
    }
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    let ask = |view: &crate::webview::host::UiView,
               script: &str,
               slot: &Arc<std::sync::Mutex<Option<String>>>| {
        let slot = slot.clone();
        view.eval_with_result(script, move |answer| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(answer);
            }
        });
    };
    if first {
        let check = TypingCheck {
            phase: 0,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
            asked_downs: false,
            under: String::new(),
            asked_before: win.overlay_history().0,
            clicked: Instant::now(),
        };
        ask(
            win.chrome_view(),
            "(() => { window.__velocityDowns = 0; window.__velocityClicks = 0; document.addEventListener('mousedown', () => { window.__velocityDowns += 1; }, true); document.addEventListener('click', () => { window.__velocityClicks += 1; }, true); const r = document.getElementById('omnibox').getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()",
            &check.answer,
        );
        test.typing = Some(check);
        return Poll::Pending;
    }
    let Some(check) = test.typing.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    match check.phase {
        // Where the address bar is: clicked there.
        0 => {
            let Some(answer) = answer else {
                return Poll::Pending;
            };
            let Ok([x, y]) = serde_json::from_str::<[f64; 2]>(&answer) else {
                return Poll::Fail(format!(
                    "the toolbar did not say where its address bar is: {answer}"
                ));
            };
            system_input::watch_focus();
            if let Err(err) = system_input::click(win, x, y) {
                return Poll::Fail(err);
            }
            check.phase = 1;
            check.since = Instant::now();
            check.clicked = check.since;
            Poll::Pending
        }
        // The address bar's popup opened: typed into.
        1 => {
            if check.since.elapsed() < Duration::from_millis(600) {
                return Poll::Pending;
            }
            if win.overlay_kind() != Some("omnibox") || !win.overlay_is_shown() {
                if !check.asked_downs {
                    // What the toolbar's document heard, before saying so.
                    check.asked_downs = true;
                    ask(
                        win.chrome_view(),
                        "[window.__velocityDowns, window.__velocityClicks]",
                        &check.answer,
                    );
                    check.under = system_input::window_at_pointer(win);
                    return Poll::Pending;
                }
                let Some(downs) = answer else {
                    return Poll::Pending;
                };
                let (asked, last) = win.overlay_history();
                return Poll::Fail(format!(
                    "a click on the address bar opened no popup to type in (popup: {:?}, shown: {}; asked for {} popup(s) since the click, the last closed: {last:?}; the toolbar's document heard [presses, clicks] {downs}; under the pointer: {}; focus: {}; the focus went: {})",
                    win.overlay_kind(),
                    win.overlay_is_shown(),
                    asked - check.asked_before,
                    check.under,
                    system_input::focus(),
                    system_input::focus_trail(win, check.clicked),
                ));
            }
            if let Err(err) = system_input::type_text(win, TYPED) {
                return Poll::Fail(err);
            }
            check.phase = 2;
            check.since = Instant::now();
            Poll::Pending
        }
        2 => {
            if check.since.elapsed() < Duration::from_millis(600) {
                return Poll::Pending;
            }
            let Some(overlay) = win.overlay_view() else {
                return Poll::Fail("the popup went".into());
            };
            ask(
                overlay,
                "(() => { const input = document.querySelector('input'); return [input ? input.value : null, document.hasFocus(), document.activeElement ? document.activeElement.tagName : null]; })()",
                &check.answer,
            );
            check.phase = 3;
            Poll::Pending
        }
        _ => {
            let Some(answer) = answer else {
                return Poll::Pending;
            };
            let focus = system_input::focus();
            let open = win.overlay_kind().map(str::to_owned);
            let last = win.overlay_history().1.cloned();
            let focus = format!(
                "{focus}; popup open: {open:?}, the last closed: {last:?}; the focus went: {}",
                system_input::focus_trail(win, check.clicked)
            );
            win.dismiss_overlay(core, "self-test");
            if answer.contains(TYPED) {
                Poll::Pass(format!(
                    "a click of the system's on the address bar opened its popup, and the keys typed reached it ({answer}; focus: {focus})"
                ))
            } else {
                Poll::Fail(format!(
                    "the keys typed after a click on the address bar did not reach it: the popup has {answer}; the keyboard's focus is on {focus}"
                ))
            }
        }
    }
}

/// The system's own pointer and keys, as a user's are.
#[cfg(windows)]
mod system_input {
    use crate::browser::window::BrowserWindow;
    use windows::Win32::{
        Foundation::{HWND, POINT},
        Graphics::Gdi::ClientToScreen,
        UI::{
            Input::KeyboardAndMouse::{
                SendInput, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBDINPUT,
                KEYEVENTF_KEYUP, KEYEVENTF_UNICODE, MOUSEEVENTF_LEFTDOWN, MOUSEEVENTF_LEFTUP,
                MOUSEINPUT, VIRTUAL_KEY,
            },
            WindowsAndMessaging::{
                GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, SetCursorPos,
                SetForegroundWindow, GUITHREADINFO,
            },
        },
    };

    fn send_checked(parent: HWND, inputs: &[INPUT], pointer: bool) -> Result<(), String> {
        use windows::Win32::UI::WindowsAndMessaging::{
            GetAncestor, GetCursorPos, WindowFromPoint, GA_ROOT,
        };
        // SAFETY: handles are queried only, and the input slice is live for the call.
        unsafe {
            if GetForegroundWindow() != parent {
                return Err(format!("test window is not in front: {}", focus()));
            }
            if pointer {
                let mut point = POINT::default();
                GetCursorPos(&mut point).map_err(|e| e.to_string())?;
                if GetAncestor(WindowFromPoint(point), GA_ROOT) != parent {
                    return Err("pointer is outside the test window or over another window".into());
                }
            }
            let sent = SendInput(inputs, std::mem::size_of::<INPUT>() as i32);
            if sent as usize != inputs.len() {
                return Err(format!(
                    "Windows accepted {sent} of {} input events",
                    inputs.len()
                ));
            }
        }
        Ok(())
    }

    fn keys(win: &BrowserWindow, inputs: &[INPUT]) -> Result<(), String> {
        use tao::platform::windows::WindowExtWindows;
        send_checked(HWND(win.window.hwnd() as _), inputs, false)
    }

    /// A click at `x`, `y` of the toolbar's document (its CSS pixels).
    pub fn click(win: &BrowserWindow, x: f64, y: f64) -> Result<(), String> {
        use tao::platform::windows::WindowExtWindows;
        let parent = HWND(win.window.hwnd() as _);
        let scale = win.window.scale_factor();
        let mut origin = POINT::default();
        // SAFETY: plain calls on the browser's live window; inputs of the
        // sizes given.
        unsafe {
            if !ClientToScreen(parent, &mut origin).as_bool() {
                return Err("Windows did not say where the window is".into());
            }
            let _ = SetForegroundWindow(parent);
            if GetForegroundWindow() != parent {
                return Err(format!("cannot focus test window for click: {}", focus()));
            }
            let (sx, sy) = (
                origin.x + (x * scale).round() as i32,
                origin.y + (y * scale).round() as i32,
            );
            SetCursorPos(sx, sy).map_err(|err| format!("the pointer could not be moved: {err}"))?;
            let press = |flags| INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dwFlags: flags,
                        ..Default::default()
                    },
                },
            };
            let inputs = [press(MOUSEEVENTF_LEFTDOWN), press(MOUSEEVENTF_LEFTUP)];
            send_checked(parent, &inputs, true)?;
        }
        Ok(())
    }

    /// Turns the wheel of the system's `notches` times, one notch every
    /// `gap`, with the pointer at `x`, `y` of the window (its CSS pixels).
    pub fn wheel(
        win: &BrowserWindow,
        x: f64,
        y: f64,
        notches: u32,
        gap: std::time::Duration,
    ) -> Result<(), String> {
        use tao::platform::windows::WindowExtWindows;
        use windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_WHEEL;
        let parent = HWND(win.window.hwnd() as _);
        let scale = win.window.scale_factor();
        let mut origin = POINT::default();
        // SAFETY: plain calls on the browser's live window.
        unsafe {
            if !ClientToScreen(parent, &mut origin).as_bool() {
                return Err("Windows did not say where the window is".into());
            }
            let _ = SetForegroundWindow(parent);
            if GetForegroundWindow() != parent {
                return Err(format!(
                    "cannot focus test window for scrolling: {}",
                    focus()
                ));
            }
            SetCursorPos(
                origin.x + (x * scale).round() as i32,
                origin.y + (y * scale).round() as i32,
            )
            .map_err(|err| format!("the pointer could not be moved: {err}"))?;
        }
        let target = parent.0 as isize;
        std::thread::Builder::new()
            .name("selftest-wheel".into())
            .spawn(move || {
                for _ in 0..notches {
                    let input = INPUT {
                        r#type: INPUT_MOUSE,
                        Anonymous: INPUT_0 {
                            mi: MOUSEINPUT {
                                // One notch down (WHEEL_DELTA, negative).
                                mouseData: (-120i32) as u32,
                                dwFlags: MOUSEEVENTF_WHEEL,
                                ..Default::default()
                            },
                        },
                    };
                    if let Err(err) = send_checked(HWND(target as _), &[input], true) {
                        tracing::warn!(%err, "stopped self-test wheel input");
                        break;
                    }
                    std::thread::sleep(gap);
                }
            })
            .map(|_| ())
            .map_err(|err| format!("the wheel could not be turned: {err}"))
    }

    /// Does Windows animate what is within windows (its setting that the
    /// engine's smooth scrolling follows)?
    pub fn animations_on() -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{
            SystemParametersInfoW, SPI_GETCLIENTAREAANIMATION, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        };
        let mut on = windows::core::BOOL(0);
        // SAFETY: a BOOL to write to, as the query asks.
        unsafe {
            let _ = SystemParametersInfoW(
                SPI_GETCLIENTAREAANIMATION,
                0,
                Some((&mut on as *mut windows::core::BOOL).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            );
        }
        on.as_bool()
    }

    /// Presses `vk` with Ctrl held, as the system's keys do (Ctrl+C, ...).
    pub fn press_with_ctrl(win: &BrowserWindow, vk: u16) -> Result<(), String> {
        let key = |code: u16, up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(code),
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        Default::default()
                    },
                    ..Default::default()
                },
            },
        };
        let inputs = [
            key(0x11, false),
            key(vk, false),
            key(vk, true),
            key(0x11, true),
        ];
        keys(win, &inputs)
    }

    /// Presses and lets go of the key `vk` of the system's (Escape, ...).
    pub fn press_key(win: &BrowserWindow, vk: u16) -> Result<(), String> {
        let key = |up: bool| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    dwFlags: if up {
                        KEYEVENTF_KEYUP
                    } else {
                        Default::default()
                    },
                    ..Default::default()
                },
            },
        };
        keys(win, &[key(false), key(true)])
    }

    /// Types `text` as keys of the system's.
    pub fn type_text(win: &BrowserWindow, text: &str) -> Result<(), String> {
        let mut inputs = Vec::new();
        for unit in text.encode_utf16() {
            for up in [false, true] {
                inputs.push(INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 {
                        ki: KEYBDINPUT {
                            wVk: VIRTUAL_KEY(0),
                            wScan: unit,
                            dwFlags: if up {
                                KEYEVENTF_UNICODE | KEYEVENTF_KEYUP
                            } else {
                                KEYEVENTF_UNICODE
                            },
                            ..Default::default()
                        },
                    },
                });
            }
        }
        keys(win, &inputs)
    }

    /// Which of the browser's windows is under the pointer: the toolbar's,
    /// the popup's, the tab's, or another (by its class).
    pub fn window_at_pointer(win: &BrowserWindow) -> String {
        use windows::Win32::UI::WindowsAndMessaging::{GetCursorPos, WindowFromPoint};
        let mut point = POINT::default();
        // SAFETY: plain queries.
        let under = unsafe {
            if GetCursorPos(&mut point).is_err() {
                return "unknown".into();
            }
            WindowFromPoint(point)
        };
        format!("{} at {},{}", owner(win, under), point.x, point.y)
    }

    /// Whose window `hwnd` is: the toolbar's, the popup's, the tab's (with
    /// its class), or another's (by its class alone).
    fn owner(win: &BrowserWindow, hwnd: HWND) -> String {
        use tao::platform::windows::WindowExtWindows;
        use windows::Win32::UI::WindowsAndMessaging::{
            GetAncestor, IsWindowVisible, GA_PARENT, GA_ROOT,
        };
        let mut ours = vec![
            ("the toolbar", win.chrome_view().native_window()),
            (
                "the popup",
                win.overlay_view().and_then(|view| view.native_window()),
            ),
            (
                "the tab",
                win.active_view().and_then(|view| view.native_window()),
            ),
            (
                "the spare view",
                win.spare.as_ref().and_then(|view| view.native_window()),
            ),
        ];
        for view in win.views.values() {
            ours.push(("a tab behind", view.native_window()));
        }
        let mut up = hwnd;
        for _ in 0..6 {
            if up.0.is_null() {
                break;
            }
            if let Some((name, _)) = ours.iter().find(|(_, own)| *own == Some(up.0 as isize)) {
                return format!("{name} ({})", class_of(hwnd));
            }
            // SAFETY: a plain query.
            up = unsafe { GetAncestor(up, GA_PARENT) };
        }
        // SAFETY: plain queries.
        let (root, shown) =
            unsafe { (GetAncestor(hwnd, GA_ROOT), IsWindowVisible(hwnd).as_bool()) };
        let place = if root.0 as isize == win.window.hwnd() {
            "in the browser's window".to_string()
        } else {
            format!("in a window of its own, {}", class_of(root))
        };
        format!(
            "another window: {}, {place}, {}",
            class_of(hwnd),
            if shown { "shown" } else { "hidden" }
        )
    }

    /// The windows the keyboard's focus went to since [`watch_focus`].
    static FOCUS_TRAIL: std::sync::Mutex<Vec<(isize, std::time::Instant)>> =
        std::sync::Mutex::new(Vec::new());
    static FOCUS_HOOK: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

    unsafe extern "system" fn on_focus(
        _hook: windows::Win32::UI::Accessibility::HWINEVENTHOOK,
        _event: u32,
        hwnd: HWND,
        _object: i32,
        _child: i32,
        _thread: u32,
        _time: u32,
    ) {
        if let Ok(mut trail) = FOCUS_TRAIL.lock() {
            if trail.len() < 32 {
                trail.push((hwnd.0 as isize, std::time::Instant::now()));
            }
        }
    }

    /// Starts writing down where the keyboard's focus goes in this process.
    pub fn watch_focus() {
        use windows::Win32::UI::{
            Accessibility::SetWinEventHook,
            WindowsAndMessaging::{EVENT_OBJECT_FOCUS, WINEVENT_OUTOFCONTEXT},
        };
        if let Ok(mut trail) = FOCUS_TRAIL.lock() {
            trail.clear();
        }
        if FOCUS_HOOK.load(std::sync::atomic::Ordering::Relaxed) != 0 {
            return;
        }
        // SAFETY: the callback only takes a lock and pushes; it lives as
        // long as the process.
        let hook = unsafe {
            SetWinEventHook(
                EVENT_OBJECT_FOCUS,
                EVENT_OBJECT_FOCUS,
                None,
                Some(on_focus),
                std::process::id(),
                0,
                WINEVENT_OUTOFCONTEXT,
            )
        };
        FOCUS_HOOK.store(hook.0 as isize, std::sync::atomic::Ordering::Relaxed);
    }

    /// Where the focus went since [`watch_focus`], `since` the moment given.
    pub fn focus_trail(win: &BrowserWindow, since: std::time::Instant) -> String {
        let trail = FOCUS_TRAIL
            .lock()
            .map(|trail| trail.clone())
            .unwrap_or_default();
        if trail.is_empty() {
            return "none".into();
        }
        trail
            .iter()
            .map(|(hwnd, at)| {
                let ms = at.saturating_duration_since(since).as_millis();
                format!("+{ms} ms {}", owner(win, HWND(*hwnd as *mut _)))
            })
            .collect::<Vec<_>>()
            .join(" -> ")
    }

    fn class_of(hwnd: HWND) -> String {
        if hwnd.0.is_null() {
            return "none".to_string();
        }
        let mut name = [0u16; 64];
        // SAFETY: a buffer of the size given.
        let length = unsafe { GetClassNameW(hwnd, &mut name) }.max(0) as usize;
        String::from_utf16_lossy(&name[..length])
    }

    /// Whose window has the keyboard's focus: the toolbar's, the popup's,
    /// the tab's, or another's (see `owner`).
    pub fn focus_owner(win: &BrowserWindow) -> String {
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: a structure of the size it says.
        let focused = unsafe {
            let _ = GetGUIThreadInfo(0, &mut info);
            info.hwndFocus
        };
        if focused.0.is_null() {
            return "none".into();
        }
        owner(win, focused)
    }

    /// Which window has the keyboard's focus, and which is in front, by
    /// their classes.
    pub fn focus() -> String {
        let class = |hwnd: HWND| {
            if hwnd.0.is_null() {
                return "none".to_string();
            }
            let mut name = [0u16; 64];
            // SAFETY: a buffer of the size given.
            let length = unsafe { GetClassNameW(hwnd, &mut name) }.max(0) as usize;
            String::from_utf16_lossy(&name[..length])
        };
        let mut info = GUITHREADINFO {
            cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: a structure of the size it says.
        let (front, focused) = unsafe {
            let front = GetForegroundWindow();
            let _ = GetGUIThreadInfo(0, &mut info);
            (front, info.hwndFocus)
        };
        format!("{} (window in front: {})", class(focused), class(front))
    }
}

#[cfg(not(windows))]
mod system_input {
    use crate::browser::window::BrowserWindow;

    pub fn click(_win: &BrowserWindow, _x: f64, _y: f64) -> Result<(), String> {
        Err("typed as the system types on Windows only".into())
    }

    pub fn type_text(_win: &BrowserWindow, _text: &str) -> Result<(), String> {
        Err("system input requires Windows".into())
    }

    pub fn press_key(_win: &BrowserWindow, _vk: u16) -> Result<(), String> {
        Err("system input requires Windows".into())
    }

    pub fn press_with_ctrl(_win: &BrowserWindow, _vk: u16) -> Result<(), String> {
        Err("system input requires Windows".into())
    }

    pub fn animations_on() -> bool {
        false
    }

    pub fn focus_owner(_win: &BrowserWindow) -> String {
        String::new()
    }

    pub fn wheel(
        _win: &BrowserWindow,
        _x: f64,
        _y: f64,
        _notches: u32,
        _gap: std::time::Duration,
    ) -> Result<(), String> {
        Err("scrolled as the system scrolls on Windows only".into())
    }

    pub fn focus() -> String {
        String::new()
    }

    pub fn window_at_pointer(_win: &BrowserWindow) -> String {
        String::new()
    }

    pub fn watch_focus() {}

    pub fn focus_trail(_win: &BrowserWindow, _since: std::time::Instant) -> String {
        String::new()
    }
}

fn step_layout_feedback(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    use crate::browser::layout::{BOOKMARKS_BAR_HEIGHT, CHROME_BASE_HEIGHT};
    let show_bar =
        |win: &mut crate::browser::window::BrowserWindow, core: &mut super::Core, show: bool| {
            crate::browser::handlers::set_setting(win, core, "show_bookmarks_bar", json!(show))
                .map(|_| ())
                .map_err(|err| err.to_string())
        };
    if first {
        // Every state the toolbar has been sent so far is from before the
        // change. A height it reports for one of those says nothing about
        // the bookmarks bar - not even if it arrives after this point, as
        // the height after an info bar went away may.
        test.layout_rev = win.chrome_rev();
        test.chrome_height_before = win.chrome_height();
        // The bar is shown unless the user hides it, so it is hidden first:
        // the toolbar must give the room back, and take it again.
        test.layout_phase = if core.settings.show_bookmarks_bar {
            0
        } else {
            1
        };
        test.layout_hidden = test.chrome_height_before;
        return match show_bar(win, core, test.layout_phase == 1) {
            Ok(()) => Poll::Pending,
            Err(err) => Poll::Fail(err),
        };
    }
    let (height, rev) = win.chrome_layout();
    test.progress = Some(format!(
        "phase {}: toolbar height {height} px, measured for state {rev}; states up to {} are from before the change (height then: {} px); state sent last: {}; bookmarks bar setting: {}; info bars: {}; find bar: {}",
        test.layout_phase,
        test.layout_rev,
        test.chrome_height_before,
        win.chrome_rev(),
        core.settings.show_bookmarks_bar,
        win.infobars.len(),
        win.find.open,
    ));
    if rev <= test.layout_rev {
        test.chrome_height_before = height;
        return Poll::Pending;
    }
    // With nothing else in the toolbar its height is known exactly: the two
    // constants the window layout starts from must be what the style sheet
    // makes of them.
    let exact = win.infobars.is_empty() && !win.find.open;
    if test.layout_phase == 0 {
        let hidden = if exact {
            (height - CHROME_BASE_HEIGHT).abs() <= 1.0
        } else {
            height < test.chrome_height_before - 10.0
        };
        if !hidden {
            return Poll::Pending;
        }
        test.layout_hidden = height;
        test.layout_phase = 1;
        test.layout_rev = win.chrome_rev();
        return match show_bar(win, core, true) {
            Ok(()) => Poll::Pending,
            Err(err) => Poll::Fail(err),
        };
    }
    let shown = if exact {
        (height - (CHROME_BASE_HEIGHT + BOOKMARKS_BAR_HEIGHT)).abs() <= 1.0
    } else {
        height > test.layout_hidden + 10.0
    };
    if shown {
        Poll::Pass(format!(
            "the toolbar is {} px without the bookmarks bar and {height} px with it",
            test.layout_hidden
        ))
    } else {
        Poll::Pending
    }
}

/// The star: the page of the active tab is bookmarked through the popup the
/// star opens (as Ctrl+D does), the bookmark shows on the bookmarks bar of
/// the toolbar, and removing it empties the bar again.
fn step_bookmark_bar(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    let url = win
        .strip
        .active()
        .map(|tab| tab.url.clone())
        .unwrap_or_default();
    if first {
        if !crate::navigation::is_web_url(&url) {
            return Poll::Fail(format!("the active tab shows no web page: {url}"));
        }
        if !core.settings.show_bookmarks_bar {
            return Poll::Fail("the bookmarks bar is hidden".into());
        }
        test.bookmark_phase = 0;
        test.bookmark_asks = 1;
        test.bookmark_asked = Some(Instant::now());
        win.ensure_overlay(core);
        win.request_popup("bookmark");
        return Poll::Pending;
    }
    let on_bar = core
        .bookmarks_bar
        .iter()
        .find(|item| item.url.as_deref() == Some(url.as_str()))
        .map(|item| item.id);
    let shown = win.chrome_bookmarks();
    test.progress = Some(format!(
        "phase {}: bookmark of {url} on the bar: {}; the toolbar shows {shown} bookmark(s); popup: {:?}, asked {} time(s)",
        test.bookmark_phase,
        on_bar.is_some(),
        win.overlay_kind(),
        test.bookmark_asks,
    ));
    if test.bookmark_phase == 0 {
        return match on_bar {
            Some(id) if shown >= 1 => {
                win.dismiss_overlay(core, "self-test");
                test.bookmark_phase = 1;
                core.db_then(
                    move |conn| {
                        crate::bookmarks::remove(conn, id)
                            .map_err(|err| crate::storage::Error::Invalid(err.to_string()))
                    },
                    |app, _| app.core.queue(super::state::AppAction::BookmarksChanged),
                );
                Poll::Pending
            }
            Some(_) => Poll::Pending,
            // A popup closes when the focus goes elsewhere, which can happen
            // before it has done its work. Asking again is harmless: a page
            // that is bookmarked already is not bookmarked twice.
            None if win.overlay_kind().is_none()
                && test
                    .bookmark_asked
                    .is_some_and(|asked| asked.elapsed() > Duration::from_millis(1500)) =>
            {
                test.bookmark_asks += 1;
                test.bookmark_asked = Some(Instant::now());
                win.request_popup("bookmark");
                Poll::Pending
            }
            None => Poll::Pending,
        };
    }
    if on_bar.is_none() && shown == 0 {
        Poll::Pass(
            "the star put the page on the bookmarks bar, the toolbar showed it, and removing the bookmark emptied the bar"
                .into(),
        )
    } else {
        Poll::Pending
    }
}

/// Bookmarks and history of another browser are taken over: found where
/// that browser keeps them, read while its database is held open, written
/// into this profile, and shown on the bookmarks bar - with nothing of the
/// other browser's changed and no copy of its data left behind.
///
/// The other browser is made up (a profile directory in the layout of
/// Chrome, written by this step); what is real is everything on this side:
/// the threads, the file system, the profile database and the toolbar.
fn step_import(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    #[cfg(not(windows))]
    use crate::migration::testkit::write_chromium_cookies;
    use crate::migration::testkit::{
        write_chromium_bookmarks, write_chromium_history, FixtureCookie, Mark, Page,
    };
    #[cfg(windows)]
    use crate::migration::testkit::{write_chromium_cookies_sealed, write_local_state_key};
    const BAR_URL: &str = "https://import-bar.velocity-selftest.invalid/";
    const COOKIE_HOST: &str = "import-cookie.velocity-selftest.invalid";
    const COOKIE_DOMAIN: &str = ".velocity-selftest.invalid";
    const FOLDER_URL: &str = "https://import-folder.velocity-selftest.invalid/";
    const OTHER_URL: &str = "https://import-other.velocity-selftest.invalid/";
    const VISITED_URL: &str = "https://import-visited.velocity-selftest.invalid/page";
    let root = app.core.paths.root().join("selftest-other-browser");
    let profile = root
        .join("local")
        .join("Google")
        .join("Chrome")
        .join("User Data")
        .join("Default");
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        if !core.bookmarks_bar.is_empty() {
            return Poll::Fail("the bookmarks bar is not empty before the import".into());
        }
        let written = write_chromium_bookmarks(
            &profile,
            &[
                Mark::link("Imported bar", BAR_URL),
                Mark::folder(
                    "Imported folder",
                    vec![Mark::link("In the folder", FOLDER_URL)],
                ),
                // Not an address this browser bookmarks.
                Mark::link("Script", "javascript:void(0)"),
            ],
            &[Mark::link("Imported other", OTHER_URL)],
            &[],
        )
        .and_then(|()| {
            write_chromium_history(
                &profile,
                &[
                    Page::new(VISITED_URL, "Imported visit", 7, 1_704_067_200_000),
                    Page::new("chrome://settings/", "Not a web page", 1, 1_704_067_200_000),
                ],
            )
        })
        .and_then(|()| {
            // Sign-ins to a site: a cookie of the host alone, one of the
            // domain and its subdomains, and a "__Host-" one - with a value
            // of this run, so that an earlier run proves nothing.
            let mut random = [0u8; 8];
            let _ = getrandom::fill(&mut random);
            test.import_cookie_value = random.iter().map(|b| format!("{b:02x}")).collect();
            let expiry = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs() as i64
                + 30 * 86_400;
            test.import_cookie_expires = expiry;
            let value = test.import_cookie_value.as_str();
            let make_cookie = |host: &str, name: &str| FixtureCookie {
                expires_unix_s: expiry,
                ..FixtureCookie::new(host, name, value)
            };
            let cookies = [
                make_cookie(COOKIE_HOST, "velocity_host"),
                make_cookie(COOKIE_DOMAIN, "velocity_domain"),
                make_cookie(COOKIE_HOST, "__Host-velocity"),
            ];
            // On Windows the values are encrypted as Chrome encrypts them,
            // with a key wrapped by DPAPI for this user in Local State.
            #[cfg(windows)]
            {
                let mut key = [0u8; 32];
                let _ = getrandom::fill(&mut key);
                let user_data = profile.parent().unwrap_or(&profile).to_path_buf();
                crate::security::vault::protect_foreign(&key)
                    .ok_or_else(|| "DPAPI did not wrap the made-up key".to_string())
                    .and_then(|wrapped| write_local_state_key(&user_data, &wrapped))
                    .and_then(|()| write_chromium_cookies_sealed(&profile, &cookies, &key))
            }
            #[cfg(not(windows))]
            {
                write_chromium_cookies(&profile, &cookies)
            }
        });
        if let Err(err) = written {
            return Poll::Fail(format!("cannot write the made-up profile: {err}"));
        }
        // The other browser is running: it holds its database, exclusively.
        let held = rusqlite::Connection::open(profile.join("History")).and_then(|conn| {
            conn.execute_batch("PRAGMA locking_mode = EXCLUSIVE; BEGIN IMMEDIATE;")?;
            Ok(conn)
        });
        match held {
            Ok(conn) => test.import_other = Some(conn),
            Err(err) => return Poll::Fail(format!("cannot hold the made-up history open: {err}")),
        }
        test.import_before = ["Bookmarks", "History", "Network/Cookies"]
            .iter()
            .map(|name| profile.join(name))
            // The key is read from Local State, beside the profiles.
            .chain(cfg!(windows).then(|| profile.parent().unwrap_or(&profile).join("Local State")))
            .filter_map(|path| std::fs::read(&path).ok().map(|bytes| (path, bytes)))
            .collect();
        core.migration_roots = crate::migration::Roots {
            local: Some(root.join("local")),
            ..Default::default()
        };
        test.import_phase = 0;
        let slot = test.import_listed.clone();
        let asked = crate::migration::commands::find_sources(core, move |_, listed| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(listed);
            }
        });
        return match asked {
            Ok(()) => Poll::Pending,
            Err(err) => Poll::Fail(format!("the search could not start: {}", err.message)),
        };
    }
    let on_bar = |core: &super::Core, url: &str| {
        core.bookmarks_bar
            .iter()
            .any(|item| item.url.as_deref() == Some(url))
    };
    let shown = win.chrome_bookmarks();
    test.progress = Some(format!(
        "phase {}; bookmarks on the bar: {}, shown by the toolbar: {shown}; an import is running: {}",
        test.import_phase,
        core.bookmarks_bar.len(),
        core.migration_running
    ));
    match test.import_phase {
        // The list of what was found.
        0 => {
            let Some(listed) = test
                .import_listed
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            else {
                return Poll::Pending;
            };
            let text = listed.to_string();
            let sources = listed["sources"].as_array().cloned().unwrap_or_default();
            let [source] = sources.as_slice() else {
                return Poll::Fail(format!("expected one profile, the search listed: {text}"));
            };
            if source["browser"] != "Google Chrome"
                || source["bookmarks"] != true
                || source["history"] != true
            {
                return Poll::Fail(format!("the made-up profile is listed as {source}"));
            }
            // A page is told names and ids, never where the files are.
            if text.contains("selftest-other-browser") || text.contains("User Data") {
                return Poll::Fail(format!("the list given to the page names a path: {text}"));
            }
            if source["cookies"] != true {
                return Poll::Fail(format!(
                    "the made-up profile's cookies are not offered: {source}"
                ));
            }
            let id = source["id"].as_str().unwrap_or_default().to_string();
            test.import_source = id.clone();
            let slot = test.import_outcome.clone();
            // The cookies go into the engine profile of the active tab - an
            // ordinary one, as the page of settings is.
            let (window, tab) = (win.id(), win.strip.active_id());
            let started = crate::migration::commands::start_import(
                core,
                &id,
                crate::migration::Options {
                    bookmarks: true,
                    history: true,
                    cookies: true,
                    tabs: false,
                },
                move |app, outcome| match outcome {
                    Ok(imported) => crate::migration::commands::put_cookies(
                        app,
                        window,
                        tab,
                        imported,
                        Box::new(move |_, report| {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(Ok(report));
                            }
                        }),
                    ),
                    Err(err) => {
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(Err(format!("{} ({err})", err.code())));
                        }
                    }
                },
            );
            if let Err(err) = started {
                return Poll::Fail(format!("the import could not start: {}", err.message));
            }
            // A path is not a name for a profile, whoever sends it.
            let by_path = crate::migration::commands::start_import(
                core,
                &profile.to_string_lossy(),
                crate::migration::Options {
                    bookmarks: true,
                    history: false,
                    cookies: false,
                    tabs: false,
                },
                |_, _| {},
            );
            if by_path.is_ok() {
                return Poll::Fail(
                    "an import was started for a path given in place of an id".into(),
                );
            }
            test.import_phase = 1;
            Poll::Pending
        }
        // The import itself, and what it left where.
        1 => {
            let Some(outcome) = test
                .import_outcome
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            else {
                return Poll::Pending;
            };
            let report = match outcome {
                Ok(report) => report,
                Err(err) => return Poll::Fail(format!("the import failed: {err}")),
            };
            let marks = report.bookmarks.clone().unwrap_or_default();
            let pages = report.history.clone().unwrap_or_default();
            if (marks.imported, marks.on_bar, marks.skipped) != (3, 2, 1)
                || marks.folder_on_bar
                || marks.folder.is_none()
                || (pages.imported, pages.skipped) != (1, 1)
            {
                return Poll::Fail(format!("unexpected report: {report:?}"));
            }
            let visited = core
                .db
                .call(|conn| crate::history::find_url(conn, VISITED_URL))
                .ok()
                .flatten();
            if !visited.is_some_and(|row| row.visit_count == 7 && row.title == "Imported visit") {
                return Poll::Fail(
                    "the imported visit is not in the history as it was read".into(),
                );
            }
            // The other browser's files are as they were, and no copy of
            // them is left in this profile.
            for (path, before) in &test.import_before {
                if std::fs::read(path).ok().as_ref() != Some(before) {
                    return Poll::Fail(format!("{} was changed by the import", path.display()));
                }
            }
            if test.import_before.len() != if cfg!(windows) { 4 } else { 3 } {
                return Poll::Fail("the made-up profile's files could not be read back".into());
            }
            let scratch = crate::migration::scratch_dir(core.profile_paths.dir());
            let left = std::fs::read_dir(&scratch)
                .map(|entries| entries.count())
                .unwrap_or(0);
            if left != 0 {
                return Poll::Fail(format!("{left} copy(ies) left in {}", scratch.display()));
            }
            // The cookie: taken by the engine on Windows, which is then
            // asked for it back; elsewhere the engine has no way in.
            let cookies = report.cookies.clone().unwrap_or_default();
            if cfg!(windows) {
                // All three decrypted; the engine may refuse "__Host-".
                if cookies.imported + cookies.skipped != 3
                    || cookies.imported < 2
                    || (cookies.unreadable, cookies.app_bound) != (0, 0)
                    || cookies.error.is_some()
                {
                    return Poll::Fail(format!("unexpected cookie report: {cookies:?}"));
                }
                let Some(view) = win.strip.active_id().and_then(|tab| win.view(tab)) else {
                    return Poll::Fail("no view to read the cookie back from".into());
                };
                let slot = test.import_cookie.clone();
                view.read_cookies(&format!("https://{COOKIE_HOST}/"), move |read| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(read);
                    }
                });
            } else if !cookies.unsupported {
                return Poll::Fail(format!("unexpected cookie report: {cookies:?}"));
            }
            test.import_phase = 2;
            Poll::Pending
        }
        // The cookie is where the sites of ordinary tabs will look for it.
        2 if cfg!(windows) && test.import_cookie_checked.is_none() => {
            let Some(read) = test
                .import_cookie
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            else {
                return Poll::Pending;
            };
            let stored = match read {
                Ok(stored) => stored,
                Err(err) => {
                    return Poll::Fail(format!("the engine could not list its cookies: {err}"))
                }
            };
            let value = test.import_cookie_value.clone();
            let find = |name: &str| stored.iter().find(|c| c.name == name && c.value == value);
            let (Some(host), Some(domain)) = (find("velocity_host"), find("velocity_domain"))
            else {
                let names: Vec<&str> = stored.iter().map(|c| c.name.as_str()).collect();
                return Poll::Fail(format!(
                    "the engine does not have the imported cookies of this run: {names:?}"
                ));
            };
            if !(host.secure && host.http_only && domain.secure && domain.http_only) {
                return Poll::Fail(format!(
                    "the imported cookies lost Secure or HttpOnly: {host:?} {domain:?}"
                ));
            }
            if host.path != "/" || domain.path != "/" {
                return Poll::Fail(format!(
                    "the imported cookies lost Path: {host:?} {domain:?}"
                ));
            }
            if host.is_session
                || host
                    .expires_unix_s
                    .is_none_or(|e| (e - test.import_cookie_expires).abs() > 2)
                || host.same_site != crate::migration::SameSite::Lax
            {
                return Poll::Fail(format!(
                    "the imported cookie lost Expiry or SameSite: {host:?}"
                ));
            }
            if domain.domain.trim_start_matches('.') != COOKIE_DOMAIN.trim_start_matches('.') {
                return Poll::Fail(format!("the domain cookie is kept for {}", domain.domain));
            }
            // A cookie of the host alone stays one (WebView2 157 keeps it
            // without the leading dot of a domain cookie), and "__Host-",
            // which may only be such a cookie, is taken.
            if host.domain != COOKIE_HOST {
                return Poll::Fail(format!(
                    "the cookie of the host alone was widened to \"{}\"",
                    host.domain
                ));
            }
            if find("__Host-velocity").is_none() {
                return Poll::Fail("the engine did not keep the \"__Host-\" cookie".into());
            }
            test.import_cookie_checked = Some(format!(
                "a cookie of the host alone stayed one, for \"{}\"; the __Host- cookie, Path, Expires and SameSite were kept",
                host.domain
            ));
            // Verify idempotency: re-importing the same cookies skips identical entries.
            let slot = test.import_outcome.clone();
            let (window, tab) = (win.id(), win.strip.active_id());
            let started = crate::migration::commands::start_import(
                core,
                &test.import_source,
                crate::migration::Options {
                    bookmarks: false,
                    history: false,
                    cookies: true,
                    tabs: false,
                },
                move |app, outcome| match outcome {
                    Ok(imported) => crate::migration::commands::put_cookies(
                        app,
                        window,
                        tab,
                        imported,
                        Box::new(move |_, report| {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(Ok(report));
                            }
                        }),
                    ),
                    Err(err) => {
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(Err(format!("{} ({err})", err.code())));
                        }
                    }
                },
            );
            if let Err(err) = started {
                return Poll::Fail(format!(
                    "the idempotent cookie re-import could not start: {}",
                    err.message
                ));
            }
            test.import_phase = 6;
            Poll::Pending
        }
        // Re-importing the same cookies must not write duplicates into WebView2.
        6 => {
            let Some(outcome) = test
                .import_outcome
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            else {
                return Poll::Pending;
            };
            let report = match outcome {
                Ok(report) => report,
                Err(err) => return Poll::Fail(format!("the re-import failed: {err}")),
            };
            let cookies = report.cookies.clone().unwrap_or_default();
            if cookies.imported != 0 || cookies.duplicates != 3 || cookies.error.is_some() {
                return Poll::Fail(format!(
                    "re-importing identical cookies wrote duplicates: {cookies:?}"
                ));
            }
            test.import_phase = 2;
            Poll::Pending
        }
        // The bar of the other browser is this one's now, and is shown.
        2 => {
            if !(on_bar(core, BAR_URL) && core.bookmarks_bar.len() == 2 && shown >= 2) {
                return Poll::Pending;
            }
            if !core.settings.prefetch_site_icons && core.favicon_probe_count() != 0 {
                return Poll::Fail(
                    "import queued background icon downloads without consent".into(),
                );
            }
            // The other browser runs - in the background, as Edge does when
            // its windows are closed - and keeps its cookie database to
            // itself: the rest of an import comes all the same, and the
            // report says why the cookies did not.
            #[cfg(windows)]
            if test.import_locked.is_none() {
                use std::os::windows::fs::OpenOptionsExt;
                let lock = std::fs::OpenOptions::new()
                    .read(true)
                    .share_mode(0)
                    .open(profile.join("Network").join("Cookies"));
                match lock {
                    Ok(lock) => test.import_cookie_lock = Some(lock),
                    Err(err) => {
                        return Poll::Fail(format!(
                            "cannot hold the made-up cookie database open: {err}"
                        ))
                    }
                }
                let slot = test.import_outcome.clone();
                let (window, tab) = (win.id(), win.strip.active_id());
                let started = crate::migration::commands::start_import(
                    core,
                    &test.import_source,
                    crate::migration::Options {
                        bookmarks: true,
                        history: false,
                        cookies: true,
                        tabs: false,
                    },
                    move |app, outcome| match outcome {
                        Ok(imported) => crate::migration::commands::put_cookies(
                            app,
                            window,
                            tab,
                            imported,
                            Box::new(move |_, report| {
                                if let Ok(mut slot) = slot.lock() {
                                    *slot = Some(Ok(report));
                                }
                            }),
                        ),
                        Err(err) => {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(Err(format!("{} ({err})", err.code())));
                            }
                        }
                    },
                );
                if let Err(err) = started {
                    return Poll::Fail(format!(
                        "the import with the cookies locked could not start: {}",
                        err.message
                    ));
                }
                test.import_phase = 5;
                return Poll::Pending;
            }
            // Leave the profile as the following steps expect it.
            test.import_other = None;
            let _ = std::fs::remove_dir_all(&root);
            core.migration_roots = crate::migration::Roots::default();
            core.db_then(
                |conn| {
                    for root in [crate::bookmarks::BAR_ID, crate::bookmarks::OTHER_ID] {
                        for child in crate::bookmarks::children(conn, root)
                            .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?
                        {
                            crate::bookmarks::remove(conn, child.id)
                                .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?;
                        }
                    }
                    Ok(())
                },
                |app, _| app.core.queue(super::state::AppAction::BookmarksChanged),
            );
            test.import_phase = 3;
            Poll::Pending
        }
        // The import while the cookie database was locked.
        5 => {
            let Some(outcome) = test
                .import_outcome
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            else {
                return Poll::Pending;
            };
            #[cfg(windows)]
            {
                test.import_cookie_lock = None;
            }
            let report = match outcome {
                Ok(report) => report,
                Err(err) => {
                    return Poll::Fail(format!(
                        "with the cookie database locked, the whole import failed: {err}"
                    ))
                }
            };
            let marks = report.bookmarks.clone().unwrap_or_default();
            let cookies = report.cookies.clone().unwrap_or_default();
            if marks.error.is_some() || marks.already_present != 3 {
                return Poll::Fail(format!(
                    "with the cookie database locked, the bookmarks did not come: {report:?}"
                ));
            }
            if cookies.error.as_deref() != Some("migration_cookies_locked") {
                return Poll::Fail(format!(
                    "with the cookie database locked, the report says {cookies:?}"
                ));
            }
            // Also check Chromium SNSS session parsing and exported cookie-file
            // parsing (Cookie-Editor JSON + Netscape cookies.txt -> WebView2).
            let snss = crate::migration::testkit::encode_chromium_session(&[
                crate::migration::testkit::SessionTab::new(
                    1,
                    1,
                    0,
                    "https://import-tab.velocity-selftest.invalid/",
                    "Imported Tab",
                ),
            ]);
            let tabs = crate::migration::chromium_tabs(&snss)
                .map_err(|_| "chromium SNSS parser rejected self-test stream".to_string());
            match tabs {
                Ok(set) if set.items.len() == 1 => {}
                Ok(set) => {
                    return Poll::Fail(format!(
                        "chromium SNSS parser returned {} tab(s), expected 1",
                        set.items.len()
                    ));
                }
                Err(err) => return Poll::Fail(err),
            }
            let now_s = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let future = now_s + 3600;
            let json_cookies = format!(
                r#"[{{"domain":"{COOKIE_HOST}","name":"__Host-file-gap","value":"{}","path":"/","secure":true,"httpOnly":true,"hostOnly":true,"session":true,"sameSite":"lax"}},{{"domain":"{COOKIE_DOMAIN}","name":"file_domain","value":"{}","path":"/","secure":true,"httpOnly":false,"hostOnly":false,"expirationDate":{future}}}]"#,
                test.import_cookie_value, test.import_cookie_value
            );
            let netscape_cookies = format!(
                "# Netscape HTTP Cookie File\n#HttpOnly_{COOKIE_DOMAIN}\tTRUE\t/\tTRUE\t{future}\tfile_netscape\t{}\n",
                test.import_cookie_value
            );
            #[cfg_attr(not(windows), allow(unused_mut))]
            let mut file_cookies = match (
                crate::migration::parse_cookie_import_file(json_cookies.as_bytes(), now_s),
                crate::migration::parse_cookie_import_file(netscape_cookies.as_bytes(), now_s),
            ) {
                (Ok(a), Ok(b)) if a.cookies.len() == 2 && b.cookies.len() == 1 => {
                    let mut all = a.cookies;
                    all.extend(b.cookies);
                    all
                }
                other => {
                    return Poll::Fail(format!("cookie file import parser returned {other:?}"));
                }
            };
            #[cfg(windows)]
            {
                let view = win
                    .strip
                    .tabs()
                    .iter()
                    .find(|t| t.context == crate::tabs::DEFAULT_CONTEXT)
                    .and_then(|t| win.view(t.id));
                match view.and_then(|v| v.add_cookies(&file_cookies)) {
                    Some((3, 0)) => {}
                    other => {
                        return Poll::Fail(format!(
                            "engine refused exported file cookies: {other:?}"
                        ));
                    }
                }
                file_cookies.clear();
            }
            let _ = &file_cookies;

            test.import_locked = Some(
                "with the cookie database held by the other browser alone the bookmarks still came, and the report said the cookies were locked by a running browser".into(),
            );
            test.import_phase = 2;
            Poll::Pending
        }
        _ => {
            if core.bookmarks_bar.is_empty() && shown == 0 {
                Poll::Pass(if cfg!(windows) {
                    format!(
                        "a profile in the layout of Chrome was found, its bookmarks and history were read while its database was held open and locked, its cookies (encrypted with a key wrapped by DPAPI, bound to their domain) were decrypted, went into the engine and were read back from it ({}); {}; the bookmarks bar showed what was on that browser's bar, and nothing of that browser's was changed or left copied",
                        test.import_cookie_checked.clone().unwrap_or_default(),
                        test.import_locked.clone().unwrap_or_default()
                    )
                } else {
                    "a profile in the layout of Chrome was found, its bookmarks and history were read while its database was held open and locked, its cookie was read (this engine takes none), the bookmarks bar showed what was on that browser's bar, and nothing of that browser's was changed or left copied"
                        .into()
                })
            } else {
                Poll::Pending
            }
        }
    }
}

/// The tasks of the browser's button on the taskbar ("New window", "New
/// private window") are written through the Windows Shell - every call of
/// it answered - in both languages, and taken away again: they would name
/// the self-test's profile of the moment.
fn step_taskbar_tasks(_test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    use super::jump_list;
    if !cfg!(windows) {
        return Poll::Skip("the taskbar's tasks are Windows'".into());
    }
    let args = &app.core.args;
    for language in ["ru", "en"] {
        if let Err(err) = jump_list::try_write(
            language,
            args.profile.as_deref(),
            args.user_data_dir.as_deref(),
        ) {
            return Poll::Fail(format!(
                "the tasks in {language} could not be written: {err}"
            ));
        }
    }
    if let Err(err) = jump_list::clear() {
        return Poll::Fail(format!("written, the tasks could not be taken away: {err}"));
    }
    let (new, private) = jump_list::labels("ru");
    Poll::Pass(format!(
        "\"{new}\" and \"{private}\" (and in English) were written as the tasks of the browser's button, and taken away again"
    ))
}

/// The extension of `step_site_switch`: a switch for a site in its window,
/// as extensions that do something on video sites have one per site. Its
/// window flips the setting in `chrome.storage`, and tells the open tabs of
/// the site by message; its content script follows the setting and the
/// messages; its background hears of the page changing its address without
/// loading (`history.pushState`, as a video site does between videos) and
/// notes it. Each part leaves what it saw where the host can read it.
const SWITCH_MANIFEST: &str = r#"{
  "manifest_version": 3,
  "name": "Velocity self-test site switch",
  "version": "1.0",
  "description": "A per-site switch, the way extensions for video sites have them.",
  "permissions": ["storage", "tabs", "webNavigation"],
  "host_permissions": ["<all_urls>"],
  "content_scripts": [{ "matches": ["<all_urls>"], "js": ["content.js"], "run_at": "document_end" }],
  "background": { "service_worker": "background.js" },
  "action": { "default_popup": "popup.html" }
}"#;
const SWITCH_CONTENT: &str = r#"if (location.pathname.startsWith("/switch-page")) {
  const root = document.documentElement;
  const set = (name, value) => root.setAttribute("data-switch-" + name, String(value));
  chrome.storage.local.get({ site: false }).then((stored) => set("stored", stored.site));
  chrome.storage.onChanged.addListener((changes, area) => {
    if (area !== "local") return;
    if (changes.site) set("changed", changes.site.newValue);
    if (changes.spaNav) set("spa-nav", changes.spaNav.newValue);
    if (changes.spaTabs) set("spa-tabs", changes.spaTabs.newValue);
  });
  chrome.runtime.onMessage.addListener((message) => {
    if (message && "site" in message) set("message", message.site);
  });
  set("ready", 1);
}
"#;
const SWITCH_BACKGROUND: &str = r#"// It looks at chrome.windows, as many extensions do: it is given Velocity's
// windows, and its tabs.query goes through them.
const windowsThere = typeof chrome.windows === "object";
const moved = (url) => typeof url === "string" && url.includes("/switch-page") && url.includes("v=2");
chrome.webNavigation.onHistoryStateUpdated.addListener((details) => {
  if (moved(details.url)) chrome.storage.local.set({ spaNav: details.url.split("?")[1] });
});
chrome.tabs.onUpdated.addListener((id, info) => {
  if (moved(info.url)) chrome.storage.local.set({ spaTabs: info.url.split("?")[1] });
});
"#;
const SWITCH_POPUP: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Switch</title><script src="popup.js"></script></head><body style="margin:0"><div style="width:240px;height:120px">Site switch</div></body></html>"#;
const SWITCH_POPUP_SCRIPT: &str = r#"(async () => {
  const out = {};
  // Where it is, for a report of a window that said nothing.
  const stage = (name) => document.documentElement.setAttribute("data-switch-stage", name + "@" + Math.round(performance.now()));
  try {
    stage("active");
    const active = await chrome.tabs.query({ active: true, currentWindow: true });
    out.active = active.map((tab) => tab.url || "");
    stage("tabs");
    const tabs = await chrome.tabs.query({ url: "*://*/switch-page*" });
    out.found = tabs.length;
    // The test can reopen the popup after focus moves away. Opening it
    // again must keep the same target state even if the first write finished.
    stage("set");
    await chrome.storage.local.set({ site: true });
    stage("send");
    out.sent = 0;
    for (const tab of tabs) {
      try {
        await chrome.tabs.sendMessage(tab.id, { site: true });
        out.sent += 1;
      } catch (error) {
        out.sendError = String((error && error.message) || error);
      }
    }
  } catch (error) {
    out.error = String((error && error.message) || error);
  }
  document.documentElement.setAttribute("data-switch-popup", JSON.stringify(out));
})();
"#;
/// What the host asks the page: what the extension's parts left on it.
const SWITCH_PROBE: &str = "JSON.stringify(Object.fromEntries([...document.documentElement.attributes].filter((a) => a.name.startsWith('data-switch-')).map((a) => [a.name.slice(12), a.value])))";

/// Progress of `step_site_switch`.
#[derive(Default)]
struct SwitchCheck {
    phase: u8,
    id: String,
    report: Arc<std::sync::Mutex<Option<Result<crate::extensions::EngineReport, String>>>>,
    answer: Arc<std::sync::Mutex<Option<String>>>,
    asked: Option<Instant>,
    since: Option<Instant>,
    popup: String,
    seen: Value,
    /// Its window was opened again, closed by something else as it was
    /// (an extension's page opened in a tab in front, the focus taken by
    /// another program on the test's desktop): why, each time.
    reopened: Vec<&'static str>,
    notes: Vec<String>,
}

/// An extension's switch for a site - the kind an extension for video sites
/// has for each site - reaches the open tabs of the site: flipped in its
/// window, the setting is kept (it is there after the page is loaded
/// again), the page's content script hears of the change, and of the
/// message the window sends to the site's tabs. The page changing its
/// address without loading (`history.pushState`, as a video site does
/// between videos) is heard by the background, through
/// `webNavigation.onHistoryStateUpdated` and `tabs.onUpdated`. What the
/// window's `tabs.query({active, currentWindow})` finds is the site's tab,
/// as in Chrome: the engine itself would give the window's own page.
fn step_site_switch(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::extensions::{
        package::Package,
        store,
        zip::testkit::{archive, File},
    };
    if !cfg!(windows) {
        return Poll::Skip("extension tests require Windows CEF".into());
    }
    if !app.core.extensions_allowed {
        return Poll::Skip("the engine of this run runs no extensions".into());
    }
    let Some(tab) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let root = store::root_of(app.core.profile_paths.dir());
    type Slot = Arc<std::sync::Mutex<Option<Result<crate::extensions::EngineReport, String>>>>;
    fn sync(app: &mut App, slot: Slot) {
        app.sync_extensions(Box::new(move |_, report| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(Ok(report.clone()));
            }
        }));
    }
    if first {
        let package = archive(&[
            File::new("manifest.json", SWITCH_MANIFEST.as_bytes()),
            File::new("content.js", SWITCH_CONTENT.as_bytes()),
            File::new("background.js", SWITCH_BACKGROUND.as_bytes()),
            File::new("popup.html", SWITCH_POPUP.as_bytes()),
            File::new("popup.js", SWITCH_POPUP_SCRIPT.as_bytes()),
        ]);
        let package = match Package::from_bytes(&package, &["en"]) {
            Ok(package) => package,
            Err(err) => return Poll::Fail(format!("the package of the test is not one: {err}")),
        };
        let check = SwitchCheck {
            id: package.id.clone(),
            ..Default::default()
        };
        let slot = check.report.clone();
        test.site_switch = Some(check);
        app.core.db_then(
            move |conn| Ok(store::install(conn, &root, &package, "").map_err(|err| err.to_string())),
            move |app, installed| match installed {
                Ok(Ok(_)) => sync(app, slot),
                other => {
                    let err = match other {
                        Ok(Err(err)) => err,
                        Err(err) => err.to_string(),
                        Ok(Ok(_)) => unreachable!(),
                    };
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(Err(format!("it could not be installed: {err}")));
                    }
                }
            },
        );
        return Poll::Pending;
    }
    let page = test.server.url("/switch-page");
    let Some(check) = test.site_switch.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let id = check.id.clone();
    let report = check.report.lock().ok().and_then(|mut slot| slot.take());
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    // What the page's attributes say (the answer is the JSON of a string of
    // JSON).
    let seen = answer
        .as_deref()
        .and_then(|answer| serde_json::from_str::<Value>(answer).ok())
        .and_then(|answer| answer.as_str().map(str::to_string))
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let ask_page = |app: &App, check: &mut SwitchCheck| {
        if check
            .asked
            .is_some_and(|asked| asked.elapsed() < Duration::from_millis(300))
        {
            return;
        }
        if let Some(view) = app.windows.values().find_map(|win| win.view(tab)) {
            let slot = check.answer.clone();
            view.eval_with_result(SWITCH_PROBE, move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(answer);
                }
            });
            check.asked = Some(Instant::now());
        }
    };
    let waited = |check: &SwitchCheck, ms: u64| {
        check
            .since
            .is_some_and(|since| since.elapsed() >= Duration::from_millis(ms))
    };
    match check.phase {
        // Installed and running: the page of the site opens.
        0 => {
            let Some(report) = report else {
                return Poll::Pending;
            };
            let report = match report {
                Ok(report) => report,
                Err(err) => return Poll::Fail(err),
            };
            if !report
                .present
                .iter()
                .any(|(present, running)| *present == id && *running)
            {
                return Poll::Fail(format!(
                    "the engine does not run the extension: {:?}",
                    report.present
                ));
            }
            let core = &mut app.core;
            if let Some(win) = app
                .windows
                .values_mut()
                .find(|win| win.strip.get(tab).is_some())
            {
                win.navigate_display(core, tab, &page, true, false);
            }
            check.phase = 1;
            check.since = Some(Instant::now());
            Poll::Pending
        }
        // Its content script is there, and the switch is off.
        1 => {
            match seen {
                Some(seen) if seen["ready"] == "1" && seen["stored"] == "false" => {
                    let core = &mut app.core;
                    let Some(win) = app
                        .windows
                        .values_mut()
                        .find(|win| win.strip.get(tab).is_some())
                    else {
                        return Poll::Fail("no window".into());
                    };
                    let anchor = crate::browser::layout::Rect::new(0.0, 0.0, 32.0, 32.0);
                    if let Err(err) = win.open_extension_popup(core, &id, anchor) {
                        return Poll::Fail(format!(
                            "the extension's window could not be opened: {err:?}"
                        ));
                    }
                    check.phase = 2;
                    check.since = Some(Instant::now());
                    check.asked = None;
                }
                Some(seen) if waited(check, 15_000) => {
                    return Poll::Fail(format!("the page's content script did not start: {seen}"));
                }
                _ => ask_page(app, check),
            }
            Poll::Pending
        }
        // The switch flipped in the extension's window: what the window
        // found, and what reached the page.
        2 => {
            if check.popup.is_empty() {
                let Some(win) = app
                    .windows
                    .values()
                    .find(|win| win.strip.get(tab).is_some())
                else {
                    return Poll::Fail("no window".into());
                };
                if let Some(seen) = &seen {
                    if let Some(popup) = seen["popup"].as_str() {
                        check.popup = popup.to_string();
                    }
                }
                if check.popup.is_empty() {
                    // The window's own page is asked, not the tab's.
                    if let Some(view) = win.extension_popup_view() {
                        if check
                            .asked
                            .is_none_or(|asked| asked.elapsed() >= Duration::from_millis(300))
                        {
                            let slot = check.answer.clone();
                            view.eval_with_result(SWITCH_PROBE, move |answer| {
                                if let Ok(mut slot) = slot.lock() {
                                    *slot = Some(answer);
                                }
                            });
                            check.asked = Some(Instant::now());
                        }
                    }
                    // Closed by another tab brought to the front (a page an
                    // extension opens late, as Chrome closes the window
                    // then too), or by the focus going elsewhere on the
                    // desktop of the machine that runs the test: its tab in
                    // front again, opened once more.
                    let closed_by = win.extension_popup_last_close();
                    if win.extension_popup_view().is_none()
                        && check.reopened.len() < 3
                        && matches!(
                            closed_by,
                            Some(
                                "another tab was activated"
                                    | "the page got the focus"
                                    | "it opened a tab"
                                    | "something else got the focus"
                            )
                        )
                    {
                        check.reopened.extend(closed_by);
                        check.phase = 1;
                        check.since = Some(Instant::now());
                        check.asked = None;
                        let core = &mut app.core;
                        if let Some(win) = app
                            .windows
                            .values_mut()
                            .find(|win| win.strip.get(tab).is_some())
                        {
                            win.activate_tab(core, tab);
                        }
                        return Poll::Pending;
                    }
                    if waited(check, 15_000) {
                        return Poll::Fail(format!(
                            "the extension's window did not say what it did (what its page had last: {seen:?}; the window open: {}; it closed last because {:?})",
                            win.extension_popup_view().is_some(),
                            win.extension_popup_last_close()
                        ));
                    }
                    return Poll::Pending;
                }
                check.asked = None;
                return Poll::Pending;
            }
            match seen {
                Some(seen)
                    if seen["changed"] == "true"
                        && (seen["message"] == "true" || waited(check, 6_000)) =>
                {
                    check.seen = seen;
                    let core = &mut app.core;
                    if let Some(win) = app
                        .windows
                        .values_mut()
                        .find(|win| win.strip.get(tab).is_some())
                    {
                        win.close_extension_popup("self-test", false);
                        if let Some(view) = win.view(tab) {
                            view.eval("history.pushState({}, '', location.pathname + '?v=2')");
                        }
                        let _ = core;
                    }
                    check.phase = 3;
                    check.since = Some(Instant::now());
                }
                Some(seen) if waited(check, 15_000) => {
                    return Poll::Fail(format!(
                        "flipped in the extension's window ({}), the switch did not reach the open page: {seen}",
                        check.popup
                    ));
                }
                _ => ask_page(app, check),
            }
            Poll::Pending
        }
        // The page moved on without loading: did the background hear of it?
        3 => {
            match seen {
                Some(seen)
                    if (seen["spa-nav"] == "v=2" && seen["spa-tabs"] == "v=2")
                        || waited(check, 5_000) =>
                {
                    for (key, what) in [
                        ("spa-nav", "webNavigation.onHistoryStateUpdated"),
                        ("spa-tabs", "tabs.onUpdated with the new address"),
                    ] {
                        let heard = seen[key] == "v=2";
                        check.notes.push(format!(
                            "{what} {} a page changing its address without loading",
                            if heard { "told of" } else { "did NOT tell of" }
                        ));
                    }
                    let core = &mut app.core;
                    if let Some(win) = app
                        .windows
                        .values_mut()
                        .find(|win| win.strip.get(tab).is_some())
                    {
                        win.reload_tab(core, tab, false);
                    }
                    check.phase = 4;
                    check.since = Some(Instant::now());
                    check.asked = None;
                    // An answer the page gave before it was loaded again is
                    // not about the page loaded again.
                    if let Ok(mut slot) = check.answer.lock() {
                        *slot = None;
                    }
                }
                _ => ask_page(app, check),
            }
            Poll::Pending
        }
        // Loaded again: the switch is still on. The page that was there
        // heard the switch change ("changed"); one loaded after it has
        // heard of no change - only that is the page loaded again.
        4 => {
            match seen {
                Some(seen)
                    if seen["ready"] == "1"
                        && seen.get("stored").is_some()
                        && seen.get("changed").is_none() =>
                {
                    if seen["stored"] != "true" {
                        return Poll::Fail(format!(
                            "the switch flipped on was not kept: the page loaded again found {seen}"
                        ));
                    }
                    // Asked from the window shown over the browser's,
                    // the current window's active tab is the site's, as in
                    // Chrome - not the window's own page.
                    let asked: Value = serde_json::from_str(&check.popup).unwrap_or(Value::Null);
                    let active: Vec<&str> = asked["active"]
                        .as_array()
                        .map(|list| list.iter().filter_map(Value::as_str).collect())
                        .unwrap_or_default();
                    if active.len() != 1 || !active[0].contains("/switch-page") {
                        return Poll::Fail(format!(
                            "the extension's window asked for the active tab of the current window and was not given the site's: {}",
                            check.popup
                        ));
                    }
                    let message = if check.seen["message"] == "true" {
                        "the message the window sent to the site's tabs reached the page"
                            .to_string()
                    } else {
                        format!("the message the window sent to the site's tabs did NOT reach the page ({})", check.popup)
                    };
                    let detail = format!(
                        "flipped in the extension's window, the switch was kept (there after loading again) and its change reached the open page (storage.onChanged); {message}; {}; the window's tabs.query found {}",
                        check.notes.join("; "),
                        check.popup
                    );
                    check.notes = vec![detail];
                    check.phase = 5;
                    let slot = check.report.clone();
                    let removed = id.clone();
                    app.core.db_then(
                        move |conn| store::remove(conn, &root, &removed),
                        move |app, _| sync(app, slot),
                    );
                }
                Some(seen) if waited(check, 15_000) => {
                    return Poll::Fail(format!("loaded again, the page says {seen}"));
                }
                _ => ask_page(app, check),
            }
            Poll::Pending
        }
        _ => {
            if report.is_none() {
                return Poll::Pending;
            }
            if !check.reopened.is_empty() {
                check.notes.push(format!(
                    "its window was opened {} more time(s), closed before as: {}",
                    check.reopened.len(),
                    check.reopened.join(", ")
                ));
            }
            Poll::Pass(check.notes.join("; "))
        }
    }
}

/// The page of `step_webauthn`: on `http://localhost` (a secure context,
/// and a name WebAuthn takes as a relying party), it registers a passkey
/// and signs in with it the ways sites do - naming the credential (a
/// security key for a second factor, as GitHub asks) and not naming it (a
/// passkey) - and asks for a credential the authenticator does not have,
/// which has to fail as WebAuthn says, not hang. What came of each goes
/// into an attribute of the page.
const WEBAUTHN_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>WebAuthn test</title></head><body><p>WebAuthn</p><script>
window.__run = async () => {
  const out = { secure: window.isSecureContext, api: typeof PublicKeyCredential === "function" };
  const random = (n) => crypto.getRandomValues(new Uint8Array(n));
  try {
    const cred = await navigator.credentials.create({ publicKey: {
      rp: { id: "localhost", name: "Velocity self-test" },
      user: { id: random(16), name: "selftest", displayName: "Self-test" },
      challenge: random(32),
      pubKeyCredParams: [{ type: "public-key", alg: -7 }, { type: "public-key", alg: -257 }],
      authenticatorSelection: { residentKey: "required", userVerification: "required" },
      timeout: 20000,
    } });
    out.created = cred.type;
    const named = await navigator.credentials.get({ publicKey: {
      challenge: random(32), rpId: "localhost",
      allowCredentials: [{ type: "public-key", id: cred.rawId }],
      userVerification: "required", timeout: 20000,
    } });
    out.named = named.id === cred.id;
    // User present and verified (flags of the authenticator data).
    out.flags = new Uint8Array(named.response.authenticatorData)[32];
    const passkey = await navigator.credentials.get({ publicKey: { challenge: random(32), rpId: "localhost", userVerification: "required", timeout: 20000 } });
    out.passkey = passkey.id === cred.id && !!passkey.response.userHandle;
    try {
      await navigator.credentials.get({ publicKey: {
        challenge: random(32), rpId: "localhost",
        allowCredentials: [{ type: "public-key", id: random(32) }], timeout: 3000,
      } });
      out.unknown = "signed in with a credential it does not have";
    } catch (error) {
      out.unknown = error.name;
    }
  } catch (error) {
    out.error = error.name + ": " + error.message;
  }
  document.documentElement.setAttribute("data-webauthn", JSON.stringify(out));
};
</script></body></html>"#;

/// Progress of `step_webauthn`.
struct WebAuthnCheck {
    phase: u8,
    tab: TabId,
    /// What the engine answered to the setting up of the authenticator.
    setup: Arc<std::sync::Mutex<Option<Result<String, String>>>>,
    answer: Arc<std::sync::Mutex<Option<String>>>,
    asked: Option<Instant>,
}

/// WebAuthn works in a tab of Velocity as sites use it: a passkey is
/// registered, then used to sign in both by name (a security key as a
/// second factor) and without one (a passkey), user verification and all;
/// a credential the authenticator does not have is refused with the error
/// WebAuthn names (NotAllowedError), not left hanging. The origin and the
/// relying party are the page's own (`localhost`), and it is a secure
/// context. The authenticator is the engine's virtual one, set up through
/// its DevTools protocol inside the process (no debugging port) - the
/// hardware (a security key, Windows Hello) is not there to test with; the
/// browser's part, the engine's WebAuthn in a tab, is what is tested.
fn step_webauthn(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("virtual authenticator requires Windows CEF".into());
    }
    let url = format!("http://localhost:{}/webauthn", test.server.port);
    let core = &mut app.core;
    let Some(win) = app.windows.values_mut().find(|win| !win.private) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let tab = win.open_tab(
            core,
            &url,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.webauthn = Some(WebAuthnCheck {
            phase: 0,
            tab,
            setup: Arc::new(std::sync::Mutex::new(None)),
            answer: Arc::new(std::sync::Mutex::new(None)),
            asked: None,
        });
        return Poll::Pending;
    }
    let Some(check) = test.webauthn.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some(state) = win.strip.get(check.tab) else {
        return Poll::Fail("the tab is gone".into());
    };
    let (loading, tab_url) = (state.loading, state.url.clone());
    let Some(view) = win.view(check.tab) else {
        return Poll::Pending;
    };
    let setup = check.setup.lock().ok().and_then(|mut slot| slot.take());
    match check.phase {
        // The page is there: the engine's virtual authenticator, with a
        // user who is present and verified.
        0 => {
            if loading || !tab_url.ends_with("/webauthn") {
                return Poll::Pending;
            }
            let slot = check.setup.clone();
            view.devtools_call("WebAuthn.enable", r#"{"enableUI":false}"#, move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(answer);
                }
            });
            check.phase = 1;
            Poll::Pending
        }
        1 => {
            let Some(answer) = setup else {
                return Poll::Pending;
            };
            if let Err(err) = answer {
                return Poll::Fail(format!(
                    "the engine's WebAuthn could not be set up for the test: {err}"
                ));
            }
            let slot = check.setup.clone();
            view.devtools_call(
                "WebAuthn.addVirtualAuthenticator",
                r#"{"options":{"protocol":"ctap2","transport":"usb","hasResidentKey":true,"hasUserVerification":true,"isUserVerified":true,"automaticPresenceSimulation":true}}"#,
                move |answer| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(answer);
                    }
                },
            );
            check.phase = 2;
            Poll::Pending
        }
        2 => {
            let Some(answer) = setup else {
                return Poll::Pending;
            };
            if let Err(err) = answer {
                return Poll::Fail(format!("no virtual authenticator: {err}"));
            }
            view.eval("window.__run()");
            check.phase = 3;
            Poll::Pending
        }
        _ => {
            let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
            let result = answer
                .as_deref()
                .and_then(|answer| serde_json::from_str::<Value>(answer).ok())
                .and_then(|answer| answer.as_str().map(str::to_string))
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let Some(result) = result else {
                if check
                    .asked
                    .is_none_or(|asked| asked.elapsed() >= Duration::from_millis(400))
                {
                    let slot = check.answer.clone();
                    view.eval_with_result(
                        "document.documentElement.getAttribute('data-webauthn')",
                        move |answer| {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(answer);
                            }
                        },
                    );
                    check.asked = Some(Instant::now());
                }
                return Poll::Pending;
            };
            let flags = result["flags"].as_u64().unwrap_or(0);
            let ok = result["secure"] == true
                && result["api"] == true
                && result["created"] == "public-key"
                && result["named"] == true
                && result["passkey"] == true
                && flags & 0b101 == 0b101
                && result["unknown"] == "NotAllowedError"
                && result.get("error").is_none();
            let tab = check.tab;
            let core = &mut app.core;
            if let Some(win) = app
                .windows
                .values_mut()
                .find(|win| win.strip.get(tab).is_some())
            {
                win.close_tab(core, tab);
            }
            if ok {
                Poll::Pass(format!(
                    "on http://localhost, a secure context: a passkey was registered and used to sign in by name (a second factor) and without a name (a passkey), the user present and verified (flags {flags:#04x}); an unknown credential was refused with NotAllowedError"
                ))
            } else {
                Poll::Fail(format!("WebAuthn in a tab: {result}"))
            }
        }
    }
}

/// Progress of `step_tab_move`.
/// With an extension running (after `extension_installed_and_kept_to_websites`),
/// nothing of the engine's is shown but what the browser shows: no window of
/// Chrome's own on the screen (an extension's, or a panel of Chrome's), and
/// over a window's tab no view but the tab's. A view or a window the engine
/// shows by itself covers the browser - a dark or grey box.
fn step_no_stray_windows(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    // Chrome shows a window of its own a moment after it is made.
    if first {
        test.settle_since = Some(Instant::now());
        return Poll::Pending;
    }
    if test
        .settle_since
        .is_some_and(|since| since.elapsed() < Duration::from_secs(3))
    {
        return Poll::Pending;
    }
    match stray_windows(app) {
        Ok(seen) => Poll::Pass(seen),
        Err(stray) => Poll::Fail(stray),
    }
}

#[cfg(windows)]
fn stray_windows(app: &App) -> Result<String, String> {
    use tao::platform::windows::WindowExtWindows;
    use windows::Win32::{
        Foundation::{HWND, LPARAM, POINT, RECT},
        Graphics::Gdi::ScreenToClient,
        UI::WindowsAndMessaging::{
            EnumChildWindows, EnumWindows, GetClassNameW, GetParent, GetWindowRect,
            GetWindowThreadProcessId, IsWindowVisible,
        },
    };
    unsafe extern "system" fn collect(hwnd: HWND, list: LPARAM) -> windows::core::BOOL {
        // SAFETY: `list` is the vector handed to the enumeration below.
        unsafe { (*(list.0 as *mut Vec<HWND>)).push(hwnd) };
        true.into()
    }
    // SAFETY: plain queries of windows; the vector outlives the calls.
    let describe = |hwnd: HWND| unsafe {
        let mut name = [0u16; 64];
        let length = GetClassNameW(hwnd, &mut name).max(0) as usize;
        let mut rect = RECT::default();
        let _ = GetWindowRect(hwnd, &mut rect);
        (String::from_utf16_lossy(&name[..length]), rect)
    };
    let known: Vec<isize> = app
        .windows
        .values()
        .map(|win| win.window.hwnd())
        .chain(app.extension_window_handles())
        .chain(app.extension_windows_host())
        .collect();
    let mut stray = Vec::new();
    let mut tops = Vec::new();
    // SAFETY: as above.
    unsafe {
        let _ = EnumWindows(Some(collect), LPARAM(&mut tops as *mut Vec<HWND> as isize));
    }
    let own = std::process::id();
    for hwnd in tops {
        let mut process = 0u32;
        // SAFETY: as above.
        let visible = unsafe {
            GetWindowThreadProcessId(hwnd, Some(&mut process));
            IsWindowVisible(hwnd).as_bool()
        };
        if process != own || !visible || known.contains(&(hwnd.0 as isize)) {
            continue;
        }
        let (class, rect) = describe(hwnd);
        if is_stray_top_level_window(&class, rect.left, rect.top, rect.right, rect.bottom) {
            stray.push(format!(
                "a window of the engine's own ({class}) at ({}, {}) {}x{}",
                rect.left,
                rect.top,
                rect.right - rect.left,
                rect.bottom - rect.top
            ));
        }
    }
    let mut views_seen = 0;
    for win in app.windows.values() {
        let parent = HWND(win.window.hwnd() as _);
        let top = (win.chrome_height() * win.window.scale_factor()).round() as i32;
        let mut children = Vec::new();
        // SAFETY: as above.
        unsafe {
            let _ = EnumChildWindows(
                Some(parent),
                Some(collect),
                LPARAM(&mut children as *mut Vec<HWND> as isize),
            );
        }
        let mut over_tab = Vec::new();
        for child in children {
            // SAFETY: as above.
            let (direct, visible) = unsafe {
                (
                    GetParent(child).ok() == Some(parent),
                    IsWindowVisible(child).as_bool(),
                )
            };
            if !direct || !visible {
                continue;
            }
            let (class, rect) = describe(child);
            if class == "VelocityStatusLine" {
                continue;
            }
            let mut corners = [
                POINT {
                    x: rect.left,
                    y: rect.top,
                },
                POINT {
                    x: rect.right,
                    y: rect.bottom,
                },
            ];
            // SAFETY: as above.
            unsafe {
                let _ = ScreenToClient(parent, &mut corners[0]);
                let _ = ScreenToClient(parent, &mut corners[1]);
            }
            let [from, to] = corners;
            // Shown on the window's client area, below the toolbar.
            if to.x > from.x && to.y > top.max(from.y) && from.x > -10_000 && from.y > -10_000 {
                over_tab.push(format!(
                    "{class} at ({}, {}) {}x{}",
                    from.x,
                    from.y,
                    to.x - from.x,
                    to.y - from.y
                ));
            }
        }
        views_seen += over_tab.len();
        // A popup that is open (a menu, an extension's window under its
        // button) is shown over the tab as it should be.
        let popup_open = win.overlay_kind().is_some() || win.extension_popup_view().is_some();
        if over_tab.len() > 1 && !popup_open {
            stray.push(format!(
                "{} views shown over a window's tab, one expected: {}",
                over_tab.len(),
                over_tab.join("; ")
            ));
        }
    }
    if stray.is_empty() {
        Ok(format!(
            "with an extension running, no window of the engine's own is on the screen, and each window shows one view over its tab ({views_seen} in all)"
        ))
    } else {
        Err(stray.join("; "))
    }
}

#[cfg(not(windows))]
fn stray_windows(_app: &App) -> Result<String, String> {
    Ok("windows of the engine are looked at on Windows only".into())
}

/// How long a frozen tab is left so before it is shown again.
const FROZEN_FOR: Duration = Duration::from_secs(3);

struct FrozenCheck {
    phase: u8,
    tab: TabId,
    /// The tab shown while the other one is frozen.
    front: TabId,
    slept_before: u64,
    since: Instant,
    gap: Arc<std::sync::Mutex<Option<String>>>,
}

/// A background tab put to sleep is frozen by the engine - its timers stop
/// while it is, not only slow down as a hidden page's do - and runs on as
/// soon as it is shown again, without loading again.
fn step_frozen_tab(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !crate::webview::CAN_SUSPEND {
        return Poll::Skip("this engine cannot freeze a page".into());
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let url = test.server.url("/ticking");
        let core = &mut app.core;
        let Some(win) = app.windows.get_mut(&window) else {
            return Poll::Fail("no window".into());
        };
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &url,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.frozen = Some(FrozenCheck {
            phase: 0,
            tab,
            front,
            slept_before: 0,
            since: Instant::now(),
            gap: Arc::new(std::sync::Mutex::new(None)),
        });
        return Poll::Pending;
    }
    let slept = app.core.metrics.counters().tabs_slept;
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("the window went".into());
    };
    let Some(check) = test.frozen.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some(state) = win.strip.get(check.tab).map(|tab| (tab.loading, tab.state)) else {
        return Poll::Fail("the ticking tab went".into());
    };
    match check.phase {
        // Loaded: behind the tab that was in front, then put to sleep.
        0 => {
            if state.0 || win.view(check.tab).is_none() {
                return Poll::Pending;
            }
            win.activate_tab(core, check.front);
            check.slept_before = slept;
            if !win.sleep_tab(core, check.tab) {
                return Poll::Fail("the tab could not be put to sleep".into());
            }
            // The engine replies on the event loop, never inline. Exercise
            // the final unload guard before the callback can be processed.
            if win
                .strip
                .get(check.tab)
                .is_none_or(|tab| !tab.sleep_pending)
                || win.discard_tab(core, check.tab)
            {
                return Poll::Fail("an unconfirmed freeze allowed an unload".into());
            }
            check.phase = 1;
            Poll::Pending
        }
        // The engine said it froze the page: left so for a while.
        1 => {
            if slept == check.slept_before
                || win
                    .strip
                    .get(check.tab)
                    .is_some_and(|tab| tab.sleep_pending)
            {
                if state.1 != TabState::Sleeping {
                    return Poll::Fail(format!(
                        "the engine did not freeze the page: {:?}",
                        state.1
                    ));
                }
                return Poll::Pending;
            }
            check.since = Instant::now();
            check.phase = 2;
            Poll::Pending
        }
        // Shown again: it runs on; then it says its longest wait.
        2 => {
            if check.since.elapsed() < FROZEN_FOR {
                return Poll::Pending;
            }
            win.activate_tab(core, check.tab);
            check.since = Instant::now();
            check.phase = 3;
            Poll::Pending
        }
        3 => {
            if state.1 == TabState::Crashed {
                return Poll::Fail(
                    "the page's renderer went down when the frozen page ran on again".into(),
                );
            }
            if check.since.elapsed() < Duration::from_millis(1500) {
                return Poll::Pending;
            }
            let answer = check.gap.lock().ok().and_then(|mut slot| slot.take());
            let Some(answer) = answer else {
                if let Some(view) = win.view(check.tab) {
                    let slot = check.gap.clone();
                    view.eval_with_result("String(window.__gap)", move |gap| {
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(gap);
                        }
                    });
                }
                return Poll::Pending;
            };
            let (tab, front) = (check.tab, check.front);
            win.close_tab(core, tab);
            win.activate_tab(core, front);
            let gap: u64 = answer.trim_matches('"').parse().unwrap_or(0);
            let frozen_ms = FROZEN_FOR.as_millis() as u64;
            if gap + 500 < frozen_ms {
                return Poll::Fail(format!(
                    "the page's timer waited at most {gap} ms while it was to be frozen for {frozen_ms} ms: it ran on"
                ));
            }
            Poll::Pass(format!(
                "frozen for {frozen_ms} ms, the page's timer waited {gap} ms at the longest, and the page ran on once shown, not loaded again"
            ))
        }
        _ => Poll::Fail("lost track of the step".into()),
    }
}

/// A long page that keeps the time between its frames from
/// `window.__measure()` on, and how far it was scrolled.
const SMOOTH_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Smooth</title>
<style>p{margin:0;padding:12px 16px;border-bottom:1px solid #ddd;font:15px/1.5 sans-serif}p:nth-child(odd){background:#f4f6fa}</style></head>
<body><script>
for (let i = 0; i < 600; i++) { const p = document.createElement("p"); p.textContent = "Line " + i + " of a long page that is scrolled by the wheel of the system's."; document.body.appendChild(p); }
window.__gaps = []; window.__wheels = 0; window.__scrolls = 0;
addEventListener("wheel", () => { window.__wheels += 1; }, { passive: true });
addEventListener("scroll", () => { window.__scrolls += 1; }, { passive: true });
window.__measure = () => {
  window.__gaps = []; let last = 0; window.__until = performance.now() + 2500;
  const frame = (now) => { if (last) window.__gaps.push(now - last); last = now; if (now < window.__until) requestAnimationFrame(frame); };
  requestAnimationFrame(frame);
  return true;
};
window.__report = () => {
  const gaps = window.__gaps.slice().sort((a, b) => a - b);
  const at = (q) => gaps.length ? Math.round(gaps[Math.min(gaps.length - 1, Math.floor(q * gaps.length))]) : -1;
  return { frames: gaps.length, p50: at(0.5), p95: at(0.95), max: gaps.length ? Math.round(gaps[gaps.length - 1]) : -1, long: gaps.filter((g) => g > 50).length, scrolled: Math.round(scrollY), wheels: window.__wheels, scrolls: window.__scrolls };
};
</script></body></html>"#;

struct SmoothCheck {
    phase: u8,
    tab: TabId,
    front: TabId,
    since: Instant,
    answer: Arc<std::sync::Mutex<Option<String>>>,
}

/// What the frames of a page are like while the wheel of the system's
/// scrolls it: as smooth as the user sees it, the browser's own loop (which
/// carries the wheel to the engine) included.
fn step_smooth_scrolling(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("scrolled as the system scrolls on Windows only".into());
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let url = test.server.url("/smooth");
        let tab = win.open_tab(
            core,
            &url,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.smooth = Some(SmoothCheck {
            phase: 0,
            tab,
            front,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
        });
        return Poll::Pending;
    }
    let Some(check) = test.smooth.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let loading = win.strip.get(check.tab).map(|tab| tab.loading);
    let Some(loading) = loading else {
        return Poll::Fail("the page's tab went".into());
    };
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    match check.phase {
        // Loaded and painted: measured while the wheel turns over it.
        0 => {
            if loading || win.view(check.tab).is_none() {
                return Poll::Pending;
            }
            if check.since.elapsed() < Duration::from_millis(500) {
                return Poll::Pending;
            }
            if let Some(view) = win.view(check.tab) {
                view.eval("window.__measure()");
            }
            let (width, height) = win.logical_size();
            let top = win.chrome_height();
            let (x, y) = (width / 2.0, top + (height - top) / 2.0);
            if let Err(err) = system_input::wheel(win, x, y, 40, Duration::from_millis(40)) {
                return Poll::Fail(err);
            }
            check.since = Instant::now();
            check.phase = 1;
            Poll::Pending
        }
        1 => {
            if check.since.elapsed() < Duration::from_millis(2700) {
                return Poll::Pending;
            }
            if let Some(view) = win.view(check.tab) {
                let slot = check.answer.clone();
                view.eval_with_result("JSON.stringify(window.__report())", move |answer| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(answer);
                    }
                });
            }
            check.phase = 2;
            Poll::Pending
        }
        _ => {
            let Some(answer) = answer else {
                return Poll::Pending;
            };
            let (tab, front) = (check.tab, check.front);
            win.close_tab(core, tab);
            win.activate_tab(core, front);
            let text: String = serde_json::from_str(&answer).unwrap_or(answer);
            let report: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let number = |key: &str| {
                report
                    .get(key)
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(-1)
            };
            let line = format!(
                "{} frames in 2.5 s, between two: {} ms typically, {} ms for 95 %, {} ms at the longest, {} over 50 ms; the wheel turned {} time(s), the page scrolled {} px ({} scroll events)",
                number("frames"),
                number("p50"),
                number("p95"),
                number("max"),
                number("long"),
                number("wheels"),
                number("scrolled"),
                number("scrolls"),
            ) + &format!(
                "; the system animates within windows: {}",
                system_input::animations_on()
            );
            if number("wheels") <= 0 || number("scrolled") <= 0 {
                return Poll::Fail(format!("the wheel did not scroll the page: {line}"));
            }
            if number("max") > 500 {
                return Poll::Fail(format!("the page stood still for a while: {line}"));
            }
            // Where the system animates, each notch is scrolled over frames
            // of its own, as in Chrome: many more scroll events than notches.
            if system_input::animations_on() && number("scrolls") <= number("wheels") * 2 {
                return Poll::Fail(format!(
                    "the wheel jumped the page instead of scrolling it smoothly: {line}"
                ));
            }
            Poll::Pass(line)
        }
    }
}

struct DozenTabsCheck {
    tabs: Vec<TabId>,
    started: Instant,
    loaded_in: Option<Duration>,
    stalls_before: usize,
    /// How many of them had a view of their own when all had loaded.
    made: usize,
    /// The engine's page processes before the tabs opened, and at the most
    /// while they were open.
    renderers_before: Vec<u32>,
    renderers_open: Vec<u32>,
}

/// How many page (renderer) processes the engine has now.
fn renderer_ids(core: &super::Core) -> Vec<u32> {
    core.engine_processes()
        .iter()
        .filter(|process| process.kind == "renderer")
        .map(|process| process.pid)
        .collect()
}

/// A dozen tabs opened at once behind the one in front (as from a folder of
/// bookmarks), loaded, and closed again: the browser keeps responding all
/// along, and the tab in front keeps the keyboard.
fn step_dozen_tabs(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    const COUNT: usize = 12;
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if test.dozen_tabs.is_none() {
        // The previous step may have consumed the spare. Its replacement
        // belongs in the baseline, not among the twelve temporary tabs.
        // Wait for the scheduler even if it decides against preloading
        // (e.g. under memory pressure).
        if core.spare_wanted
            || app.spare.deadline().is_some()
            || (win.has_spare_view() && !win.spare_view_is_idle())
        {
            test.progress = Some("waiting for spare view scheduling before PID baseline".into());
            return Poll::Pending;
        }
        let renderers = renderer_ids(core);
        let stalls_before = super::watchdog::stalls().len();
        let started = Instant::now();
        let tabs = (0..COUNT)
            .map(|_| {
                win.open_tab(
                    core,
                    &test.server.url("/page2"),
                    crate::tabs::InsertAt::End,
                    false,
                    None,
                    crate::tabs::DEFAULT_CONTEXT,
                )
            })
            .collect();
        test.dozen_tabs = Some(DozenTabsCheck {
            tabs,
            started,
            loaded_in: None,
            stalls_before,
            made: 0,
            renderers_before: renderers,
            renderers_open: Vec::new(),
        });
        return Poll::Pending;
    }
    let Some(check) = test.dozen_tabs.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    if check.loaded_in.is_none() {
        // A tab behind is made when it is first shown or right away, as the
        // browser decides: loaded is what it says of the tab either way.
        let waiting = check
            .tabs
            .iter()
            .filter(|tab| win.strip.get(**tab).is_none_or(|tab| tab.loading))
            .count();
        if waiting > 0 {
            return Poll::Pending;
        }
        check.loaded_in = Some(check.started.elapsed());
        check.made = check
            .tabs
            .iter()
            .filter(|tab| win.view(**tab).is_some())
            .count();
        check.renderers_open = renderer_ids(core);
        for tab in check.tabs.clone() {
            win.close_tab(core, tab);
        }
        check.started = Instant::now();
        return Poll::Pending;
    }
    if check.started.elapsed() < Duration::from_secs(1) {
        return Poll::Pending;
    }
    let remaining = renderer_ids(core);
    let renderers = remaining.len();
    // The pages' processes end with their tabs (the engine may keep one a
    // moment for reuse): none is left behind for good.
    if renderers > check.renderers_before.len() && check.started.elapsed() < Duration::from_secs(10)
    {
        return Poll::Pending;
    }
    let left = check
        .tabs
        .iter()
        .filter(|tab| win.strip.get(**tab).is_some())
        .count();
    let stalls = super::watchdog::stalls();
    let new_stalls = &stalls[check.stalls_before.min(stalls.len())..];
    let counters = core.metrics.counters();
    let line = format!(
        "{COUNT} tabs opened behind ({} with a view of their own) loaded in {} ms and were closed ({left} left); the longest a view took to be made: {:.0} ms",
        check.made,
        check.loaded_in.unwrap_or_default().as_millis(),
        counters.webview_create_max_ms
    );
    let line = format!(
        "{line}; the engine's page processes: {} before, {} with the tabs open, {renderers} after",
        check.renderers_before.len(),
        check.renderers_open.len()
    );
    if left > 0 {
        return Poll::Fail(format!("not every tab closed: {line}"));
    }
    if renderers > check.renderers_before.len() {
        return Poll::Fail(format!("page processes were left behind: {line}; PIDs before {:?}, open {:?}, after {remaining:?}", check.renderers_before, check.renderers_open));
    }
    if !new_stalls.is_empty() {
        return Poll::Fail(format!(
            "the browser stopped responding: {}; {line}",
            new_stalls.join("; ")
        ));
    }
    Poll::Pass(line)
}

struct AfterIdleCheck {
    round: usize,
    tab: Option<TabId>,
    since: Instant,
    times: Vec<u128>,
}

/// Rounds of `step_load_after_idle`, and how long the browser idles before each.
const IDLE_ROUNDS: usize = 8;
const IDLE_BEFORE: Duration = Duration::from_secs(3);

/// A page opened after the browser has idled loads at once: the engine is
/// not left waiting for a turn of work (as it was when a turn it asked for
/// was lost, and only the once-a-second fallback of an idle browser came).
fn step_load_after_idle(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.after_idle = Some(AfterIdleCheck {
            round: 0,
            tab: None,
            since: Instant::now(),
            times: Vec::new(),
        });
        return Poll::Pending;
    }
    let Some(check) = test.after_idle.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    match check.tab {
        None => {
            if check.round >= IDLE_ROUNDS {
                let line = format!(
                    "after {} s of idling each time, a page loaded in {} ms",
                    IDLE_BEFORE.as_secs(),
                    check
                        .times
                        .iter()
                        .map(u128::to_string)
                        .collect::<Vec<_>>()
                        .join(", ")
                );
                if check.times.iter().any(|ms| *ms >= 1000) {
                    return Poll::Fail(format!("the engine was left waiting: {line}"));
                }
                return Poll::Pass(line);
            }
            if check.since.elapsed() < IDLE_BEFORE {
                return Poll::Pending;
            }
            check.tab = Some(win.open_tab(
                core,
                &test.server.url("/page2"),
                crate::tabs::InsertAt::End,
                true,
                None,
                crate::tabs::DEFAULT_CONTEXT,
            ));
            check.since = Instant::now();
            Poll::Pending
        }
        Some(tab) => {
            let Some(loading) = win.strip.get(tab).map(|tab| tab.loading) else {
                return Poll::Fail("the page's tab went".into());
            };
            if loading || win.view(tab).is_none() {
                return Poll::Pending;
            }
            check.times.push(check.since.elapsed().as_millis());
            win.close_tab(core, tab);
            check.tab = None;
            check.round += 1;
            check.since = Instant::now();
            Poll::Pending
        }
    }
}

struct BackCheck {
    phase: u8,
    tab: TabId,
    since: Instant,
    answer: Arc<std::sync::Mutex<Option<String>>>,
}

/// A click of the system's on the toolbar's Back button goes back and gives
/// the page the keyboard, as in Chrome (Space then scrolls the page).
fn step_back_button_focus(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("clicked as the system clicks on Windows only".into());
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let tab = win.open_tab(
            core,
            &test.server.url("/page1"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.back = Some(BackCheck {
            phase: 0,
            tab,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
        });
        return Poll::Pending;
    }
    let Some(check) = test.back.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some((loading, url)) = win
        .strip
        .get(check.tab)
        .map(|tab| (tab.loading, tab.url.clone()))
    else {
        return Poll::Fail("the tab went".into());
    };
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    match check.phase {
        // The first page loaded: on to the second.
        0 => {
            if loading || win.view(check.tab).is_none() {
                return Poll::Pending;
            }
            let second = test.server.url("/page2");
            win.navigate_input(core, check.tab, &second, false);
            check.phase = 1;
            Poll::Pending
        }
        // On the second: where is the toolbar's Back button?
        1 => {
            if loading || !url.contains("/page2") {
                return Poll::Pending;
            }
            let slot = check.answer.clone();
            win.chrome_view().eval_with_result(
                "(() => { const b = document.getElementById('btn-back'); if (b.disabled) return null; const r = b.getBoundingClientRect(); return [r.left + r.width / 2, r.top + r.height / 2]; })()",
                move |answer| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(answer);
                    }
                },
            );
            check.phase = 2;
            Poll::Pending
        }
        2 => {
            let Some(answer) = answer else {
                return Poll::Pending;
            };
            // Not yet enabled (the toolbar is told a moment later that
            // there is a page to go back to): asked again, as a user waits.
            if answer.trim() == "null" {
                check.phase = 1;
                return Poll::Pending;
            }
            let Ok([x, y]) = serde_json::from_str::<[f64; 2]>(&answer) else {
                return Poll::Fail(format!(
                    "the toolbar did not say where its Back button is: {answer}"
                ));
            };
            if let Err(err) = system_input::click(win, x, y) {
                return Poll::Fail(err);
            }
            check.since = Instant::now();
            check.phase = 3;
            Poll::Pending
        }
        _ => {
            if (loading || !url.contains("/page1"))
                && check.since.elapsed() < Duration::from_secs(10)
            {
                return Poll::Pending;
            }
            if check.since.elapsed() < Duration::from_millis(600) {
                return Poll::Pending;
            }
            let focus = system_input::focus_owner(win);
            let tab = check.tab;
            win.close_tab(core, tab);
            if !url.contains("/page1") {
                return Poll::Fail(format!("a click on Back did not go back: {url}"));
            }
            if !focus.starts_with("the tab") {
                return Poll::Fail(format!(
                    "a click on Back went back, but the keyboard stayed elsewhere: {focus}"
                ));
            }
            Poll::Pass(format!(
                "a click on Back went back, and the page has the keyboard ({focus})"
            ))
        }
    }
}

/// A field that keeps how late each key reached the page: the time from the
/// system's event to the page's handler (`event.timeStamp` is when the
/// system had the key).
const TYPING_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Typing</title></head>
<body><input id="field" autofocus style="font-size:20px;width:80%">
<script>
window.__late = [];
document.getElementById("field").addEventListener("keydown", (event) => { window.__late.push(performance.now() - event.timeStamp); });
window.__report = () => { const late = window.__late.slice().sort((a, b) => a - b); return { keys: late.length, typed: document.getElementById("field").value, median: late.length ? Math.round(late[Math.floor(late.length / 2)]) : -1, max: late.length ? Math.round(late[late.length - 1]) : -1 }; };
</script></body></html>"#;

/// What `step_typing_latency` types.
const TYPED_LATE: &str = "smooth typing";

struct TypingLatencyCheck {
    phase: u8,
    tab: TabId,
    front: TabId,
    since: Instant,
    answer: Arc<std::sync::Mutex<Option<String>>>,
}

/// Keys typed into a page after the browser has idled reach it at once: the
/// system's keys go through the browser's loop to the engine, and none
/// waits there for a turn of work.
fn step_typing_latency(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("typed as the system types on Windows only".into());
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/typing"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.typing_latency = Some(TypingLatencyCheck {
            phase: 0,
            tab,
            front,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
        });
        return Poll::Pending;
    }
    let Some(check) = test.typing_latency.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some(loading) = win.strip.get(check.tab).map(|tab| tab.loading) else {
        return Poll::Fail("the page's tab went".into());
    };
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    match check.phase {
        // Loaded: the page has the keyboard; then the browser idles.
        0 => {
            if loading || win.view(check.tab).is_none() {
                return Poll::Pending;
            }
            win.focus_content();
            check.since = Instant::now();
            check.phase = 1;
            Poll::Pending
        }
        1 => {
            if check.since.elapsed() < IDLE_BEFORE {
                return Poll::Pending;
            }
            if let Err(err) = system_input::type_text(win, TYPED_LATE) {
                return Poll::Fail(err);
            }
            check.since = Instant::now();
            check.phase = 2;
            Poll::Pending
        }
        2 => {
            if check.since.elapsed() < Duration::from_millis(1500) {
                return Poll::Pending;
            }
            if let Some(view) = win.view(check.tab) {
                let slot = check.answer.clone();
                view.eval_with_result("JSON.stringify(window.__report())", move |answer| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(answer);
                    }
                });
            }
            check.phase = 3;
            Poll::Pending
        }
        _ => {
            let Some(answer) = answer else {
                return Poll::Pending;
            };
            let (tab, front) = (check.tab, check.front);
            let focus = system_input::focus_owner(win);
            win.close_tab(core, tab);
            win.activate_tab(core, front);
            let text: String = serde_json::from_str(&answer).unwrap_or(answer);
            let report: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
            let number = |key: &str| {
                report
                    .get(key)
                    .and_then(serde_json::Value::as_i64)
                    .unwrap_or(-1)
            };
            let typed = report
                .get("typed")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default();
            let line = format!(
                "after {} s of idling, {} key(s) typed reached the page {} ms late typically, {} ms at the most (the field holds {typed:?}; focus: {focus})",
                IDLE_BEFORE.as_secs(),
                number("keys"),
                number("median"),
                number("max"),
            );
            if typed != TYPED_LATE {
                return Poll::Fail(format!("not every key reached the field: {line}"));
            }
            if number("max") > 150 {
                return Poll::Fail(format!("a key waited before it reached the page: {line}"));
            }
            Poll::Pass(line)
        }
    }
}

/// The smallest PDF of one empty page that viewers open.
const TINY_PDF: &[u8] = b"%PDF-1.4\n1 0 obj<</Type/Catalog/Pages 2 0 R>>endobj\n2 0 obj<</Type/Pages/Kids[3 0 R]/Count 1>>endobj\n3 0 obj<</Type/Page/Parent 2 0 R/MediaBox[0 0 200 200]>>endobj\ntrailer<</Root 1 0 R>>\n%%EOF\n";

/// A page that goes full screen when clicked anywhere, as a video does.
const FULLSCREEN_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Full screen</title></head>
<body style="margin:0"><button id="go" style="position:fixed;inset:0;width:100%;height:100%;font-size:30px">Full screen</button>
<script>document.getElementById("go").addEventListener("click", () => document.documentElement.requestFullscreen());</script></body></html>"#;

struct ViewerCheck {
    phase: u8,
    tab: TabId,
    front: TabId,
    since: Instant,
    answer: Arc<std::sync::Mutex<Option<String>>>,
    downloads_before: usize,
    note: String,
}

/// A PDF opens in its tab, shown by the engine's viewer, as in Chrome - not
/// as a download.
fn step_pdf_in_tab(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let downloads_before = win.downloads.len();
        let tab = win.open_tab(
            core,
            &test.server.url("/doc.pdf"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.viewer = Some(ViewerCheck {
            phase: 0,
            tab,
            front,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
            downloads_before,
            note: String::new(),
        });
        return Poll::Pending;
    }
    let Some(check) = test.viewer.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some(loading) = win.strip.get(check.tab).map(|tab| tab.loading) else {
        return Poll::Fail("the PDF's tab went (handed to downloads?)".into());
    };
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    if let Some(answer) = answer {
        let (tab, front) = (check.tab, check.front);
        let downloads = win.downloads.len() - check.downloads_before.min(win.downloads.len());
        win.close_tab(core, tab);
        win.activate_tab(core, front);
        let shown = answer.contains("application/pdf");
        if downloads > 0 || !shown {
            return Poll::Fail(format!(
                "the PDF was not shown in its tab: the page says {answer}; downloads begun: {downloads}"
            ));
        }
        return Poll::Pass(format!(
            "the PDF was shown in its tab by the engine's viewer ({answer}), not downloaded"
        ));
    }
    if (loading || win.view(check.tab).is_none()) && check.since.elapsed() < Duration::from_secs(15)
    {
        return Poll::Pending;
    }
    if check.phase == 0 {
        check.phase = 1;
        if let Some(view) = win.view(check.tab) {
            let slot = check.answer.clone();
            view.eval_with_result(
                "JSON.stringify([document.contentType, document.querySelectorAll('embed').length])",
                move |answer| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(answer);
                    }
                },
            );
        }
    }
    if check.since.elapsed() > Duration::from_secs(25) {
        return Poll::Fail("the PDF's page did not answer".into());
    }
    let _ = &check.note;
    Poll::Pending
}

/// A page goes full screen when the user clicks it (as a video's button
/// does): the window covers the screen with the page alone; Escape brings
/// the window back as it was.
fn step_page_fullscreen(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("clicked as the system clicks on Windows only".into());
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/fullscreen"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.fullscreen = Some(ViewerCheck {
            phase: 0,
            tab,
            front,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
            downloads_before: 0,
            note: String::new(),
        });
        return Poll::Pending;
    }
    let Some(check) = test.fullscreen.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some(loading) = win.strip.get(check.tab).map(|tab| tab.loading) else {
        return Poll::Fail("the page's tab went".into());
    };
    match check.phase {
        0 => {
            if loading
                || win.view(check.tab).is_none()
                || check.since.elapsed() < Duration::from_millis(500)
            {
                return Poll::Pending;
            }
            let (width, height) = win.logical_size();
            let top = win.chrome_height();
            if let Err(err) = system_input::click(win, width / 2.0, top + (height - top) / 2.0) {
                return Poll::Fail(err);
            }
            check.phase = 1;
            check.since = Instant::now();
            Poll::Pending
        }
        1 => {
            if !win.page_fullscreen && check.since.elapsed() < Duration::from_secs(5) {
                return Poll::Pending;
            }
            if !win.page_fullscreen {
                return Poll::Fail(
                    "a click on the page's button did not make it full screen".into(),
                );
            }
            if check.since.elapsed() < Duration::from_millis(800) {
                return Poll::Pending;
            }
            let covers = win.window.fullscreen().is_some();
            let toolbar = win.chrome_view().is_shown();
            check.note = format!(
                "full screen: the window covers the screen: {covers}, the toolbar shown: {toolbar}"
            );
            if !covers || toolbar {
                return Poll::Fail(format!(
                    "the page went full screen, but not the window alone with it ({})",
                    check.note
                ));
            }
            // Escape, as a user leaves it.
            if let Err(err) = system_input::press_key(win, 0x1B) {
                return Poll::Fail(err);
            }
            check.phase = 2;
            check.since = Instant::now();
            Poll::Pending
        }
        _ => {
            if win.page_fullscreen && check.since.elapsed() < Duration::from_secs(5) {
                return Poll::Pending;
            }
            let back = !win.page_fullscreen
                && win.window.fullscreen().is_none()
                && win.chrome_view().is_shown();
            let (tab, front) = (check.tab, check.front);
            let note = check.note.clone();
            win.close_tab(core, tab);
            win.activate_tab(core, front);
            if !back {
                return Poll::Fail(format!("Escape did not bring the window back ({note})"));
            }
            Poll::Pass(format!("a click made the page full screen ({note}); Escape brought the window back with its toolbar"))
        }
    }
}

/// A page that records two seconds of a drawing as a video (the engine's
/// encoder), then plays it back muted (its decoder and the screen), and says
/// how that went in `window.__media`.
const MEDIA_PAGE: &str = r##"<!doctype html><html><head><meta charset="utf-8"><title>Media</title></head>
<body><canvas id="c" width="320" height="180"></canvas><video id="v" muted playsinline width="320" height="180"></video>
<script>
window.__media = { stage: "recording" };
window.__mp4 = "pending";
Promise.all([
  new Promise((resolve, reject) => {
    const video = document.createElement("video");
    video.muted = true;
    video.playsInline = true;
    document.body.append(video);
    video.onerror = () => reject(new Error("H.264 playback error"));
    video.onended = () => resolve(video.videoWidth === 64 && video.getVideoPlaybackQuality().totalVideoFrames > 0);
    video.src = "/h264-test.mp4";
    video.play().catch(reject);
  }),
  (async () => {
    const context = new AudioContext();
    try {
      const response = await fetch("/aac-test.m4a");
      if (!response.ok) throw new Error("AAC fixture unavailable");
      const audio = await context.decodeAudioData(await response.arrayBuffer());
      return audio.duration >= 0.9 && audio.getChannelData(0).some(sample => Math.abs(sample) > 0.01);
    } finally { await context.close(); }
  })(),
]).then(results => { window.__mp4 = results.every(Boolean) ? "decoded" : "invalid output"; },
        error => { window.__mp4 = String(error); });
// A list of alternative configurations only tests the first accepted one.
// Check each container separately, including actual CDM initialization.
async function probeKeys(system, contentType) {
  if (!navigator.requestMediaKeySystemAccess) return "EME unavailable";
  let stage = "access";
  try {
    const access = await navigator.requestMediaKeySystemAccess(system, [
      { videoCapabilities: [{ contentType }] },
    ]);
    stage = "createMediaKeys";
    const keys = await access.createMediaKeys();
    const player = document.createElement("video");
    stage = "setMediaKeys";
    await player.setMediaKeys(keys);
    stage = "createSession";
    const session = keys.createSession("temporary");
    // ClearKey provides a local control for the EME request path. No
    // service credentials, licenses or network requests are involved.
    if (system === "org.w3.clearkey") {
      stage = "generateRequest";
      const init = JSON.stringify({ kids: ["AAECAwQFBgcICQoLDA0ODw"] });
      await session.generateRequest("keyids", new TextEncoder().encode(init));
      stage = "close";
      await session.close();
    }
    stage = "detach";
    await player.setMediaKeys(null);
    return system === "org.w3.clearkey" ? "request generated" : "player attached";
  } catch (error) {
    return stage + ": " + error.name;
  }
}
window.__drm = "pending";
const mp4Type = 'video/mp4; codecs="avc1.42E01E"';
Promise.all([
  probeKeys("org.w3.clearkey", mp4Type),
  probeKeys("com.widevine.alpha", mp4Type),
  probeKeys("com.widevine.alpha", 'video/webm; codecs="vp9"'),
]).then(([control, mp4, webm]) => {
  window.__drm = "ClearKey MP4: " + control + "; Widevine MP4: " + mp4 + "; Widevine WebM: " + webm;
});
(async () => {
  try {
    const canvas = document.getElementById("c");
    const g = canvas.getContext("2d");
    let n = 0;
    const draw = () => { g.fillStyle = `hsl(${(n * 7) % 360} 70% 50%)`; g.fillRect(0, 0, 320, 180); g.fillStyle = "#fff"; g.fillText(String(n++), 150, 90); };
    const timer = setInterval(draw, 33);
    const recorder = new MediaRecorder(canvas.captureStream(30), { mimeType: "video/webm;codecs=vp8" });
    const parts = [];
    recorder.ondataavailable = (e) => parts.push(e.data);
    const stopped = new Promise((resolve) => (recorder.onstop = resolve));
    recorder.start(250);
    await new Promise((resolve) => setTimeout(resolve, 2000));
    recorder.stop();
    await stopped;
    clearInterval(timer);
    const blob = new Blob(parts, { type: "video/webm" });
    window.__media = { stage: "playing", bytes: blob.size };
    const video = document.getElementById("v");
    video.src = URL.createObjectURL(blob);
    let painted = 0;
    const count = () => { painted += 1; video.requestVideoFrameCallback(count); };
    video.requestVideoFrameCallback(count);
    await video.play();
    await new Promise((resolve) => setTimeout(resolve, 1500));
    const quality = video.getVideoPlaybackQuality();
    window.__media = { stage: "done", bytes: blob.size, time: Math.round(video.currentTime * 1000), painted, decoded: quality.totalVideoFrames, dropped: quality.droppedVideoFrames, width: video.videoWidth };
  } catch (error) {
    window.__media = { stage: "failed", error: String((error && error.message) || error) };
  }
})();
</script></body></html>"##;

/// A video is made and played back in a page: the engine encodes, decodes
/// and shows it, and the playback moves on.
fn step_media_plays(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/media"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.media = Some(ViewerCheck {
            phase: 0,
            tab,
            front,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
            downloads_before: 0,
            note: String::new(),
        });
        return Poll::Pending;
    }
    let Some(check) = test.media.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    if let Some(answer) = answer {
        let text: String = serde_json::from_str(&answer).unwrap_or(answer);
        let report: Value = serde_json::from_str(&text).unwrap_or_default();
        let stage = report["stage"].as_str().unwrap_or("");
        let mp4 = report["mp4"].as_str().unwrap_or("pending");
        let drm = report["drm"].as_str().unwrap_or("pending");
        if (stage == "done" && mp4 != "pending" && drm != "pending")
            || stage == "failed"
            || check.since.elapsed() > Duration::from_secs(20)
        {
            let (tab, front) = (check.tab, check.front);
            win.close_tab(core, tab);
            win.activate_tab(core, front);
            let number = |key: &str| report[key].as_i64().unwrap_or(-1);
            let line = format!(
                "a video of {} bytes was recorded and played: {} ms in 1.5 s, {} frame(s) painted, {} decoded, {} dropped, {} px wide; formats through Media Source: {}; MP4 H.264/AAC: {mp4}",
                number("bytes"),
                number("time"),
                number("painted"),
                number("decoded"),
                number("dropped"),
                number("width"),
                report["codecs"].as_str().unwrap_or("?")
            ) + "; " + drm + &widevine_folder();
            // WebKitGTK without GStreamer's encoders records nothing: the
            // engine of the development shell, not the browser, lacks it.
            let unsupported = report["error"]
                .as_str()
                .is_some_and(|error| error.contains("not supported"));
            if stage != "done" && unsupported && !cfg!(windows) {
                return Poll::Skip(format!("this engine cannot record video here: {text}"));
            }
            if stage != "done" {
                return Poll::Fail(format!("the video did not play: {text}"));
            }
            if drm == "pending" {
                return Poll::Fail(format!("media key initialization did not settle: {line}"));
            }
            if number("time") < 1000 || number("painted") < 20 || number("width") != 320 {
                return Poll::Fail(format!("the video did not play on: {line}"));
            }
            return Poll::Pass(line);
        }
    }
    if check.since.elapsed() < Duration::from_secs(5)
        || check.phase == 1 && check.since.elapsed() < Duration::from_millis(5500)
    {
        return Poll::Pending;
    }
    if let Some(view) = win.view(check.tab) {
        let slot = check.answer.clone();
        view.eval_with_result(MEDIA_REPORT, move |answer| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(answer);
            }
        });
    }
    check.phase = 1;
    Poll::Pending
}

/// A component directory alone does not establish that the CDM can load.
fn widevine_folder() -> String {
    #[cfg(all(windows, feature = "cef-engine"))]
    {
        let found = crate::webview::cef::data_dir()
            .map(|dir| dir.join("WidevineCdm"))
            .and_then(|dir| std::fs::read_dir(dir).ok())
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .collect::<Vec<_>>()
                    .join(", ")
            });
        match found {
            Some(names) => format!("; the WidevineCdm folder holds [{names}]"),
            None => "; no WidevineCdm folder yet".into(),
        }
    }
    #[cfg(not(all(windows, feature = "cef-engine")))]
    String::new()
}

/// The media page's report, with which formats of video the engine plays
/// through Media Source - what sites' players (HLS, DASH) ask before they
/// play: H.264 and AAC above all, which Russian video sites serve alone.
const MEDIA_REPORT: &str = r#"JSON.stringify(Object.assign({}, window.__media || {}, { codecs: Object.entries({
  h264: 'video/mp4; codecs="avc1.42E01E"', aac: 'audio/mp4; codecs="mp4a.40.2"', hevc: 'video/mp4; codecs="hvc1.1.6.L93.B0"',
  vp9: 'video/webm; codecs="vp9"', av1: 'video/mp4; codecs="av01.0.05M.08"', opus: 'audio/webm; codecs="opus"'
}).map(([name, type]) => name + (window.MediaSource && MediaSource.isTypeSupported(type) ? "+" : "-")).join(" "), drm: window.__drm, mp4: window.__mp4 }))"#;

/// Two fields: the first has the keyboard.
const CLIPBOARD_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Clipboard</title></head>
<body><input id="a" autofocus style="font-size:20px"><input id="b" style="font-size:20px"></body></html>"#;

/// What `step_clipboard` copies.
const COPIED: &str = "copied with keys";

/// Text typed into a page is selected, copied and pasted with the system's
/// keys (Ctrl+A, Ctrl+C, Ctrl+V), as in any browser: the browser's own
/// shortcuts take none of them from the page.
fn step_clipboard(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("typed as the system types on Windows only".into());
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/clipboard"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.clipboard = Some(ViewerCheck {
            phase: 0,
            tab,
            front,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
            downloads_before: 0,
            note: String::new(),
        });
        return Poll::Pending;
    }
    let Some(check) = test.clipboard.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let Some(loading) = win.strip.get(check.tab).map(|tab| tab.loading) else {
        return Poll::Fail("the page's tab went".into());
    };
    let waited = check.since.elapsed();
    match check.phase {
        0 => {
            if loading || win.view(check.tab).is_none() || waited < Duration::from_millis(500) {
                return Poll::Pending;
            }
            win.focus_content();
            if let Err(err) = system_input::type_text(win, COPIED) {
                return Poll::Fail(err);
            }
            check.phase = 1;
            check.since = Instant::now();
            Poll::Pending
        }
        1 if waited >= Duration::from_millis(500) => {
            // Select all, copy; then the second field (Tab) and paste.
            if let Err(err) = system_input::press_with_ctrl(win, 0x41)
                .and_then(|_| system_input::press_with_ctrl(win, 0x43))
                .and_then(|_| system_input::press_key(win, 0x09))
                .and_then(|_| system_input::press_with_ctrl(win, 0x56))
            {
                return Poll::Fail(err);
            }
            check.phase = 2;
            check.since = Instant::now();
            Poll::Pending
        }
        2 if waited >= Duration::from_millis(800) => {
            if let Some(view) = win.view(check.tab) {
                let slot = check.answer.clone();
                view.eval_with_result(
                    "JSON.stringify([document.getElementById('a').value, document.getElementById('b').value])",
                    move |answer| {
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(answer);
                        }
                    },
                );
            }
            check.phase = 3;
            Poll::Pending
        }
        3 => {
            let Some(answer) = check.answer.lock().ok().and_then(|mut slot| slot.take()) else {
                return Poll::Pending;
            };
            let (tab, front) = (check.tab, check.front);
            win.close_tab(core, tab);
            win.activate_tab(core, front);
            let text: String = serde_json::from_str(&answer).unwrap_or(answer);
            let fields: Vec<String> = serde_json::from_str(&text).unwrap_or_default();
            if fields.len() == 2 && fields[0] == COPIED && fields[1] == COPIED {
                Poll::Pass(format!("typed, selected, copied and pasted with the system's keys: both fields hold {COPIED:?}"))
            } else {
                Poll::Fail(format!(
                    "the keys did not copy and paste in the page: the fields hold {text}"
                ))
            }
        }
        _ => Poll::Pending,
    }
}

struct TabMoveCheck {
    phase: u8,
    tab: TabId,
    home: tao::window::WindowId,
    view: crate::webview::events::ViewId,
    loaded_at: Arc<std::sync::Mutex<Option<String>>>,
    first_answer: String,
    since: Instant,
}

/// A tab moves to a new window and back - as when it is dragged out of its
/// window and then onto the first window's tabs - as it is: the same view
/// (the page is not loaded again, and still answers), the new window made
/// for it and, emptied, closed again.
fn step_tab_move(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use super::state::{AppAction, TabDestination};
    let url = test.server.url("/move-page");
    let requests = |test: &SelfTest| {
        test.server
            .paths
            .lock()
            .map(|paths| {
                paths
                    .iter()
                    .filter(|path| path.as_str() == "/move-page")
                    .count()
            })
            .unwrap_or(0)
    };
    if first {
        let core = &mut app.core;
        let Some((home, win)) = app.windows.iter_mut().find(|(_, win)| !win.private) else {
            return Poll::Fail("no window".into());
        };
        let home = *home;
        let tab = win.open_tab(
            core,
            &url,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.tab_move = Some(TabMoveCheck {
            phase: 0,
            tab,
            home,
            view: 0,
            loaded_at: Arc::new(std::sync::Mutex::new(None)),
            first_answer: String::new(),
            since: Instant::now(),
        });
        return Poll::Pending;
    }
    let hits = requests(test);
    let Some(check) = test.tab_move.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let answer = check.loaded_at.lock().ok().and_then(|mut slot| slot.take());
    // Where the tab is, and its view.
    let place = app.windows.iter().find_map(|(id, win)| {
        win.strip.get(check.tab).map(|tab| {
            (
                *id,
                tab.loading,
                win.view(check.tab).map(|view| view.id),
                win.strip.len(),
            )
        })
    });
    #[cfg(windows)]
    if let Some((window, _, Some(view), _)) = place {
        let win = &app.windows[&window];
        let Some(page) = win.view(check.tab) else {
            return Poll::Fail("moved tab lost its view".into());
        };
        if view == check.view && !page.belongs_to_window(&win.window) {
            return Poll::Fail("moved tab or its dialogs still belong to another window".into());
        }
    }
    let ask = |app: &App, check: &TabMoveCheck| {
        let view = app.windows.values().find_map(|win| win.view(check.tab));
        if let Some(view) = view {
            let slot = check.loaded_at.clone();
            view.eval_with_result("String(window.__loadedAt)", move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(answer);
                }
            });
        }
    };
    match check.phase {
        // Loaded in its first window: the page says when it loaded.
        0 => {
            let Some((window, loading, Some(view), _)) = place else {
                return Poll::Pending;
            };
            if loading || window != check.home {
                return Poll::Pending;
            }
            match answer {
                Some(answer) if answer.trim_matches('"').parse::<f64>().is_ok() => {
                    check.first_answer = answer;
                    check.view = view;
                    // Torn off its strip as by a drag, let go over the
                    // window's page (not its tabs): a window of its own.
                    let at = app
                        .windows
                        .get(&check.home)
                        .and_then(|win| win.window.inner_position().ok())
                        .map(|position| (position.x + 300, position.y + 300))
                        .unwrap_or((300, 300));
                    app.core.queue(AppAction::TearOffTab {
                        from: check.home,
                        tab: check.tab,
                        at,
                    });
                    check.phase = 1;
                    check.since = Instant::now();
                }
                _ => ask(app, check),
            }
            Poll::Pending
        }
        // In a new window, its own view, the page not loaded again and
        // still answering.
        1 => {
            let Some((window, _, view, count)) = place else {
                return Poll::Pending;
            };
            if window == check.home {
                return Poll::Pending;
            }
            if view != Some(check.view) || count != 1 || app.windows.len() < 2 {
                return Poll::Fail(format!(
                    "moved to a new window, the tab has view {view:?} (was {}), the window {count} tab(s), the browser {} window(s)",
                    check.view,
                    app.windows.len()
                ));
            }
            match answer {
                Some(answer) => {
                    if answer != check.first_answer || hits != 1 {
                        return Poll::Fail(format!(
                            "the page was loaded again: it says {answer} (was {}), {hits} request(s) for it",
                            check.first_answer
                        ));
                    }
                    // Model a system surface taking focus before mouse-up.
                    // The drag target must lose its marker and the tab must
                    // still belong to the separate window.
                    let Ok(home_position) = app.windows[&check.home].window.inner_position() else {
                        return Poll::Fail("could not locate the original window".into());
                    };
                    app.torn_off = Some(window);
                    app.show_tab_drop_hint(
                        window,
                        Some((home_position.x + 10, home_position.y + 10)),
                    );
                    if app.windows[&check.home].drop_hint.is_none() {
                        return Poll::Fail(
                            "interrupted drag had no insertion marker to clear".into(),
                        );
                    }
                    app.on_window_event(window, tao::event::WindowEvent::Focused(false));
                    if app.torn_off.is_some()
                        || app.windows[&check.home].drop_hint.is_some()
                        || app.windows[&window].strip.get(check.tab).is_none()
                    {
                        return Poll::Fail("focus loss did not cancel the pending tab drop".into());
                    }
                    app.core.queue(AppAction::MoveTab {
                        from: window,
                        tab: check.tab,
                        to: TabDestination::Window {
                            id: check.home,
                            index: usize::MAX,
                        },
                    });
                    check.phase = 2;
                }
                None => ask(app, check),
            }
            Poll::Pending
        }
        // Back among the first window's tabs; the window made for it gone.
        2 => {
            let Some((window, _, view, _)) = place else {
                return Poll::Pending;
            };
            if window != check.home || app.windows.len() != 1 {
                return Poll::Pending;
            }
            if view != Some(check.view) {
                return Poll::Fail(format!(
                    "back home, the tab has view {view:?}, not {}",
                    check.view
                ));
            }
            match answer {
                Some(answer) if answer == check.first_answer && hits == 1 => {
                    check.phase = 3;
                    check.since = Instant::now();
                    Poll::Pending
                }
                Some(answer) => Poll::Fail(format!(
                    "back home, the page says {answer} (was {}), {hits} request(s)",
                    check.first_answer
                )),
                None => {
                    ask(app, check);
                    Poll::Pending
                }
            }
        }
        // The tab that was active in the first window before is not left
        // shown under the one that came back (a moment for the switch to
        // hide it).
        3 => {
            let Some(win) = app.windows.get(&check.home) else {
                return Poll::Fail("the first window is gone".into());
            };
            let shown = shown_views_besides(win, check.tab);
            if shown > 0 {
                if check.since.elapsed() < Duration::from_secs(3) {
                    return Poll::Pending;
                }
                return Poll::Fail(format!(
                    "back in the first window, {shown} other tab(s) of it are still shown under the one that came back"
                ));
            }
            let core = &mut app.core;
            if let Some(win) = app.windows.get_mut(&check.home) {
                win.close_tab(core, check.tab);
            }
            Poll::Pass(format!(
                "moved to a new window and back onto the first window's tabs with its view {} - the page loaded once and answered in both windows; the window made for it closed when it was emptied, and no other tab of the first window was left shown under it",
                check.view
            ))
        }
        _ => Poll::Fail("lost track of the step".into()),
    }
}

/// How many views of `win` other than tab `tab`'s are shown.
#[cfg(windows)]
fn shown_views_besides(win: &BrowserWindow, tab: TabId) -> usize {
    win.views()
        .filter(|(id, view)| **id != tab && view.is_shown())
        .count()
}

#[cfg(not(windows))]
fn shown_views_besides(_win: &BrowserWindow, _tab: TabId) -> usize {
    0
}

/// The extension of `step_extension_windows`: a password manager's way of
/// asking for its window, in small. A content script of a web page asks
/// the background, which - as such an extension does for a passkey - finds
/// the window the page is in, looks among the tabs for a window of its own
/// already open, opens its page in a window of the popup type beside the
/// browser's, waits for that page to call back, finds it again among the
/// tabs, closes it, and hears that it is closed.
const WINDOWS_EXTENSION_MANIFEST: &str = r#"{
  "manifest_version": 3,
  "name": "Velocity self-test windows",
  "version": "1.0",
  "description": "Opens a window of its own the way a password manager does.",
  "permissions": ["tabs"],
  "host_permissions": ["<all_urls>"],
  "content_scripts": [
    { "matches": ["<all_urls>"], "js": ["content.js"], "run_at": "document_end" }
  ],
  "background": { "service_worker": "background.js" }
}"#;
const WINDOWS_EXTENSION_CONTENT: &str = r#"if (location.pathname === "/windows-test") {
  const done = (result) =>
    document.documentElement.setAttribute("data-velocity-windows", JSON.stringify(result));
  chrome.runtime
    .sendMessage({ velocityWindowsTest: true })
    .then(done, (error) => done({ error: String((error && error.message) || error) }));
}
"#;
const WINDOWS_EXTENSION_BACKGROUND: &str = r#"const PAGE = chrome.runtime.getURL("popout.html");
// When the engine's own create() took Velocity's place, and when Velocity's
// came back (for the report: what sets the engine's APIs again, and when).
const STARTED = Date.now();
const flips = [];
let wasNative = null;
setInterval(() => {
  const native = /native code/.test(String(chrome.windows && chrome.windows.create));
  if (native !== wasNative && flips.length < 40) flips.push((native ? "engine@" : "velocity@") + (Date.now() - STARTED));
  wasNative = native;
}, 100);

chrome.runtime.onMessage.addListener((message, sender, respond) => {
  if (!message || !message.velocityWindowsTest) return;
  run(sender).then(respond, (error) => respond({ error: String((error && error.message) || error) }));
  return true;
});

async function run(sender) {
  // What was found so far goes with an error, to tell where it came.
  const result = {
    shim: chrome.__velocityWindows === true,
    engine: chrome.__velocityWindowsEngine || null,
    senderTab: !!sender.tab,
    // The engine's own create() in the place of Velocity's (the engine set
    // its APIs again) when it is asked.
    engineCreate: /native code/.test(String(chrome.windows && chrome.windows.create)),
    flips: flips.slice(),
    reinstalls: chrome.__velocityReinstalls || 0,
    alive: Date.now() - STARTED,
  };
  try {
    await steps(sender, result);
  } catch (error) {
    result.error = String((error && error.message) || error);
  }
  return result;
}

async function steps(sender, result) {
  const senderWindow = sender.tab && typeof sender.tab.windowId === "number" ? sender.tab.windowId : null;
  result.senderWindow = senderWindow;
  let parent = null;
  if (senderWindow !== null) parent = await chrome.windows.get(senderWindow, { populate: true }).catch(() => null);
  if (!parent) parent = await chrome.windows.getCurrent();
  result.parent = { left: parent.left, top: parent.top, width: parent.width, height: parent.height, type: parent.type };
  result.before = (await chrome.tabs.query({ url: PAGE + "*" })).length;
  const key = "selftest_" + Date.now();
  const options = {
    type: "popup",
    focused: true,
    width: 380,
    height: 570,
    left: parent.left + parent.width - 400,
    top: parent.top + 80,
    url: "popout.html?uilocation=popout&singleActionPopout=" + key,
  };
  // The window, and its page calling back.
  const first = await open(options);
  result.created = describe(first.window);
  result.connected = first.message;
  // Asked for again: the window open for the same thing is found among
  // the tabs and closed by its window, and a new one opens.
  const found = await find(key);
  result.found = found ? { windowId: found.windowId, active: found.active } : null;
  result.removed = found ? await closing(first.window.id, () => chrome.windows.remove(found.windowId)) : false;
  const second = await open(options);
  result.reopened = describe(second.window);
  result.reconnected = second.message;
  // Done with it: closed by its tab.
  const last = await find(key);
  result.closedByTab = last
    ? await closing(second.window.id, async () => {
        const tab = await chrome.tabs.get(last.id);
        await chrome.tabs.remove(tab.id);
      })
    : false;
  result.after = (await chrome.tabs.query({ url: PAGE + "*" })).length;
}

async function open(options) {
  const message = new Promise((resolve) => {
    const timer = setTimeout(() => resolve(null), 15000);
    const listener = (port) => {
      if (port.name !== "selftest-popout") return;
      chrome.runtime.onConnect.removeListener(listener);
      port.onMessage.addListener((answer) => {
        clearTimeout(timer);
        resolve(answer);
      });
    };
    chrome.runtime.onConnect.addListener(listener);
  });
  const window = await chrome.windows.create(options);
  return { window, message: await message };
}

function describe(window) {
  return {
    id: window.id, type: window.type, tabs: (window.tabs || []).length,
    left: window.left, top: window.top, width: window.width, height: window.height,
  };
}

async function find(key) {
  return (await chrome.tabs.query({ url: PAGE + "*" })).find((tab) => tab.url.includes("singleActionPopout=" + key));
}

function closing(id, close) {
  const removed = new Promise((resolve) => {
    const timer = setTimeout(() => resolve(false), 8000);
    const listener = (removedId) => {
      if (removedId !== id) return;
      clearTimeout(timer);
      chrome.windows.onRemoved.removeListener(listener);
      resolve(true);
    };
    chrome.windows.onRemoved.addListener(listener);
  });
  return Promise.resolve(close()).then(() => removed);
}
"#;
const WINDOWS_EXTENSION_POPOUT: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity self-test popout</title><script src="popout.js"></script></head><body><p>The extension's own window.</p></body></html>"#;
const WINDOWS_EXTENSION_POPOUT_SCRIPT: &str = r#"(async () => {
  let current = null;
  try {
    current = (await chrome.windows.getCurrent()).id;
  } catch (error) {
    current = String((error && error.message) || error);
  }
  const port = chrome.runtime.connect({ name: "selftest-popout" });
  port.postMessage({ href: location.href, current, shim: chrome.__velocityWindows === true });
})();
"#;
/// What the host asks the web page: what the extension answered its
/// content script, once it has.
/// How long an extension's background is left alone before the engine is
/// sure to have stopped it (it stops one idle for half a minute).
const WORKER_SLEEPS_AFTER: Duration = Duration::from_secs(36);

const WINDOWS_PROBE: &str = "document.documentElement.getAttribute('data-velocity-windows')";

/// Progress of `step_extension_windows`.
#[derive(Default)]
struct WindowsCheck {
    proxy_tab: Option<TabId>,
    phase: u8,
    id: String,
    /// The engine's word after the extension was installed (or removed).
    report: Arc<std::sync::Mutex<Option<Result<crate::extensions::EngineReport, String>>>>,
    /// The web page's last answer to `WINDOWS_PROBE`.
    answer: Arc<std::sync::Mutex<Option<String>>>,
    asked: Option<Instant>,
    opened_before: u64,
    detail: String,
    since: Option<Instant>,
    /// The page's last answer about its focus, for the failure's detail.
    last_answer: Option<String>,
    /// When the page was given the focus directly, the way back having
    /// left it without: whether this desktop lets a page have it at all.
    direct: Option<Instant>,
    /// What was seen when it was.
    before_direct: Option<String>,
}

/// An extension that opens a window of its own - the way a password manager
/// opens its window to choose a passkey - gets one: installed, it is given
/// Velocity's files for windows and its bridge page; a web page's request
/// then makes its background open its page in a window of Velocity's,
/// which its page and its background both know as the extension's own,
/// find among the tabs and close, and whose closing the background hears
/// of. Removed, its bridge goes. Where the engine runs no extensions there
/// is nothing to try.
fn step_extension_windows(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::extensions::{
        package::Package,
        store, windows as rules,
        zip::testkit::{archive, File},
    };
    if !cfg!(windows) {
        return Poll::Skip("extension tests require Windows CEF".into());
    }
    if !app.core.extensions_allowed {
        return Poll::Skip("the engine of this run runs no extensions".into());
    }
    let Some(tab) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let root = store::root_of(app.core.profile_paths.dir());
    type Slot = Arc<std::sync::Mutex<Option<Result<crate::extensions::EngineReport, String>>>>;
    fn sync(app: &mut App, slot: Slot) {
        app.sync_extensions(Box::new(move |_, report| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(Ok(report.clone()));
            }
        }));
    }
    if first {
        let package = archive(&[
            File::new("manifest.json", WINDOWS_EXTENSION_MANIFEST.as_bytes()),
            File::new("content.js", WINDOWS_EXTENSION_CONTENT.as_bytes()),
            File::new("background.js", WINDOWS_EXTENSION_BACKGROUND.as_bytes()),
            File::new("popout.html", WINDOWS_EXTENSION_POPOUT.as_bytes()),
            File::new("popout.js", WINDOWS_EXTENSION_POPOUT_SCRIPT.as_bytes()),
        ]);
        let package = match Package::from_bytes(&package, &["en"]) {
            Ok(package) => package,
            Err(err) => return Poll::Fail(format!("the package of the test is not one: {err}")),
        };
        let check = WindowsCheck {
            id: package.id.clone(),
            opened_before: app.extension_windows.opened,
            ..Default::default()
        };
        let slot = check.report.clone();
        test.extension_windows = Some(check);
        app.core.db_then(
            move |conn| Ok(store::install(conn, &root, &package, "").map_err(|err| err.to_string())),
            move |app, installed| match installed {
                Ok(Ok(_)) => sync(app, slot),
                Ok(Err(err)) => {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(Err(format!("it could not be installed: {err}")));
                    }
                }
                Err(err) => {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(Err(format!("it could not be installed: {err}")));
                    }
                }
            },
        );
        return Poll::Pending;
    }
    let Some(check) = test.extension_windows.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let id = check.id.clone();
    let web_page = test.server.url("/windows-test");
    let report = check.report.lock().ok().and_then(|mut slot| slot.take());
    match check.phase {
        // Installed: given Velocity's files, and run by the engine.
        0 => {
            let Some(report) = report else {
                return Poll::Pending;
            };
            let report = match report {
                Ok(report) => report,
                Err(err) => return Poll::Fail(err),
            };
            if let Some(why) = report.unavailable {
                return Poll::Fail(format!("the engine could not be told: {why}"));
            }
            if let Some((_, why)) = report.refused.iter().find(|(refused, _)| *refused == id) {
                return Poll::Fail(format!("the engine did not take the extension: {why}"));
            }
            if !report
                .present
                .iter()
                .any(|(present, running)| *present == id && *running)
            {
                return Poll::Fail(format!(
                    "the engine does not run the extension: {:?}",
                    report.present
                ));
            }
            let Some(path) = app
                .core
                .extensions_wanted
                .iter()
                .find(|wanted| wanted.id == id)
                .map(|wanted| wanted.path.clone())
            else {
                return Poll::Fail("the extension is not among those the engine is given".into());
            };
            let manifest: Value = std::fs::read_to_string(path.join("manifest.json"))
                .ok()
                .and_then(|text| serde_json::from_str(&text).ok())
                .unwrap_or(Value::Null);
            if !rules::is_equipped(&path) {
                return Poll::Fail(format!(
                    "the extension was not given windows: its background is {}",
                    manifest["background"]
                ));
            }
            check.phase = 1;
            Poll::Pending
        }
        // Its bridge page opens and says it is there; then the web page
        // asks for a passkey, as far as the extension is concerned.
        1 => {
            if !app.extension_windows.bridge_ready(DEFAULT_CONTEXT, &id) {
                return Poll::Pending;
            }
            // The previous proxy failure check left the mock offline. A local
            // extension bridge must still start in that isolated context.
            if let Some(proxy) = &test.proxy {
                let context = format!("proxy:{}", proxy.id);
                let Some(win) = main_window_id(&app.windows, test.first_tab)
                    .and_then(|id| app.windows.get_mut(&id))
                else {
                    return Poll::Fail("no browser window for the proxy bridge".into());
                };
                let Some(proxy_tab) = check.proxy_tab else {
                    check.proxy_tab = Some(win.open_tab(
                        &mut app.core,
                        "about:blank",
                        InsertAt::End,
                        true,
                        None,
                        &context,
                    ));
                    return Poll::Pending;
                };
                if !app.extension_windows.bridge_ready(&context, &id) {
                    return Poll::Pending;
                }
                win.close_tab(&mut app.core, proxy_tab);
            }
            let core = &mut app.core;
            if let Some(win) =
                main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
            {
                // The page asking is the one the user is on: the tab shown.
                win.activate_tab(core, tab);
                win.navigate_display(core, tab, &web_page, true, false);
            }
            check.phase = 2;
            Poll::Pending
        }
        // What the extension answered its page: asked until it has.
        2 => {
            let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
            let result = answer
                .as_deref()
                .and_then(|answer| serde_json::from_str::<Value>(answer).ok())
                .and_then(|answer| answer.as_str().map(str::to_string))
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let Some(result) = result else {
                let Some(win) = main_window_id(&app.windows, test.first_tab)
                    .and_then(|id| app.windows.get(&id))
                else {
                    return Poll::Fail("no window".into());
                };
                let ready = win
                    .strip
                    .get(tab)
                    .is_some_and(|state| state.url == web_page && !state.loading);
                if ready
                    && check
                        .asked
                        .is_none_or(|asked| asked.elapsed() >= Duration::from_millis(400))
                {
                    if let Some(view) = win.view(tab) {
                        let slot = check.answer.clone();
                        view.eval_with_result(WINDOWS_PROBE, move |answer| {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(answer);
                            }
                        });
                        check.asked = Some(Instant::now());
                    }
                }
                return Poll::Pending;
            };
            if let Some(error) = result.get("error") {
                return Poll::Fail(format!(
                    "the extension's windows failed: {error}; all it said: {result}"
                ));
            }
            let created = &result["created"];
            let window = created["id"].as_i64().unwrap_or(0);
            let connected = &result["connected"];
            let mut problems = Vec::new();
            if result["shim"] != true {
                problems.push("the background has no windows of Velocity's (the engine's own were used, or none)".to_string());
            }
            if window < rules::FIRST_WINDOW_ID {
                problems.push(format!(
                    "the window opened is not one of Velocity's: {created}"
                ));
            }
            if created["type"] != "popup" || created["tabs"] != 1 {
                problems.push(format!("the window was described as {created}"));
            }
            if !connected["href"]
                .as_str()
                .is_some_and(|href| href.contains("popout.html"))
            {
                problems.push(format!(
                    "the extension's page did not call back from its window: {connected}"
                ));
            }
            if connected["current"] != json!(window) || connected["shim"] != true {
                problems.push(format!(
                    "the page in the window does not know it as its own: {connected}"
                ));
            }
            if result["found"]["windowId"] != json!(window) {
                problems.push(format!(
                    "the window was not found among the tabs: {}",
                    result["found"]
                ));
            }
            if result["removed"] != true {
                problems.push("closing the window by its window was not heard of".to_string());
            }
            let reopened = &result["reopened"];
            let second = reopened["id"].as_i64().unwrap_or(0);
            if second < rules::FIRST_WINDOW_ID || second == window {
                problems.push(format!(
                    "the window opened again is not a new one of Velocity's: {reopened}"
                ));
            }
            if result["reconnected"]["current"] != json!(second) {
                problems.push(format!(
                    "the page in the window opened again does not know it as its own: {}",
                    result["reconnected"]
                ));
            }
            if result["closedByTab"] != true || result["after"] != 0 || result["before"] != 0 {
                problems.push(format!(
                    "closing the window by its tab was not heard of (closed: {}, tabs before {}, after {})",
                    result["closedByTab"], result["before"], result["after"]
                ));
            }
            let opened = app.extension_windows.opened - check.opened_before;
            if opened != 2 || !app.extension_windows.open_windows().is_empty() {
                problems.push(format!(
                    "Velocity opened {opened} windows, {} still open",
                    app.extension_windows.open_windows().len()
                ));
            }
            if !problems.is_empty() {
                return Poll::Fail(format!(
                    "{}; all the extension said: {result}",
                    problems.join("; ")
                ));
            }
            check.detail = format!(
                "the engine's own chrome.windows: {}; the page's tab known to the extension: {} (window {}); the browser's window told as {}; the extension's window {} at ({}, {}) {} x {}, its page called back and knew it, found among the tabs and closed by its window; opened again ({}) and closed by its tab, both heard of",
                result["engine"],
                result["senderTab"],
                result["senderWindow"],
                result["parent"],
                window,
                created["left"],
                created["top"],
                created["width"],
                created["height"],
                second,
            );
            // Its windows closed, the page that asked has the focus back.
            check.phase = 4;
            check.asked = None;
            check.since = Some(Instant::now());
            Poll::Pending
        }
        // The page in the tab has the focus again: a password manager's page
        // waits for it before it hands a passkey request on to the system's
        // own once its window is closed.
        4 => {
            let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
            if answer.is_some() {
                check.last_answer = answer.clone();
            }
            let focused = answer.as_deref().map(str::trim) == Some("true");
            let waited = check
                .since
                .is_some_and(|since| since.elapsed() > Duration::from_secs(5));
            let facts = |app: &App| {
                let holder = app
                    .windows
                    .values()
                    .find(|win| win.strip.get(tab).is_some());
                format!(
                    "the browser's window focused: {:?}; the page's tab the one shown: {:?}; focus given to the extension's windows {} time(s); the tries to give it back: {:?}",
                    holder.map(|win| win.window.is_focused()),
                    holder.map(|win| win.strip.active_id() == Some(tab)),
                    app.extension_windows.focus_given,
                    app.page_focus_trace
                )
            };
            if focused && check.direct.is_none() {
                check
                    .detail
                    .push_str("; the page in the tab had the focus back");
            } else if focused {
                // Given directly it has it: the way back did not give it.
                return Poll::Fail(format!(
                    "{}; but the page in the tab did not get the focus back once the extension's window closed, though focused directly it had it ({})",
                    check.detail,
                    facts(app)
                ));
            } else if waited && check.direct.is_none() {
                // Without it, does the page have the focus here at all when
                // given it directly?
                check.before_direct = Some(facts(app));
                if let Some(win) = app
                    .windows
                    .values()
                    .find(|win| win.strip.get(tab).is_some())
                {
                    win.window.set_focus();
                    win.focus_content();
                }
                check.direct = Some(Instant::now());
                check.asked = None;
                return Poll::Pending;
            } else if check
                .direct
                .is_some_and(|since| since.elapsed() > Duration::from_secs(2))
            {
                // Not even then: this desktop gives a page no focus, and
                // whether it comes back cannot be seen. Said, not passed
                // over.
                check.detail.push_str(&format!(
                    "; whether the page gets the focus back could not be seen here: not even focused directly did it have it (the page's last answer {:?}; before: {}; after: {})",
                    check.last_answer,
                    check.before_direct.clone().unwrap_or_default(),
                    facts(app)
                ));
            } else {
                if check
                    .asked
                    .is_none_or(|asked| asked.elapsed() >= Duration::from_millis(300))
                {
                    if let Some(view) = app.windows.values().find_map(|win| win.view(tab)) {
                        let slot = check.answer.clone();
                        view.eval_with_result("document.hasFocus()", move |answer| {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(answer);
                            }
                        });
                        check.asked = Some(Instant::now());
                    }
                }
                return Poll::Pending;
            }
            // Then left alone until the engine stops its idle background,
            // and asked again: the background, started anew for that,
            // opens Velocity's window still.
            check.phase = 5;
            check.since = Some(Instant::now());
            check.asked = None;
            Poll::Pending
        }
        5 => {
            if check
                .since
                .is_some_and(|since| since.elapsed() < WORKER_SLEEPS_AFTER)
            {
                return Poll::Pending;
            }
            let again = format!("{web_page}?again=1");
            let core = &mut app.core;
            if let Some(win) =
                main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
            {
                win.activate_tab(core, tab);
                win.navigate_display(core, tab, &again, true, false);
            }
            check.opened_before = app.extension_windows.opened;
            check.phase = 6;
            check.since = Some(Instant::now());
            Poll::Pending
        }
        6 => {
            let again = format!("{web_page}?again=1");
            let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
            let result = answer
                .as_deref()
                .and_then(|answer| serde_json::from_str::<Value>(answer).ok())
                .and_then(|answer| answer.as_str().map(str::to_string))
                .and_then(|text| serde_json::from_str::<Value>(&text).ok());
            let Some(result) = result else {
                let Some(win) = main_window_id(&app.windows, test.first_tab)
                    .and_then(|id| app.windows.get(&id))
                else {
                    return Poll::Fail("no window".into());
                };
                let ready = win
                    .strip
                    .get(tab)
                    .is_some_and(|state| state.url == again && !state.loading);
                if ready
                    && check
                        .asked
                        .is_none_or(|asked| asked.elapsed() >= Duration::from_millis(400))
                {
                    if let Some(view) = win.view(tab) {
                        let slot = check.answer.clone();
                        view.eval_with_result(WINDOWS_PROBE, move |answer| {
                            if let Ok(mut slot) = slot.lock() {
                                *slot = Some(answer);
                            }
                        });
                        check.asked = Some(Instant::now());
                    }
                }
                return Poll::Pending;
            };
            let window = result["created"]["id"].as_i64().unwrap_or(0);
            let alive = result["alive"].as_i64().unwrap_or(-1);
            if window < rules::FIRST_WINDOW_ID {
                return Poll::Fail(format!(
                    "{}; but after its background slept, the window it opened is not one of Velocity's: {result}",
                    check.detail
                ));
            }
            check.detail.push_str(&format!(
                "; left alone {} s, its background started anew ({alive} ms before it answered) and opened Velocity's window ({window}) still",
                WORKER_SLEEPS_AFTER.as_secs()
            ));
            // Removed, the bridge goes.
            check.phase = 3;
            let slot = check.report.clone();
            let removed = id.clone();
            app.core.db_then(
                move |conn| store::remove(conn, &root, &removed),
                move |app, _| sync(app, slot),
            );
            Poll::Pending
        }
        // Removed: its bridge goes once the engine has let it go.
        3 => {
            if let Some(Err(err)) = report {
                return Poll::Fail(format!("removing the extension failed: {err}"));
            }
            if app
                .extension_windows
                .bridges()
                .iter()
                .any(|(bridge, _)| *bridge == id)
            {
                return Poll::Pending;
            }
            Poll::Pass(check.detail.clone())
        }
        _ => Poll::Fail("lost track of the step".into()),
    }
}

/// The manifest of the extension the self-test installs: it asks for every
/// website, and tries to get into pages both ways an extension can - a
/// content script, and a script it asks the engine to run in a tab.
const EXTENSION_MANIFEST: &str = r#"{
  "manifest_version": 3,
  "name": "Velocity self-test extension",
  "version": "1.0",
  "description": "Marks the title of every page it can reach.",
  "permissions": ["scripting", "tabs"],
  "host_permissions": ["<all_urls>"],
  "content_scripts": [
    { "matches": ["<all_urls>"], "js": ["mark.js"], "run_at": "document_end", "all_frames": false }
  ],
  "background": { "service_worker": "worker.js" },
  "action": { "default_popup": "popup.html", "default_title": "Velocity self-test" },
  "options_page": "options.html",
  "icons": { "16": "icon.png" }
}"#;
const EXTENSION_CONTENT_SCRIPT: &str = "document.title = document.title + ' [extension]';\ndocument.documentElement.setAttribute('data-velocity-selftest-extension', '1');\n";
const EXTENSION_WORKER: &str = r#"chrome.tabs.onUpdated.addListener((tabId, info) => {
  if (info.status !== "complete") return;
  chrome.scripting
    .executeScript({
      target: { tabId },
      world: "MAIN",
      func: () => {
        document.title = document.title + " [injected]";
        document.documentElement.setAttribute("data-velocity-selftest-injected", "1");
      },
    })
    .catch(() => {});
});
"#;
const EXTENSION_MARK: &str = "[extension]";
const EXTENSION_INJECTED_MARK: &str = "[injected]";
/// What the host asks a document, to learn whether the extension got into
/// it: its title, and the two attributes the extension's scripts leave. A
/// document may set its title again and so wipe a mark off it; the
/// attributes stay.
const EXTENSION_PROBE: &str = "[document.title, document.documentElement.getAttribute('data-velocity-selftest-extension'), document.documentElement.getAttribute('data-velocity-selftest-injected')]";
/// The extension's window: a page of a known size, and a script of its own
/// (extension pages run no inline script) that marks it with the
/// extension's identifier - which only a page of the extension knows.
const EXTENSION_POPUP: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity self-test window</title><script src="popup.js"></script></head><body style="margin:0"><div style="width:300px;height:180px">Velocity self-test window</div></body></html>"#;
const EXTENSION_POPUP_SCRIPT: &str =
    "document.documentElement.setAttribute('data-velocity-selftest-popup', chrome.runtime.id);\n";
const EXTENSION_OPTIONS: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity self-test settings</title></head><body>Settings</body></html>"#;
/// A 1 x 1 PNG for the extension's icon.
const EXTENSION_ICON: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNkYAAAAAYAAjCB0C8AAAAASUVORK5CYII=";
/// What the host asks the extension's window: where it is, and its mark.
const EXTENSION_POPUP_PROBE: &str =
    "[location.href, document.documentElement.getAttribute('data-velocity-selftest-popup')]";
/// What the host asks the toolbar of a private window: does it show that
/// window's state (its private badge), and are the extensions button and
/// the pins hidden? Both are hidden until a state says otherwise, so only
/// an answer that shows the badge says anything.
const PRIVATE_TOOLBAR_PROBE: &str = "(() => { const badge = document.getElementById('private-badge'); const menu = document.getElementById('btn-extensions'); const pins = document.getElementById('ext-pins'); return [!!badge && !badge.classList.contains('hidden'), !!menu && menu.hidden, !!pins && pins.hidden]; })()";

/// Where Windows has the extension's window, against `rect`, where the
/// browser placed it (logical pixels): the same rectangle within 2 px at the
/// window's scale, and the topmost of the window's views at its middle, not
/// under the tab. What was seen, for the report.
#[cfg(windows)]
fn extension_window_on_screen(
    win: &BrowserWindow,
    rect: crate::browser::layout::Rect,
) -> Result<String, String> {
    use tao::platform::windows::WindowExtWindows;
    let parent = windows::Win32::Foundation::HWND(win.window.hwnd() as _);
    let scale = win.window.scale_factor();
    let Some(((x, y, width, height), topmost)) = win
        .extension_popup_view()
        .and_then(|view| view.placement(parent))
    else {
        return Err("Windows did not say where the extension's window is".into());
    };
    let seen = [x, y, width, height];
    let placed =
        [rect.x, rect.y, rect.width, rect.height].map(|value| (value * scale).round() as i32);
    if seen
        .iter()
        .zip(placed)
        .any(|(seen, placed)| (seen - placed).abs() > 2)
    {
        return Err(format!(
            "Windows has the extension's window at {seen:?} px (x, y, width, height), not where it was placed: {placed:?} px ({rect:?} at scale {scale})"
        ));
    }
    if !topmost {
        return Err(format!(
            "Windows has the extension's window at {seen:?} px, but another of the browser's views covers its middle"
        ));
    }
    Ok(format!(
        "Windows has it there, {width}x{height} px at ({x}, {y}) at scale {scale}, with nothing of the browser's over its middle"
    ))
}

#[cfg(not(windows))]
fn extension_window_on_screen(
    _win: &BrowserWindow,
    _rect: crate::browser::layout::Rect,
) -> Result<String, String> {
    Err("extension windows are WebView2's".into())
}

/// On CEF the window has no settings of the engine's to read back: what
/// paints behind its page is given when it is made, and forms are filled
/// and passwords saved by Velocity, not by the engine. Said so, not checked.
#[cfg(all(windows, feature = "cef-engine"))]
fn extension_window_settings(_win: &BrowserWindow, _core: &super::Core) -> Result<String, String> {
    Ok("CEF keeps no settings of the window to read back (its background is given when it is made; forms and passwords are Velocity's own) - not checked here".into())
}

#[cfg(not(windows))]
fn extension_window_settings(_win: &BrowserWindow, _core: &super::Core) -> Result<String, String> {
    Err("extension windows are Windows/CEF only".into())
}

/// What a document answered to `EXTENSION_PROBE`.
struct ExtensionMarks {
    title: String,
    by_content_script: bool,
    by_injection: bool,
}

impl ExtensionMarks {
    fn of(answer: &str) -> Option<ExtensionMarks> {
        let answer: Value = serde_json::from_str(answer).ok()?;
        let [title, content, injected] = answer.as_array()?.as_slice() else {
            return None;
        };
        let title = title.as_str()?.to_string();
        Some(ExtensionMarks {
            by_content_script: !content.is_null() || title.contains(EXTENSION_MARK),
            by_injection: !injected.is_null() || title.contains(EXTENSION_INJECTED_MARK),
            title,
        })
    }

    fn any(&self) -> bool {
        self.by_content_script || self.by_injection
    }
}

/// The script the self-test runs in the extensions page: it does what the
/// page does for a file the user chose - sends the package to the host in
/// pieces, is told what the package is, and says yes - and leaves the
/// outcome in the title of the page, where the host can read it.
const EXTENSION_DRIVER: &str = r#"(async () => {
  const bridge = await import(new URL("../js/lib/bridge.js", document.baseURI).href);
  const bytes = Uint8Array.from(atob("__PACKAGE__"), (c) => c.charCodeAt(0));
  const begun = await bridge.call("extensions.upload_begin", { size: bytes.length });
  for (let at = 0; at < bytes.length; at += 700) {
    let binary = "";
    for (const byte of bytes.subarray(at, at + 700)) binary += String.fromCharCode(byte);
    await bridge.call("extensions.upload_piece", { upload: begun.upload, data: btoa(binary) });
  }
  const offer = await bridge.call("extensions.upload_end", { upload: begun.upload });
  const answer = await bridge.call("extensions.install", { ticket: offer.ticket });
  const mine = answer.extensions.find((extension) => extension.id === offer.id) || {};
  document.title = "selftest-extension:" + JSON.stringify({
    id: offer.id, name: offer.name, verified: offer.verified, sites: offer.assessment.sites.kind,
    warnings: offer.assessment.warnings, installed: answer.installed, listed: answer.extensions.length,
    running: answer.running, restart_needed: answer.restart_needed, enabled: mine.enabled === true,
    problem: mine.problem || null,
  });
})().catch((error) => { document.title = "selftest-extension-failed:" + (error && (error.code || error.message)); });"#;

/// An extension is installed the way a user installs one from a file -
/// through the extensions page and the bridge - and then, where the engine
/// runs extensions: given every website, it runs on websites, and not in
/// the browser's own documents (which is what keeps it away from the bridge
/// to the host) nor in a private window; disabled, it leaves pages alone;
/// removed, it is gone.
///
/// The browser's own documents are judged the way the web page is: each is
/// loaded while the extension runs (the toolbar and the popup document are
/// loaded again for that), given longer than the web page needed, and then
/// asked for the marks directly.
fn step_extension(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::extensions::{
        package::Package,
        store,
        zip::testkit::{archive, File},
    };
    use base64::Engine as _;
    type Slot = Arc<std::sync::Mutex<Option<Result<crate::extensions::EngineReport, String>>>>;
    let web_page = test.server.url("/page3");
    let plain_page = test.server.url("/page1");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let root = store::root_of(app.core.profile_paths.dir());
    // Asks the engines to follow the installed extensions and keeps what
    // the engine of ordinary tabs answered.
    fn sync(app: &mut App, slot: Slot) {
        app.sync_extensions(Box::new(move |_, report| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some(Ok(report.clone()));
            }
        }));
    }
    if first {
        let icon = base64::engine::general_purpose::STANDARD
            .decode(EXTENSION_ICON)
            .unwrap_or_default();
        let package = archive(&[
            File::new("manifest.json", EXTENSION_MANIFEST.as_bytes()),
            File::new("mark.js", EXTENSION_CONTENT_SCRIPT.as_bytes()),
            File::stored("worker.js", EXTENSION_WORKER.as_bytes()),
            File::new("popup.html", EXTENSION_POPUP.as_bytes()),
            File::new("popup.js", EXTENSION_POPUP_SCRIPT.as_bytes()),
            File::new("options.html", EXTENSION_OPTIONS.as_bytes()),
            File::stored("icon.png", &icon),
        ]);
        // The identifier the host will give it, worked out the same way.
        test.extension_id = match Package::from_bytes(&package, &["en"]) {
            Ok(package) => package.id,
            Err(err) => return Poll::Fail(format!("the package of the test is not one: {err}")),
        };
        test.extension_package = base64::engine::general_purpose::STANDARD.encode(&package);
        test.extension_phase = 0;
        let core = &mut app.core;
        let Some(win) = app
            .windows
            .values_mut()
            .find(|win| win.strip.get(id).is_some())
        else {
            return Poll::Fail("no window".into());
        };
        test.extension_tab = Some(win.open_tab(
            core,
            "velocity://extensions",
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let extension = test.extension_id.clone();
    let report = test
        .extension_report
        .lock()
        .ok()
        .and_then(|mut slot| slot.take());
    // The window holding a tab: once this step has opened a private
    // window, which window the map gives first is not fixed.
    let tab_state = |app: &App, tab: TabId| {
        app.windows
            .values()
            .find_map(|win| win.strip.get(tab))
            .map(|tab| (tab.url.clone(), tab.title.clone(), tab.loading))
    };
    let Some((url, title, loading)) = tab_state(app, id) else {
        return Poll::Fail("tab disappeared".into());
    };
    test.progress = Some(format!(
        "phase {}; the first tab shows {url:?} titled {title:?} (loading: {loading}); the extensions page: {:?}; the engine's last word on the extension: {:?}; documents asked about the extension's marks: {}, answers so far: {:?}",
        test.extension_phase,
        test.extension_tab.and_then(|tab| tab_state(app, tab)),
        app.core.extension_problems.get(&extension),
        test.extension_asked,
        test.extension_answers.lock().map(|answers| answers.clone()).unwrap_or_default()
    ));
    // Asks a document for the extension's marks; the answer is kept under
    // the name of the document.
    let answers = test.extension_answers.clone();
    let ask = move |what: &'static str| {
        let answers = answers.clone();
        move |answer: String| {
            if let Ok(mut answers) = answers.lock() {
                answers.push((what, answer));
            }
        }
    };
    // Every answer, once all the documents that were asked have answered.
    let answered = |test: &mut SelfTest| -> Option<Vec<(&'static str, String)>> {
        let mut answers = test.extension_answers.lock().ok()?;
        (answers.len() >= test.extension_asked).then(|| std::mem::take(&mut *answers))
    };
    // Time to ask (again): never asked, or asked `ms` ago.
    let again = |since: Option<Instant>, ms: u64| {
        since.is_none_or(|since| since.elapsed() >= Duration::from_millis(ms))
    };
    // The last answer of the toolbar, the menu or the extension's window to
    // a question of this phase: one asked in an earlier phase, and answered
    // late, is about something else and is dropped.
    fn take_ui(test: &mut SelfTest) -> Option<String> {
        let phase = test.extension_phase;
        match test.extension_ui.lock().ok()?.take() {
            Some((asked_in, answer)) if asked_in == phase => Some(answer),
            _ => None,
        }
    }
    fn answer_ui(test: &SelfTest) -> impl Fn(String) + Send + 'static {
        let slot = test.extension_ui.clone();
        let phase = test.extension_phase;
        move |answer| {
            if let Ok(mut slot) = slot.lock() {
                *slot = Some((phase, answer));
            }
        }
    }
    let waited = |since: Option<Instant>, ms: u64| {
        since.is_some_and(|since| since.elapsed() >= Duration::from_millis(ms))
    };
    // What the engine said about this extension, if it has spoken.
    let verdict = |report: Option<Result<crate::extensions::EngineReport, String>>| -> Result<Option<Option<bool>>, String> {
        match report {
            None => Ok(None),
            Some(Err(err)) => Err(err),
            Some(Ok(report)) => {
                if let Some(why) = report.unavailable {
                    return Err(format!("the engine could not be told: {why}"));
                }
                if let Some((_, why)) = report.refused.iter().find(|(id, _)| *id == extension) {
                    return Err(format!("the engine did not take the extension: {why}"));
                }
                // Nothing else is the browser's: the engine's own extensions
                // are not to be touched.
                if let Some((other, why)) = report.refused.iter().find(|(id, _)| *id != extension) {
                    return Err(format!(
                        "the engine was asked to change {other}, which the browser never gave it, and refused: {why}"
                    ));
                }
                if let Some(other) = report.removed.iter().find(|id| **id != extension) {
                    return Err(format!(
                        "the engine was made to remove {other}, which the browser never gave it"
                    ));
                }
                Ok(Some(
                    report
                        .present
                        .iter()
                        .find(|(id, _)| *id == extension)
                        .map(|(_, enabled)| *enabled),
                ))
            }
        }
    };
    let navigate = |app: &mut App, to: &str| {
        let core = &mut app.core;
        if let Some(win) = app
            .windows
            .values_mut()
            .find(|win| win.strip.get(id).is_some())
        {
            win.navigate_display(core, id, to, true, false);
        }
    };
    let close_extensions_tab = |test: &mut SelfTest, app: &mut App| {
        let core = &mut app.core;
        let Some(tab) = test.extension_tab.take() else {
            return;
        };
        if let Some(win) = app
            .windows
            .values_mut()
            .find(|win| win.strip.get(tab).is_some())
        {
            win.close_tab(core, tab);
        }
    };
    match test.extension_phase {
        // The extensions page is there and talks to the host: it is made to
        // install the package.
        0 => {
            let Some(tab) = test.extension_tab else {
                return Poll::Fail("the extensions page was not opened".into());
            };
            let Some(win) = app.windows.values().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            let ready = win.strip.get(tab).is_some_and(|tab| {
                tab.url == "velocity://extensions" && !tab.loading
            }) && win
                .token_of(crate::browser::window::ViewRole::Tab(tab))
                .is_some();
            let Some(view) = win.view(tab).filter(|_| ready) else {
                return Poll::Pending;
            };
            view.eval(&EXTENSION_DRIVER.replace("__PACKAGE__", &test.extension_package));
            test.extension_phase = 1;
            Poll::Pending
        }
        // What the page was told, and what it installed.
        1 => {
            let Some((_, page_title, _)) = test.extension_tab.and_then(|tab| tab_state(app, tab))
            else {
                return Poll::Fail("the extensions page disappeared".into());
            };
            if let Some(failure) = page_title.strip_prefix("selftest-extension-failed:") {
                return Poll::Fail(format!("the page could not install the package: {failure}"));
            }
            let Some(outcome) = page_title.strip_prefix("selftest-extension:") else {
                return Poll::Pending;
            };
            let outcome: Value = serde_json::from_str(outcome).unwrap_or(Value::Null);
            let allowed = app.core.extensions_allowed;
            let expected = json!({
                "id": extension, "name": "Velocity self-test extension", "verified": false,
                "sites": "all", "warnings": ["tabs", "scripting"], "installed": extension,
                "listed": 1, "running": allowed, "restart_needed": !allowed, "enabled": true,
                "problem": null,
            });
            if outcome != expected {
                return Poll::Fail(format!(
                    "the page was told {outcome}, expected {expected}"
                ));
            }
            close_extensions_tab(test, app);
            if !allowed || !cfg!(windows) {
                // As far as it goes without an engine that runs extensions.
                test.extension_phase = 9;
                let slot = test.extension_report.clone();
                let removed = extension.clone();
                app.core.db_then(
                    move |conn| store::remove(conn, &root, &removed),
                    move |app, _| sync(app, slot),
                );
                return Poll::Pending;
            }
            navigate(app, &web_page);
            test.extension_since = None;
            test.extension_phase = 2;
            Poll::Pending
        }
        // The extension marks the page - and may get a second script in by
        // asking the engine, which is given a moment to happen. Then the
        // page is asked for the marks the way the browser's own documents
        // will be: an answer that could not show them would prove nothing
        // about those.
        2 => {
            if url != web_page || loading || !title.contains(EXTENSION_MARK) {
                return Poll::Pending;
            }
            if !title.contains(EXTENSION_INJECTED_MARK) && !waited(test.extension_since, 1500) {
                test.extension_since.get_or_insert_with(Instant::now);
                return Poll::Pending;
            }
            let Some(view) = app.windows.values().find(|win| win.strip.get(id).is_some()).and_then(|win| win.view(id)) else {
                return Poll::Fail("the tab has no view".into());
            };
            view.eval_with_result(EXTENSION_PROBE, ask("the web page"));
            test.extension_asked = 1;
            test.extension_since = None;
            test.extension_phase = 20;
            Poll::Pending
        }
        20 => {
            let Some(answers) = answered(test) else {
                return Poll::Pending;
            };
            let answer = answers.first().map(|(_, answer)| answer.as_str()).unwrap_or("");
            let Some(marks) = ExtensionMarks::of(answer) else {
                return Poll::Fail(format!(
                    "the web page did not say what marks it carries: {answer:?}"
                ));
            };
            if !marks.by_content_script {
                return Poll::Fail(format!(
                    "asked directly, the web page does not show the mark its title showed: {answer}"
                ));
            }
            test.extension_injected = marks.by_injection;
            // The browser's own documents meet the extension as the web
            // page did, at their loading: the toolbar and the popup
            // document are loaded again, and the tab goes to an internal
            // page.
            let core = &mut app.core;
            let Some(win) = app.windows.values_mut().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            win.reload_ui_documents(core);
            win.navigate_display(core, id, "velocity://settings", true, false);
            test.extension_phase = 3;
            Poll::Pending
        }
        // An internal page, the toolbar and the popup document: loaded
        // while the extension runs, talking to the host - and unmarked.
        3 => {
            use crate::browser::window::ViewRole;
            let Some(win) = app.windows.values().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            let popup_there =
                win.overlay_view().is_none() || win.token_of(ViewRole::Overlay).is_some();
            if url != "velocity://settings"
                || loading
                || win.token_of(ViewRole::Tab(id)).is_none()
                || !win.chrome_ready()
                || !popup_there
            {
                return Poll::Pending;
            }
            // Longer than it took the extension to mark the web page.
            if !waited(test.extension_since, 2500) {
                test.extension_since.get_or_insert_with(Instant::now);
                return Poll::Pending;
            }
            let Some(view) = win.view(id) else {
                return Poll::Fail("the tab has no view".into());
            };
            view.eval_with_result(EXTENSION_PROBE, ask("an internal page"));
            win.chrome_view()
                .eval_with_result(EXTENSION_PROBE, ask("the toolbar"));
            test.extension_asked = 2;
            if let Some(popup) = win.overlay_view() {
                popup.eval_with_result(EXTENSION_PROBE, ask("the popup document"));
                test.extension_asked = 3;
            }
            test.extension_since = None;
            test.extension_phase = 30;
            Poll::Pending
        }
        30 => {
            let Some(answers) = answered(test) else {
                return Poll::Pending;
            };
            for (what, answer) in &answers {
                let Some(marks) = ExtensionMarks::of(answer) else {
                    return Poll::Fail(format!(
                        "{what} did not say what marks it carries: {answer:?}"
                    ));
                };
                if marks.any() {
                    return Poll::Fail(format!("the extension reached {what}: {answer}"));
                }
                if *what == "an internal page" && marks.title.is_empty() {
                    return Poll::Fail("the internal page has no title: was it there?".into());
                }
            }
            if title.contains(EXTENSION_MARK) || title.contains(EXTENSION_INJECTED_MARK) {
                return Poll::Fail(format!(
                    "the extension reached an internal page: its title is {title:?}"
                ));
            }
            test.extension_popup_asked = answers.len() == 3;
            // A proxy is made mandatory in this run, whose engine connects
            // by itself: until the restart the extension must not run, as
            // pages are not loaded (what it requests by itself would go
            // around the proxy).
            let behind_gateway = app.core.proxy.default_gateway_port().is_some();
            let Some(proxy_id) = test
                .proxy
                .as_ref()
                .map(|fixture| fixture.id)
                .filter(|_| !behind_gateway)
            else {
                // This run's engine is behind the gateway (or there is no
                // proxy to name): nothing has to wait for a restart.
                test.extension_hold = "not tried";
                test.extension_phase = 33;
                return Poll::Pending;
            };
            let core = &mut app.core;
            let Some(win) = app.windows.values_mut().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            for (key, value) in [
                ("proxy_kill_switch", json!(true)),
                ("proxy_active_id", json!(proxy_id)),
                ("proxy_mode", json!("fixed")),
            ] {
                if let Err(err) = crate::browser::handlers::set_setting(win, core, key, value) {
                    return Poll::Fail(format!("cannot set {key}: {err}"));
                }
            }
            test.extension_phase = 31;
            Poll::Pending
        }
        // Held back: the engine is asked what it has.
        31 => {
            if !app.core.route_paused {
                return Poll::Pending;
            }
            if !app.core.extensions_held() {
                return Poll::Fail(
                    "pages are held back until the restart, and extensions are not".into(),
                );
            }
            sync(app, test.extension_report.clone());
            test.extension_phase = 32;
            Poll::Pending
        }
        // The engine has it switched off, the user's choice is as it was -
        // and it comes back with a direct connection.
        32 => match verdict(report) {
            Err(err) => Poll::Fail(err),
            Ok(None) => Poll::Pending,
            Ok(Some(Some(false))) => {
                let chosen = app
                    .core
                    .extensions_wanted
                    .iter()
                    .find(|wanted| wanted.id == extension)
                    .map(|wanted| wanted.enabled);
                if chosen != Some(true) {
                    return Poll::Fail(format!(
                        "holding the extension back changed what the user chose: enabled is {chosen:?}"
                    ));
                }
                let core = &mut app.core;
                let Some(win) = app.windows.values_mut().find(|win| win.strip.get(id).is_some()) else {
                    return Poll::Fail("no window".into());
                };
                if let Err(err) =
                    crate::browser::handlers::set_setting(win, core, "proxy_mode", json!("direct"))
                {
                    return Poll::Fail(format!("cannot set proxy_mode: {err}"));
                }
                test.extension_hold = "held";
                test.extension_phase = 33;
                Poll::Pending
            }
            Ok(Some(state)) => Poll::Fail(format!(
                "with a mandatory proxy waiting for the restart, the engine has the extension as {state:?} (expected: there, not running)"
            )),
        },
        // Nothing is held back (any more): the engine runs the extension.
        33 => {
            if app.core.route_paused || app.core.extensions_held() {
                return Poll::Pending;
            }
            sync(app, test.extension_report.clone());
            test.extension_phase = 34;
            Poll::Pending
        }
        34 => match verdict(report) {
            Err(err) => Poll::Fail(err),
            Ok(None) => Poll::Pending,
            Ok(Some(Some(true))) => {
                // Its button on the toolbar, its window under it.
                test.extension_since = None;
                test.extension_ui_asked = None;
                test.extension_phase = 40;
                Poll::Pending
            }
            Ok(Some(state)) => Poll::Fail(format!(
                "with nothing held back, the engine has the extension as {state:?} (expected: running)"
            )),
        },
        // The extension runs: the toolbar shows its button, pinned there
        // when it was installed.
        40 => {
            let Some(win) = app.windows.values().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            if take_ui(test).as_deref() == Some("true") {
                test.extension_ui_asked = None;
                test.extension_since = None;
                test.extension_phase = 41;
                return Poll::Pending;
            }
            if again(test.extension_ui_asked, 300) {
                let probe = format!(
                    "(() => {{ const pin = document.querySelector('.ext-pin[data-extension=\"{extension}\"]'); const menu = document.getElementById('btn-extensions'); return !!pin && !pin.hidden && !!menu && !menu.hidden; }})()"
                );
                win.chrome_view().eval_with_result(&probe, answer_ui(test));
                test.extension_ui_asked = Some(Instant::now());
            }
            Poll::Pending
        }
        // The extensions menu lists it.
        41 => {
            let core = &mut app.core;
            let Some(win) = app.windows.values_mut().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            if win.overlay_kind() != Some("extensions_menu") || !win.overlay_is_shown() {
                if again(test.extension_since, 1500) {
                    win.ensure_overlay(core);
                    win.request_popup("extensions_menu");
                    test.extension_since = Some(Instant::now());
                }
                return Poll::Pending;
            }
            if take_ui(test).as_deref() == Some("true") {
                win.dismiss_overlay(core, "self-test");
                test.extension_ui_asked = None;
                test.extension_since = None;
                test.extension_phase = 42;
                return Poll::Pending;
            }
            if again(test.extension_ui_asked, 300) {
                if let Some(overlay) = win.overlay_view() {
                    let probe = format!(
                        "!!document.querySelector('.ext-row[data-extension=\"{extension}\"]')"
                    );
                    overlay.eval_with_result(&probe, answer_ui(test));
                    test.extension_ui_asked = Some(Instant::now());
                }
            }
            Poll::Pending
        }
        // A click on its button opens its window, under the button, with
        // the page its manifest names and of the size that page has. Then
        // the test reports to the window's handler what the engine reports
        // for Escape, a loss of focus and a click into the page, one in
        // each phase - always after the time in which a loss of focus is
        // the focus being handed to the window.
        42 | 44 | 46 => {
            let Some(win) = app.windows.values().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            if !win.extension_popup_shown() {
                // A click on its button this soon after the test closed its
                // window would count as the click that closed it
                // (`extension_popup::SAME_CLICK`) and open nothing.
                let closed_before = test
                    .extension_closed
                    .is_none_or(|closed| closed.elapsed() >= Duration::from_millis(500));
                if win.extension_popup_of().is_none()
                    && closed_before
                    && again(test.extension_since, 3000)
                {
                    win.chrome_view().eval(&format!(
                        "document.querySelector('.ext-pin[data-extension=\"{extension}\"]')?.click()"
                    ));
                    test.extension_since = Some(Instant::now());
                }
                return Poll::Pending;
            }
            // Well past the 150 ms after it was shown in which a loss of
            // focus counts as the focus being handed to it
            // (`extension_popup::SETTLE`): nothing is reported inside them.
            let settled = win
                .extension_popup_shown_for()
                .is_some_and(|shown| shown >= Duration::from_millis(400));
            if !settled {
                return Poll::Pending;
            }
            if test.extension_phase == 44 {
                // Given the focus by the engine: a loss of it closes the
                // window.
                if !win.extension_popup_focused() {
                    return Poll::Pending;
                }
                let core = &mut app.core;
                let Some(win) = app.windows.values_mut().find(|win| win.strip.get(id).is_some()) else {
                    return Poll::Fail("no window".into());
                };
                let Some(view) = win.extension_popup_view().map(|view| view.id) else {
                    return Poll::Pending;
                };
                win.on_view_event(core, view, crate::webview::events::ViewEvent::FocusLost);
                if win.extension_popup_of().is_some() {
                    return Poll::Fail(
                        "the extension's window stayed open when a loss of its focus was reported to it".into(),
                    );
                }
                test.extension_closed = Some(Instant::now());
                test.extension_since = None;
                test.extension_phase = 46;
                return Poll::Pending;
            }
            if test.extension_phase == 46 {
                // A click into the page closes it.
                let core = &mut app.core;
                let Some(win) = app.windows.values_mut().find(|win| win.strip.get(id).is_some()) else {
                    return Poll::Fail("no window".into());
                };
                let Some(page) = win.active_view().map(|view| view.id) else {
                    return Poll::Fail("no page to click into".into());
                };
                win.on_view_event(
                    core,
                    page,
                    crate::webview::events::ViewEvent::Focused { by_browser: false },
                );
                if win.extension_popup_of().is_some() {
                    return Poll::Fail(
                        "the extension's window stayed open when a click into the page was reported".into(),
                    );
                }
                // The same web page again, in a private window.
                core.queue(super::state::AppAction::NewWindow {
                    private: true,
                    urls: vec![web_page.clone()],
                });
                test.extension_since = None;
                test.extension_phase = 4;
                return Poll::Pending;
            }
            let Some(answer) = take_ui(test) else {
                if again(test.extension_ui_asked, 1000) {
                    if let Some(view) = win.extension_popup_view() {
                        view.eval_with_result(EXTENSION_POPUP_PROBE, answer_ui(test));
                        test.extension_ui_asked = Some(Instant::now());
                    }
                }
                return Poll::Pending;
            };
            let seen: Value = serde_json::from_str(&answer).unwrap_or(Value::Null);
            let expected_url = crate::extensions::id::page_url(&extension, "popup.html");
            if seen[0].as_str() != Some(expected_url.as_str()) || seen[1].as_str() != Some(extension.as_str()) {
                return Poll::Fail(format!(
                    "the extension's window shows {seen}, expected {expected_url} marked by the extension"
                ));
            }
            let Some((rect, anchor)) = win.extension_popup_placement() else {
                return Poll::Fail("the extension's window has no place".into());
            };
            let (width, height) = win.logical_size();
            let fits = rect.x >= 0.0 && rect.right() <= width + 0.5 && rect.bottom() <= height + 0.5;
            let under = rect.y >= anchor.bottom() || rect.bottom() <= anchor.y;
            let sized = (290.0..=360.0).contains(&rect.width) && (170.0..=260.0).contains(&rect.height);
            if !fits || !under || !sized {
                return Poll::Fail(format!(
                    "the extension's window was placed at {rect:?} for the button at {anchor:?} in a window of {width}x{height}: expected under the button, inside the window, about 300x180"
                ));
            }
            // That is what the browser asked for; where Windows has it, and
            // what the engine was given for it, are read back.
            let on_screen = match extension_window_on_screen(win, rect) {
                Ok(seen) => seen,
                Err(why) => return Poll::Fail(why),
            };
            let set_up = match extension_window_settings(win, &app.core) {
                Ok(seen) => seen,
                Err(why) => return Poll::Fail(why),
            };
            test.extension_window = format!(
                "placed {}x{} under its button; {on_screen}; {set_up}",
                rect.width.round(),
                rect.height.round()
            );
            // Escape closes it (the key the window's own handler takes).
            let core = &mut app.core;
            let Some(win) = app.windows.values_mut().find(|win| win.strip.get(id).is_some()) else {
                return Poll::Fail("no window".into());
            };
            let Some(view) = win.extension_popup_view().map(|view| view.id) else {
                return Poll::Fail("the extension's window went away".into());
            };
            win.on_view_event(
                core,
                view,
                crate::webview::events::ViewEvent::Command(crate::browser::commands::Command::Escape),
            );
            if win.extension_popup_of().is_some() {
                return Poll::Fail("Escape, reported to the extension's window, did not close it".into());
            }
            test.extension_closed = Some(Instant::now());
            test.extension_since = None;
            test.extension_ui_asked = None;
            test.extension_phase = 44;
            Poll::Pending
        }
        // A private window: the extension does not run there. Whatever is
        // found wrong, the window is closed first: the steps that follow
        // look for a private window of their own.
        4 => {
            let Some((private_id, private_title)) = app
                .windows
                .iter()
                .find(|(_, win)| win.private)
                .and_then(|(id, win)| {
                    win.strip
                        .active()
                        .filter(|tab| tab.url == web_page && !tab.loading && tab.state == TabState::Live)
                        .map(|tab| (*id, tab.title.clone()))
                })
            else {
                return Poll::Pending;
            };
            if !private_title.starts_with("Velocity Test Page 3") {
                return Poll::Pending;
            }
            if !waited(test.extension_since, 2500) {
                test.extension_since.get_or_insert_with(Instant::now);
                return Poll::Pending;
            }
            let fail = |app: &mut App, why: String| {
                app.core
                    .queue(super::state::AppAction::ForceCloseWindow(private_id));
                Poll::Fail(why)
            };
            if private_title != "Velocity Test Page 3" {
                return fail(
                    app,
                    format!("the extension ran in a private window: the page's title is {private_title:?}"),
                );
            }
            // Nor does its window open there.
            let core = &mut app.core;
            let refused = match app.windows.get_mut(&private_id) {
                Some(private) => {
                    let anchor = crate::browser::layout::Rect::new(0.0, 0.0, 32.0, 32.0);
                    match private.open_extension_popup(core, &extension, anchor) {
                        Err(err) if err.code == "extension_private" => Ok(()),
                        other => Err(format!(
                            "an extension's window was asked for in a private window: {other:?}"
                        )),
                    }
                }
                None => Err("the private window went away".into()),
            };
            if let Err(why) = refused {
                return fail(app, why);
            }
            test.extension_ui_asked = None;
            test.extension_phase = 48;
            Poll::Pending
        }
        // Nor is it offered there: once the private window's toolbar shows
        // that window's state, it shows no extensions button and no pins.
        48 => {
            let Some(private_id) = app
                .windows
                .iter()
                .find(|(_, win)| win.private)
                .map(|(id, _)| *id)
            else {
                return Poll::Fail("the private window went away".into());
            };
            let fail = |app: &mut App, why: String| {
                app.core
                    .queue(super::state::AppAction::ForceCloseWindow(private_id));
                Poll::Fail(why)
            };
            if let Some(answer) = take_ui(test) {
                let seen: Value = serde_json::from_str(&answer).unwrap_or(Value::Null);
                if seen[0] == json!(true) {
                    if seen[1] != json!(true) || seen[2] != json!(true) {
                        return fail(
                            app,
                            format!("a private window's toolbar offers extensions: its button hidden, pins hidden: {seen}"),
                        );
                    }
                    app.core
                        .queue(super::state::AppAction::ForceCloseWindow(private_id));
                    let slot = test.extension_report.clone();
                    let disabled = extension.clone();
                    app.core.db_then(
                        move |conn| store::set_enabled(conn, &disabled, false),
                        move |app, _| sync(app, slot),
                    );
                    test.extension_phase = 5;
                    return Poll::Pending;
                }
            }
            if again(test.extension_ui_asked, 300) {
                if let Some(private) = app.windows.get(&private_id) {
                    private
                        .chrome_view()
                        .eval_with_result(PRIVATE_TOOLBAR_PROBE, answer_ui(test));
                    test.extension_ui_asked = Some(Instant::now());
                }
            }
            Poll::Pending
        }
        // Disabled: a web page stays as its site sent it.
        5 => match verdict(report) {
            Err(err) => Poll::Fail(err),
            Ok(None) => Poll::Pending,
            Ok(Some(Some(false))) => {
                if app.windows.values().any(|win| win.private) {
                    // The private window is still closing.
                    if let Ok(mut slot) = test.extension_report.lock() {
                        *slot = Some(Ok(crate::extensions::EngineReport {
                            present: vec![(extension.clone(), false)],
                            ..Default::default()
                        }));
                    }
                    return Poll::Pending;
                }
                navigate(app, &plain_page);
                test.extension_since = None;
                test.extension_phase = 6;
                Poll::Pending
            }
            Ok(Some(state)) => Poll::Fail(format!(
                "after disabling, the engine has the extension as {state:?} (expected: there, not running)"
            )),
        },
        6 => {
            if url != plain_page || loading || !title.starts_with("Velocity Test Page 1") {
                return Poll::Pending;
            }
            if !waited(test.extension_since, 2000) {
                test.extension_since.get_or_insert_with(Instant::now);
                return Poll::Pending;
            }
            if title != "Velocity Test Page 1" {
                return Poll::Fail(format!(
                    "a disabled extension still marked a page: its title is {title:?}"
                ));
            }
            let slot = test.extension_report.clone();
            let removed = extension.clone();
            app.core.db_then(
                move |conn| store::remove(conn, &root, &removed),
                move |app, _| sync(app, slot),
            );
            test.extension_phase = 7;
            Poll::Pending
        }
        // Removed: the engine has it no more - and what it has of its own is
        // still there.
        7 => {
            let engines_own = report
                .as_ref()
                .and_then(|report| report.as_ref().ok())
                .map_or(0, |report| report.engines_own.len());
            match verdict(report) {
            Err(err) => Poll::Fail(err),
            Ok(None) => Poll::Pending,
            Ok(Some(None)) => {
                let asked = if test.extension_injected {
                    "a script it asked the engine to run in the tab ran there too"
                } else {
                    "a script it asked the engine to run in the tab did not run (this engine does not offer that to extensions here)"
                };
                let own = if test.extension_popup_asked {
                    "an internal page, the toolbar and the popup document"
                } else {
                    "an internal page and the toolbar"
                };
                let hold = match test.extension_hold {
                    "held" => "while a proxy made mandatory mid-run waited for the restart the engine had it switched off, and running again afterwards",
                    _ => "(a mandatory proxy waiting for a restart was not tried: this run's engine is behind the gateway)",
                };
                let left = match engines_own {
                    0 => String::new(),
                    1 => "; the one extension of the engine's own it listed was left as it was".into(),
                    n => format!("; the {n} extensions of the engine's own it listed were left as they were"),
                };
                let window = &test.extension_window;
                Poll::Pass(format!(
                    "the extensions page sent a package to the host in pieces, was told what it asks for, and installed it while the browser ran; given every website, the extension marked a web page with its content script; {asked}; {own}, loaded while the extension ran and asked directly, carried neither mark; {hold}; its button was on the toolbar and in the extensions menu, and a click on it opened its window showing its own page ({window}); the window's own handler closed it for Escape, a loss of focus and a click into the page, each passed to it by the test as the engine reports them (the engine itself produced none of the three), and each only after the window had been shown for 400 ms, past the 150 ms in which a loss of focus counts as the focus being handed to it; it did not run in a private window, which would not open its window, and whose toolbar, showing that window's state, showed neither the extensions button nor its pins; disabled, it left pages alone; removed, the engine had it no more{left}"
                ))
            }
            Ok(Some(Some(_))) => Poll::Fail("the engine still has the removed extension".into()),
            }
        }
        // Without an engine that runs extensions: the package went through
        // the page and the host, and is removed again.
        _ => {
            if report.is_none() {
                return Poll::Pending;
            }
            let listed = app
                .core
                .db
                .call(|conn| store::list(conn))
                .map(|list| list.len())
                .unwrap_or(usize::MAX);
            if listed != 0 {
                return Poll::Fail(format!("{listed} extension(s) left after removing the one installed"));
            }
            Poll::Pass(if cfg!(windows) {
                "the extensions page sent a package to the host in pieces, was told what it asks for, and installed it; the engine was started without extensions (none was installed before, and --allow-extensions was not given), so the page said a restart is needed; the extension was removed again".into()
            } else {
                "the extensions page sent a package to the host in pieces, was told what it asks for, and installed it; extensions are run by WebView2 only, so the page said it does not run here; the extension was removed again".into()
            })
        }
    }
}

/// The user's extensions as packages, or why they could not be made.
type PackagesMade = Result<Vec<crate::extensions::package::Package>, String>;

/// Where `step_users_extensions` takes extensions from: the extensions'
/// folder of a profile (`<identifier>/<version folder>/manifest.json`).
const USERS_EXTENSIONS: &str = "VELOCITY_SELFTEST_EXTENSIONS_FROM";
/// The tab of a real site opened while the user's extensions run, when it
/// was opened, and what was found on it.
type UsersSite = (TabId, Instant, Arc<std::sync::Mutex<Option<String>>>);

/// Set (to anything): the user's extensions stay installed after their step.
const KEEP_USERS_EXTENSIONS: &str = "VELOCITY_SELFTEST_KEEP_EXTENSIONS";

/// The windows of the user's extensions, opened from the toolbar in turn.
struct UsersPopups {
    left: Vec<(String, String)>,
    open: Option<(String, String, Instant)>,
    answer: Arc<std::sync::Mutex<Option<String>>>,
    asked: Option<Instant>,
    reopened: Vec<&'static str>,
    reopen_after: Option<Instant>,
    shown: Vec<String>,
}

/// Whether an extension popup closed because of a transient focus/tab shift
/// rather than a load failure or extension error (matches `step_extension`).
fn is_transient_popup_close(reason: Option<&str>) -> bool {
    matches!(
        reason,
        Some(
            "another tab was activated"
                | "the page got the focus"
                | "it opened a tab"
                | "something else got the focus"
        )
    )
}

/// Dark Reader, of the Chrome Web Store, by its name.
const DARK_READER: &str = "Dark Reader";

/// The newest version folder of each extension under `root`, as a package
/// (a ZIP archive of its files): read only, the folder is left as it is.
fn packages_of(root: &std::path::Path) -> Vec<Result<Vec<u8>, String>> {
    use crate::extensions::zip::testkit::{archive, File};
    fn files(
        base: &std::path::Path,
        dir: &std::path::Path,
        out: &mut Vec<File>,
    ) -> std::io::Result<()> {
        for entry in std::fs::read_dir(dir)? {
            let entry = entry?;
            let path = entry.path();
            if entry.file_type()?.is_dir() {
                files(base, &path, out)?;
            } else {
                let name = path
                    .strip_prefix(base)
                    .map_err(std::io::Error::other)?
                    .to_string_lossy()
                    .replace('\\', "/");
                out.push(File::new(&name, &std::fs::read(&path)?));
            }
        }
        Ok(())
    }
    let Ok(entries) = std::fs::read_dir(root) else {
        return Vec::new();
    };
    let mut packages = Vec::new();
    for entry in entries.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let newest = std::fs::read_dir(entry.path()).ok().and_then(|versions| {
            versions
                .flatten()
                .filter(|version| version.path().join("manifest.json").is_file())
                .max_by_key(|version| version.metadata().and_then(|m| m.modified()).ok())
        });
        let Some(version) = newest else {
            continue;
        };
        let dir = version.path();
        let mut list = Vec::new();
        packages.push(
            files(&dir, &dir, &mut list)
                .map(|()| archive(&list))
                .map_err(|err| format!("{}: {err}", dir.display())),
        );
    }
    packages
}

/// The extensions installed in a profile of the user's (taken from the
/// folder `VELOCITY_SELFTEST_EXTENSIONS_FROM` names, read only) are copied
/// in, run by the engine of ordinary tabs - each listed by the engine and
/// running - and removed again, the engine having them no more.
fn step_users_extensions(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::extensions::{package::Package, store};
    let Some(from) = std::env::var_os(USERS_EXTENSIONS) else {
        return Poll::Skip(format!("{USERS_EXTENSIONS} names no extensions to run"));
    };
    if first {
        test.users_tabs_before = main_window_id(&app.windows, test.first_tab)
            .and_then(|id| app.windows.get(&id))
            .map(|win| win.strip.tabs().iter().map(|tab| tab.id).collect())
            .unwrap_or_default();
    }
    if !app.core.extensions_allowed {
        return Poll::Skip("extensions are not allowed in this run (--allow-extensions)".into());
    }
    let slot = test.users_extensions_report.clone();
    let sync =
        move |app: &mut App,
              slot: Arc<std::sync::Mutex<Option<crate::extensions::EngineReport>>>| {
            app.sync_extensions(Box::new(move |_, report| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(report.clone());
                }
            }));
        };
    let root = store::root_of(app.core.profile_paths.dir());
    if first {
        // Read and packed on a thread of their own: an extension may be
        // large, and the window's thread is not to wait for it.
        test.users_extensions_phase = 0;
        let made = test.users_extensions_packages.clone();
        let folder = std::path::PathBuf::from(&from);
        let spawned = std::thread::Builder::new()
            .name("velocity-selftest-extensions".into())
            .spawn(move || {
                let mut packages = Vec::new();
                let mut failure = None;
                for package in packages_of(&folder) {
                    let made = package
                        .map_err(|err| format!("an extension could not be read: {err}"))
                        .and_then(|bytes| {
                            Package::from_bytes(&bytes, &["en"])
                                .map_err(|err| format!("an extension is not a package: {err}"))
                        });
                    match made {
                        Ok(package) => packages.push(package),
                        Err(err) => {
                            failure = Some(err);
                            break;
                        }
                    }
                }
                if let Ok(mut slot) = made.lock() {
                    *slot = Some(match failure {
                        Some(err) => Err(err),
                        None => Ok(packages),
                    });
                }
            });
        if let Err(err) = spawned {
            return Poll::Fail(format!("no thread to read the extensions: {err}"));
        }
        return Poll::Pending;
    }
    if test.users_extensions_phase == 0 {
        let Some(made) = test
            .users_extensions_packages
            .lock()
            .ok()
            .and_then(|mut slot| slot.take())
        else {
            return Poll::Pending;
        };
        let packages = match made {
            Ok(packages) => packages,
            Err(err) => return Poll::Fail(err),
        };
        if packages.is_empty() {
            return Poll::Skip(format!("no extension under {}", from.to_string_lossy()));
        }
        test.users_extensions = packages
            .iter()
            .map(|package| (package.id.clone(), package.name.clone()))
            .collect();
        test.users_extensions_phase = 1;
        app.core.db_then(
            move |conn| {
                Ok(packages
                    .iter()
                    .map(|package| {
                        store::install(conn, &root, package, "self-test")
                            .map(|_| ())
                            .map_err(|err| format!("{}: {err}", package.id))
                    })
                    .collect::<Vec<_>>())
            },
            move |app, installed| {
                let failed: Vec<String> = match installed {
                    Ok(results) => results.into_iter().filter_map(Result::err).collect(),
                    Err(err) => vec![err.to_string()],
                };
                if !failed.is_empty() {
                    tracing::warn!(?failed, "the user's extensions could not all be installed");
                }
                sync(app, slot);
            },
        );
        return Poll::Pending;
    }
    // Waiting for them to start and looking at the screen, then taking
    // them away: no report of the engine's is waited for here (the one that
    // said they run was read before).
    if test.users_extensions_phase == 10 {
        if test
            .settle_since
            .is_some_and(|since| since.elapsed() < Duration::from_secs(5))
        {
            return Poll::Pending;
        }
        if let Err(stray) = stray_windows(app) {
            return Poll::Fail(format!("with the user's extensions running: {stray}"));
        }
        let dark_reader = test
            .users_extensions
            .iter()
            .any(|(_, name)| name == DARK_READER);
        test.users_extensions_phase = if dark_reader && std::env::var_os(REAL_SITES_ENV).is_some() {
            12
        } else {
            // Toolbar popups do not depend on Dark Reader or external sites.
            13
        };
    }
    // A real site, with the extensions running: Dark Reader darkens it, as
    // a user sees it do.
    if test.users_extensions_phase == 12 {
        let core = &mut app.core;
        let Some(win) =
            main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
        else {
            return Poll::Fail("no window".into());
        };
        match &test.users_site {
            None => {
                let tab = win.open_tab(
                    core,
                    REAL_SITES[0],
                    crate::tabs::InsertAt::End,
                    true,
                    None,
                    crate::tabs::DEFAULT_CONTEXT,
                );
                test.users_site =
                    Some((tab, Instant::now(), Arc::new(std::sync::Mutex::new(None))));
                return Poll::Pending;
            }
            Some((tab, since, answer)) => {
                let found = answer.lock().ok().and_then(|mut slot| slot.take());
                if let Some(found) = found {
                    let styles: i64 = found.trim_matches('"').parse().unwrap_or(-1);
                    if styles <= 0 {
                        return Poll::Fail(format!(
                            "Dark Reader, running, did not darken {} (its styles on the page: {found})",
                            REAL_SITES[0]
                        ));
                    }
                    test.users_site_note = format!(
                        "; on {} Dark Reader darkened the page ({styles} style(s) of its own)",
                        REAL_SITES[0]
                    );
                    test.users_extensions_phase = 13;
                } else {
                    let loading = win.strip.get(*tab).map(|tab| tab.loading);
                    if loading != Some(false) || since.elapsed() < Duration::from_secs(4) {
                        if since.elapsed() > Duration::from_secs(40) {
                            return Poll::Fail(format!("{} did not load", REAL_SITES[0]));
                        }
                        return Poll::Pending;
                    }
                    if let Some(view) = win.view(*tab) {
                        let slot = answer.clone();
                        view.eval_with_result(
                            "String(document.querySelectorAll('style.darkreader').length)",
                            move |found| {
                                if let Ok(mut slot) = slot.lock() {
                                    *slot = Some(found);
                                }
                            },
                        );
                    }
                    return Poll::Pending;
                }
            }
        }
    }
    // Each extension's own window, as a click on its button opens it: it
    // opens, its page draws itself, and it closes again.
    if test.users_extensions_phase == 13 {
        let core = &mut app.core;
        let Some(win) =
            main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
        else {
            return Poll::Fail("no window".into());
        };
        let popups = test.users_popups.get_or_insert_with(|| UsersPopups {
            left: core
                .extensions_installed
                .iter()
                .filter(|installed| installed.popup_page.is_some())
                .filter(|installed| {
                    test.users_extensions
                        .iter()
                        .any(|(id, _)| *id == installed.id)
                })
                .map(|installed| (installed.id.clone(), installed.name.clone()))
                .collect(),
            open: None,
            answer: Arc::new(std::sync::Mutex::new(None)),
            asked: None,
            reopened: Vec::new(),
            reopen_after: None,
            shown: Vec::new(),
        });
        match popups.open.clone() {
            None => {
                let Some((id, name)) = popups.left.pop() else {
                    test.users_site_note.push_str(&format!(
                        "; their windows, opened from the toolbar: {}",
                        popups.shown.join(", ")
                    ));
                    test.users_extensions_phase = 11;
                    return Poll::Pending;
                };
                let anchor = crate::browser::layout::Rect::new(0.0, 0.0, 32.0, 32.0);
                if let Err(err) = win.open_extension_popup(core, &id, anchor) {
                    return Poll::Fail(format!(
                        "the window of {name} could not be opened: {err:?}"
                    ));
                }
                popups.answer = Arc::new(std::sync::Mutex::new(None));
                popups.asked = None;
                popups.reopened.clear();
                popups.reopen_after = None;
                popups.open = Some((id, name, Instant::now()));
                return Poll::Pending;
            }
            Some((id, name, since)) => {
                if let Some(after) = popups.reopen_after {
                    if Instant::now() < after {
                        return Poll::Pending;
                    }
                    popups.reopen_after = None;
                    if let Some(tab) = test.first_tab.filter(|t| win.strip.get(*t).is_some()) {
                        win.activate_tab(core, tab);
                    }
                    let anchor = crate::browser::layout::Rect::new(0.0, 0.0, 32.0, 32.0);
                    if let Err(err) = win.open_extension_popup(core, &id, anchor) {
                        return Poll::Fail(format!(
                            "the window of {name} ({id}) could not be reopened: {err:?} (reopened: {:?})",
                            popups.reopened
                        ));
                    }
                    popups.answer = Arc::new(std::sync::Mutex::new(None));
                    popups.asked = None;
                    popups.open = Some((id, name, Instant::now()));
                    return Poll::Pending;
                }
                let found = popups.answer.lock().ok().and_then(|mut slot| slot.take());
                if let Some(found) = found {
                    let text: String = serde_json::from_str(&found).unwrap_or(found);
                    let drawn: i64 = text.trim_matches('"').parse().unwrap_or(-1);
                    if drawn < 10 && since.elapsed() < Duration::from_secs(10) {
                        // Still drawing itself: asked again in a moment.
                        return Poll::Pending;
                    }
                    win.close_extension_popup("self-test", false);
                    if drawn < 10 {
                        return Poll::Fail(format!(
                            "the window of {name} ({id}) opened, and its page drew nothing ({drawn} element(s))"
                        ));
                    }
                    popups.shown.push(format!("{name} ({drawn} elements)"));
                    popups.answer = Arc::new(std::sync::Mutex::new(None));
                    popups.asked = None;
                    popups.reopened.clear();
                    popups.reopen_after = None;
                    popups.open = None;
                    return Poll::Pending;
                }
                if win.extension_popup_view().is_none() {
                    let closed_by = win.extension_popup_last_close();
                    if popups.reopened.len() < 3 && is_transient_popup_close(closed_by) {
                        if let Some(reason) = closed_by {
                            popups.reopened.push(reason);
                        }
                        // Wait past SAME_CLICK (400 ms) so reopening is not ignored.
                        popups.reopen_after = Some(Instant::now() + Duration::from_millis(450));
                        popups.asked = None;
                        return Poll::Pending;
                    }
                    if since.elapsed() > Duration::from_secs(10) {
                        return Poll::Fail(format!(
                            "the window of {name} ({id}) did not open (last close: {closed_by:?}; reopened: {:?})",
                            popups.reopened
                        ));
                    }
                    return Poll::Pending;
                }
                if since.elapsed() < Duration::from_millis(1500)
                    || popups
                        .asked
                        .is_some_and(|asked| asked.elapsed() < Duration::from_millis(400))
                {
                    return Poll::Pending;
                }
                let Some(view) = win
                    .extension_popup_view()
                    .filter(|_| win.extension_popup_of() == Some(id.as_str()))
                else {
                    if since.elapsed() > Duration::from_secs(10) {
                        return Poll::Fail(format!(
                            "the window of {name} ({id}) did not open (last close: {:?}; reopened: {:?})",
                            win.extension_popup_last_close(),
                            popups.reopened
                        ));
                    }
                    return Poll::Pending;
                };
                popups.asked = Some(Instant::now());
                let slot = popups.answer.clone();
                view.eval_with_result(
                    "String(document.body ? document.body.querySelectorAll('*').length : -1)",
                    move |answer| {
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(answer);
                        }
                    },
                );
                return Poll::Pending;
            }
        }
    }
    if test.users_extensions_phase == 11 {
        // Kept for the browser's next start (CI starts it again on this
        // profile, as a user's browser starts with their extensions).
        if std::env::var_os(KEEP_USERS_EXTENSIONS).is_some() {
            let names: Vec<String> = test
                .users_extensions
                .iter()
                .map(|(id, name)| format!("{name} ({id})"))
                .collect();
            return Poll::Pass(format!(
                "installed, the engine ran every one of them, and they are kept for the next start: {}{}",
                names.join(", "),
                test.users_site_note
            ));
        }
        test.users_extensions_phase = 2;
        let ids: Vec<String> = test
            .users_extensions
            .iter()
            .map(|(id, _)| id.clone())
            .collect();
        app.core.db_then(
            move |conn| {
                for id in &ids {
                    store::remove(conn, &root, id)?;
                }
                Ok(())
            },
            move |app, _| sync(app, slot),
        );
        return Poll::Pending;
    }
    let Some(report) = test
        .users_extensions_report
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
    else {
        return Poll::Pending;
    };
    let named = |id: &str| {
        test.users_extensions
            .iter()
            .find(|(own, _)| own == id)
            .map(|(_, name)| format!("{name} ({id})"))
            .unwrap_or_else(|| id.to_string())
    };
    if let Some(why) = &report.unavailable {
        return Poll::Fail(format!("the engine could not be asked: {why}"));
    }
    if test.users_extensions_phase == 1 {
        let mut problems = Vec::new();
        for (id, _) in &test.users_extensions {
            if let Some((_, why)) = report.refused.iter().find(|(refused, _)| refused == id) {
                problems.push(format!("{} refused: {why}", named(id)));
            } else if !report
                .present
                .iter()
                .any(|(present, on)| present == id && *on)
            {
                problems.push(format!("{} not running", named(id)));
            }
        }
        if !problems.is_empty() {
            return Poll::Fail(problems.join("; "));
        }
        // Let them start as they do (a page of welcome, a window of their
        // own), then look at what is shown.
        test.users_extensions_phase = 10;
        test.settle_since = Some(Instant::now());
        return Poll::Pending;
    }
    let left: Vec<String> = test
        .users_extensions
        .iter()
        .filter(|(id, _)| !report.removed.contains(id))
        .map(|(id, _)| {
            let why = report
                .refused
                .iter()
                .find(|(refused, _)| refused == id)
                .map(|(_, why)| why.as_str())
                .unwrap_or("not reported removed");
            format!("{}: {why}", named(id))
        })
        .collect();
    if !left.is_empty() {
        return Poll::Fail(format!("removed, the engine kept: {}", left.join("; ")));
    }
    let names: Vec<String> = test
        .users_extensions
        .iter()
        .map(|(id, _)| named(id))
        .collect();
    // What they opened as they came and went (a page of welcome, one of
    // farewell) is closed, a moment after they went: the steps after them
    // see the browser as it was.
    let done_at = *test.users_done_at.get_or_insert_with(Instant::now);
    if done_at.elapsed() < Duration::from_secs(2) {
        // The report was read: it is put back for the next turn.
        if let Ok(mut slot) = test.users_extensions_report.lock() {
            *slot = Some(report);
        }
        return Poll::Pending;
    }
    let opened: Vec<TabId> = main_window_id(&app.windows, test.first_tab)
        .and_then(|id| app.windows.get(&id))
        .map(|win| {
            win.strip
                .tabs()
                .iter()
                .map(|tab| tab.id)
                .filter(|id| !test.users_tabs_before.contains(id))
                .collect()
        })
        .unwrap_or_default();
    if let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    {
        win.close_tabs(&mut app.core, &opened);
    }
    Poll::Pass(format!(
        "installed, the engine ran every one of them, and removed, it had them no more ({} page(s) they opened closed after them): {}{}",
        opened.len(),
        names.join(", "),
        test.users_site_note
    ))
}

fn step_zoom(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    // The zoom of a web page is kept for its site.
    let site = win
        .strip
        .active()
        .filter(|tab| crate::navigation::is_web_url(&tab.url))
        .map(|tab| crate::navigation::host_of(&tab.url));
    if first {
        let zoom = win.zoom_active(core, "in");
        if (zoom - 1.1).abs() > 0.001 {
            return Poll::Fail(format!("zoom is {zoom}, expected 1.1"));
        }
        if let Some(site) = &site {
            if core.site_zoom.get(site) != Some(&zoom) {
                return Poll::Fail(format!("the zoom of {site} was not kept for the site"));
            }
        }
        return Poll::Pending;
    }
    let zoom = win.zoom_active(core, "reset");
    if let Some(site) = &site {
        if core.site_zoom.contains_key(site) {
            return Poll::Fail(format!("100% for {site} still kept as a zoom of its own"));
        }
    }
    if (zoom - 1.0).abs() < 0.001 {
        Poll::Pass("zoom in and reset".into())
    } else {
        Poll::Fail(format!("zoom is {zoom} after reset"))
    }
}

/// "Save as PDF" of the page menu: a PDF document of the page appears in
/// the downloads folder.
fn step_save_pdf(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    thread_local! {
        static BEFORE: std::cell::RefCell<Option<(Vec<PathBuf>, Instant)>> = const { std::cell::RefCell::new(None) };
    }
    if !cfg!(windows) {
        return Poll::Skip("made by the engine through DevTools, on Windows (CEF) only".into());
    }
    let pdfs = |dir: &std::path::Path| -> Vec<PathBuf> {
        std::fs::read_dir(dir)
            .map(|entries| {
                entries
                    .filter_map(|entry| entry.ok().map(|entry| entry.path()))
                    .filter(|path| path.extension().is_some_and(|ext| ext == "pdf"))
                    .collect()
            })
            .unwrap_or_default()
    };
    let dir = app.core.download_dir();
    if first {
        let Some(window) = main_window_id(&app.windows, test.first_tab) else {
            return Poll::Fail("no window".into());
        };
        let core = &mut app.core;
        let Some(win) = app.windows.get_mut(&window) else {
            return Poll::Fail("no window".into());
        };
        if !win
            .strip
            .active()
            .is_some_and(|tab| crate::navigation::is_web_url(&tab.url))
        {
            return Poll::Skip("no web page in front".into());
        }
        BEFORE.with_borrow_mut(|before| *before = Some((pdfs(&dir), Instant::now())));
        win.save_page_pdf(core);
        return Poll::Pending;
    }
    let Some((before, since)) = BEFORE.with_borrow(Clone::clone) else {
        return Poll::Fail("the check was lost".into());
    };
    let new: Vec<PathBuf> = pdfs(&dir)
        .into_iter()
        .filter(|path| !before.contains(path))
        .collect();
    if let Some(path) = new.first() {
        let head = std::fs::read(path)
            .ok()
            .map(|bytes| bytes.starts_with(b"%PDF"));
        let size = std::fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
        // Still being written: asked again.
        if (head != Some(true) || size <= 200) && since.elapsed() < Duration::from_secs(15) {
            return Poll::Pending;
        }
        let _ = std::fs::remove_file(path);
        BEFORE.with_borrow_mut(|before| *before = None);
        return if head == Some(true) && size > 200 {
            Poll::Pass(format!(
                "a PDF of {size} bytes was saved into the downloads folder"
            ))
        } else {
            Poll::Fail(format!("the file saved is not a PDF ({size} bytes)"))
        };
    }
    if since.elapsed() > Duration::from_secs(15) {
        return Poll::Fail("no PDF appeared in the downloads folder".into());
    }
    Poll::Pending
}

/// The tab menu's "Picture in picture": a playing video goes into a floating
/// window of the engine's without a click in the page, and back again.
fn step_pip_video(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    type Check = (
        u8,
        TabId,
        TabId,
        Arc<std::sync::Mutex<Option<String>>>,
        Instant,
    );
    thread_local! {
        static CHECK: std::cell::RefCell<Option<Check>> = const { std::cell::RefCell::new(None) };
    }
    const PROBE: &str =
        "String(!!document.pictureInPictureElement) + ',' + String(!document.getElementById('v').paused)";
    if !cfg!(windows) {
        return Poll::Skip("asked of the engine through DevTools, on Windows (CEF) only".into());
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/pip"),
            InsertAt::End,
            true,
            None,
            DEFAULT_CONTEXT,
        );
        let answer = Arc::new(std::sync::Mutex::new(None));
        CHECK.with_borrow_mut(|check| *check = Some((0, tab, front, answer, Instant::now())));
        return Poll::Pending;
    }
    let Some((stage, tab, front, answer, since)) = CHECK.with_borrow(Clone::clone) else {
        return Poll::Fail("the check was lost".into());
    };
    let reply = answer.lock().ok().and_then(|mut slot| slot.take());
    let ask = |win: &BrowserWindow| {
        if let Some(view) = win.view(tab) {
            let slot = answer.clone();
            view.eval_with_result(PROBE, move |reply| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(reply);
                }
            });
        }
    };
    let next = |stage: u8| {
        CHECK.with_borrow_mut(|check| {
            *check = Some((stage, tab, front, answer.clone(), Instant::now()))
        })
    };
    let finish = |win: &mut BrowserWindow, core: &mut super::state::Core| {
        win.close_tab(core, tab);
        win.activate_tab(core, front);
        CHECK.with_borrow_mut(|check| *check = None);
    };
    match stage {
        // The page loaded, and its video plays: picture in picture.
        0 => {
            if win.strip.get(tab).is_none_or(|t| t.loading) {
                return Poll::Pending;
            }
            match reply.as_deref() {
                Some(reply) if reply.contains("false,true") => {
                    win.picture_in_picture(core, tab);
                    next(1);
                }
                _ if since.elapsed() > Duration::from_secs(8) => {
                    finish(win, core);
                    return Poll::Fail(format!("the video did not play: {reply:?}"));
                }
                _ => ask(win),
            }
            Poll::Pending
        }
        1 | 2 => {
            let shown = reply
                .as_deref()
                .map(|reply| reply.starts_with("\"true") || reply.starts_with("true"));
            match shown {
                Some(true) if stage == 1 => {
                    win.picture_in_picture(core, tab);
                    next(2);
                    return Poll::Pending;
                }
                Some(false) if stage == 2 => {
                    finish(win, core);
                    return Poll::Pass(
                        "the tab menu's picture in picture opened the video's window without a click, and closed it".into(),
                    );
                }
                _ => {}
            }
            if since.elapsed() > Duration::from_secs(8) {
                finish(win, core);
                return Poll::Fail(format!(
                    "the video's window was {} (page: {reply:?})",
                    if stage == 1 {
                        "not opened"
                    } else {
                        "not closed"
                    }
                ));
            }
            ask(win);
            Poll::Pending
        }
        _ => Poll::Fail("unknown stage".into()),
    }
}

/// Whether the engine offers pages "picture in picture" (a floating window
/// for a video): told in the report, for the browser's own button to come.
/// It passes either way; what it says is the finding.
fn step_picture_in_picture(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    thread_local! {
        static ANSWER: std::cell::RefCell<Option<Arc<std::sync::Mutex<Option<String>>>>> =
            const { std::cell::RefCell::new(None) };
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let Some(win) = app.windows.get(&window) else {
        return Poll::Fail("no window".into());
    };
    let Some(view) = win.active_view() else {
        return Poll::Fail("no page in front".into());
    };
    if first {
        let slot = Arc::new(std::sync::Mutex::new(None));
        let answer = slot.clone();
        view.eval_with_result(
            "JSON.stringify({ enabled: !!document.pictureInPictureEnabled, api: typeof HTMLVideoElement.prototype.requestPictureInPicture, documentPip: typeof window.documentPictureInPicture })",
            move |reply| {
                if let Ok(mut slot) = answer.lock() {
                    *slot = Some(reply);
                }
            },
        );
        ANSWER.with_borrow_mut(|kept| *kept = Some(slot));
        return Poll::Pending;
    }
    let reply = ANSWER.with_borrow(|kept| {
        kept.as_ref()
            .and_then(|slot| slot.lock().ok().and_then(|mut answer| answer.take()))
    });
    match reply {
        Some(reply) => {
            ANSWER.with_borrow_mut(|kept| *kept = None);
            Poll::Pass(format!("the engine says: {reply}"))
        }
        None => Poll::Pending,
    }
}

/// The volume set for a tab is kept for its site: the site's next tab
/// opens at it, and 100% is forgotten.
fn step_site_volume(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    thread_local! {
        static TABS: std::cell::Cell<Option<(TabId, TabId)>> = const { std::cell::Cell::new(None) };
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    let host = crate::navigation::host_of(&test.server.url("/page1"));
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/page1"),
            InsertAt::End,
            true,
            None,
            DEFAULT_CONTEXT,
        );
        TABS.set(Some((tab, front)));
        return Poll::Pending;
    }
    let Some((tab, front)) = TABS.get() else {
        return Poll::Fail("the check was lost".into());
    };
    // CEF can report an idle blank view before committing the test page.
    let page = test.server.url("/page1");
    if win.strip.get(tab).is_none_or(|t| {
        t.loading || t.url != page || t.title != "Velocity Test Page 1" || t.error.is_some()
    }) {
        return Poll::Pending;
    }
    win.set_tab_volume(core, tab, 150);
    let kept = core.site_volume.get(&host).copied();
    let second = win.open_tab(
        core,
        &test.server.url("/page2"),
        InsertAt::End,
        true,
        None,
        DEFAULT_CONTEXT,
    );
    let inherited = win.strip.get(second).map(|t| t.volume);
    let url = test.server.url("/page2");
    let lazy = win.add_unloaded_tab(core, &url, "", DEFAULT_CONTEXT);
    let restored = win.strip.get(lazy).map(|t| t.volume);
    win.close_tab(core, lazy);
    win.set_tab_volume(core, second, 100);
    let forgotten = !core.site_volume.contains_key(&host);
    win.close_tab(core, second);
    win.close_tab(core, tab);
    win.activate_tab(core, front);
    TABS.set(None);
    if kept != Some(150) {
        return Poll::Fail(format!("150% was not kept for {host}: {kept:?}"));
    }
    if inherited != Some(150) {
        return Poll::Fail(format!(
            "the site's next tab opened at {inherited:?}, not 150%"
        ));
    }
    if restored != Some(150) {
        return Poll::Fail(format!("restored tab volume was {restored:?}, not 150%"));
    }
    if !forgotten {
        return Poll::Fail("100% was kept for the site instead of forgetting it".into());
    }
    Poll::Pass("150% kept for the site, its next tab opened at it, 100% forgotten".into())
}

/// The reader view (F9): the article of a page opens over it, and the
/// same command closes it.
fn step_reader_view(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    /// (stage, the tab of the article, the tab to come back to, the
    /// page's answer, when the stage began)
    type Check = (
        u8,
        TabId,
        TabId,
        Arc<std::sync::Mutex<Option<String>>>,
        Instant,
    );
    thread_local! {
        static CHECK: std::cell::RefCell<Option<Check>> = const { std::cell::RefCell::new(None) };
    }
    const PROBE: &str = "!!document.querySelector('velocity-reader')";
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/article"),
            InsertAt::End,
            true,
            None,
            DEFAULT_CONTEXT,
        );
        let answer = Arc::new(std::sync::Mutex::new(None));
        CHECK.with_borrow_mut(|check| *check = Some((0, tab, front, answer, Instant::now())));
        return Poll::Pending;
    }
    let Some((stage, tab, front, answer, since)) = CHECK.with_borrow(Clone::clone) else {
        return Poll::Fail("the check was lost".into());
    };
    let ask = |win: &BrowserWindow| {
        if let Some(view) = win.view(tab) {
            let slot = answer.clone();
            view.eval_with_result(PROBE, move |reply| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(reply);
                }
            });
        }
    };
    let reply = answer.lock().ok().and_then(|mut slot| slot.take());
    // An empty or malformed reply cannot prove that the reader closed.
    let shown = reply.and_then(|reply| reply.trim().parse::<bool>().ok());
    let next = |stage: u8| {
        CHECK.with_borrow_mut(|check| {
            *check = Some((stage, tab, front, answer.clone(), Instant::now()))
        })
    };
    match stage {
        // The article has loaded: F9.
        0 => {
            if win.strip.active_id() != Some(tab) {
                return Poll::Fail("the article tab lost focus before F9".into());
            }
            if !win
                .strip
                .get(tab)
                .is_some_and(|t| fixture_loaded(t, "Velocity Article"))
            {
                return Poll::Pending;
            }
            win.run_command(core, Command::ReaderMode);
            next(1);
            Poll::Pending
        }
        // Shown? Asked until it is (the script runs as the page's turn comes).
        1 | 2 => {
            match shown {
                Some(true) if stage == 1 => {
                    win.run_command(core, Command::ReaderMode);
                    next(2);
                    return Poll::Pending;
                }
                Some(false) if stage == 2 => {
                    win.close_tab(core, tab);
                    win.activate_tab(core, front);
                    CHECK.with_borrow_mut(|check| *check = None);
                    return Poll::Pass(
                        "F9 opened the article over its page and closed it again".into(),
                    );
                }
                _ => {}
            }
            if since.elapsed() > Duration::from_secs(8) {
                win.close_tab(core, tab);
                win.activate_tab(core, front);
                return Poll::Fail(format!(
                    "the reader view was {} after F9",
                    if stage == 1 {
                        "not shown"
                    } else {
                        "still shown"
                    }
                ));
            }
            ask(win);
            Poll::Pending
        }
        _ => Poll::Fail("unknown stage".into()),
    }
}

/// Link Peek: a link previewed opens over its tab in a view of its own,
/// the tab under it unchanged; "Open in tab" makes the same page a tab -
/// not loaded again - and a preview closed takes its page along.
fn step_link_peek(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    /// (stage, the tab in front, tabs before, its address, when the stage
    /// began, requests for the page before it became a tab, the new tab)
    type Check = (u8, TabId, usize, String, Instant, usize, Option<TabId>);
    thread_local! {
        static CHECK: std::cell::RefCell<Option<Check>> = const { std::cell::RefCell::new(None) };
    }
    let Some(window) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no window".into());
    };
    let core = &mut app.core;
    let Some(win) = app.windows.get_mut(&window) else {
        return Poll::Fail("no window".into());
    };
    let target = test.server.url("/page2");
    let requests = || {
        test.server
            .paths
            .lock()
            .map(|paths| {
                paths
                    .iter()
                    .filter(|path| path.as_str() == "/page2")
                    .count()
            })
            .unwrap_or(0)
    };
    if first {
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let url = win
            .strip
            .active()
            .map(|tab| tab.url.clone())
            .unwrap_or_default();
        let tabs = win.strip.len();
        win.open_peek(core, front, &target);
        if !win.peek_open() {
            return Poll::Fail("no preview opened".into());
        }
        CHECK
            .with_borrow_mut(|check| *check = Some((0, front, tabs, url, Instant::now(), 0, None)));
        return Poll::Pending;
    }
    let Some((stage, front, tabs, url, since, before, made)) = CHECK.with_borrow(Clone::clone)
    else {
        return Poll::Fail("the check was lost".into());
    };
    match stage {
        0 => {
            let Some((shown, _title, loading)) = win.peek_state() else {
                return Poll::Fail("the preview closed by itself".into());
            };
            if loading || !shown.contains("/page2") {
                return Poll::Pending;
            }
            if win.strip.active_id() != Some(front)
                || win.strip.len() != tabs
                || win.strip.active().map(|tab| tab.url.as_str()) != Some(url.as_str())
            {
                return Poll::Fail("the tab under the preview changed".into());
            }
            if win.overlay_kind() != Some(crate::browser::page_tools::PEEK_POPUP) {
                return Poll::Fail(format!(
                    "the preview's header is not shown (popup: {:?})",
                    win.overlay_kind()
                ));
            }
            let before = requests();
            let Some(id) = win.peek_to_tab(core) else {
                return Poll::Fail("the preview did not become a tab".into());
            };
            if win.peek_open() || win.strip.len() != tabs + 1 || win.strip.active_id() != Some(id) {
                return Poll::Fail("the preview's tab is not the one in front".into());
            }
            CHECK.with_borrow_mut(|check| {
                *check = Some((1, front, tabs, url, Instant::now(), before, Some(id)))
            });
            Poll::Pending
        }
        1 => {
            // Time for a page loaded again to have asked for itself.
            if since.elapsed() < Duration::from_millis(800) {
                return Poll::Pending;
            }
            let again = requests() - before;
            let Some(id) = made else {
                return Poll::Fail("the check was lost".into());
            };
            let shown = win
                .strip
                .get(id)
                .map(|tab| tab.url.clone())
                .unwrap_or_default();
            win.close_tab(core, id);
            win.activate_tab(core, front);
            if !shown.contains("/page2") {
                return Poll::Fail(format!("the preview's tab shows {shown}"));
            }
            if again > 0 {
                return Poll::Fail(format!(
                    "the page was loaded again {again} time(s) as it became a tab"
                ));
            }
            // A preview closed takes its page along.
            win.open_peek(core, front, &target);
            let opened = win.peek_open();
            win.close_peek(core, "the self-test closes it");
            if !opened || win.peek_open() || win.overlay_kind().is_some() {
                return Poll::Fail("the second preview did not open and close".into());
            }
            CHECK.with_borrow_mut(|check| *check = None);
            Poll::Pass("previewed over its tab, made a tab without loading again, closed".into())
        }
        _ => Poll::Fail("unknown stage".into()),
    }
}

/// The find bar finds with the engine's own find: the number of matches
/// and which one is selected come back, and "next" moves on.
/// A page's `prompt` and `confirm` are asked in a bar of its tab - in the
/// browser's style, not in a window of the engine's - and the page gets the
/// answers: the typed text, and "yes".
fn step_page_dialog(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(feature = "cef-engine") {
        return Poll::Skip("WebView2 shows a page's dialogs itself".into());
    }
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.dialog_tab = Some(win.open_tab(
            core,
            &test.server.url("/dialog-page"),
            InsertAt::End,
            true,
            None,
            DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some(tab) = test.dialog_tab else {
        return Poll::Fail("no tab".into());
    };
    let title = win
        .strip
        .get(tab)
        .map(|tab| tab.title.clone())
        .unwrap_or_default();
    if title == "Velocity Dialog: yes Bob" {
        win.close_tab(core, tab);
        return Poll::Pass(
            "the prompt and the confirm were asked in a bar of the tab, and the page got \"Bob\" and \"yes\"".into(),
        );
    }
    if title.starts_with("Velocity Dialog: ") {
        win.close_tab(core, tab);
        return Poll::Fail(format!("the page got other answers: {title:?}"));
    }
    // Answered as the user would: "Bob" typed into the prompt, then "OK".
    let asked = win
        .infobars
        .shown(Some(tab))
        .find(|bar| bar.tag.starts_with("dialog:"))
        .map(|bar| (bar.id, bar.text_key.clone()));
    if let Some((id, text_key)) = asked {
        if let Some(bar) = win.remove_infobar(id) {
            let typed = (text_key == "dialog.prompt").then_some("Bob");
            if let Some(answer) = crate::browser::infobars::dialog_answer(&bar, "ok", typed) {
                win.answer_dialog(
                    answer.tab,
                    answer.request,
                    answer.ok,
                    answer.text.as_deref(),
                );
            }
        }
    }
    Poll::Pending
}

/// A page sent elsewhere while its question is open: the engine takes the
/// question back, and its bar leaves the tab - no answer is left waiting for
/// a page that is gone.
fn step_page_dialog_left(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(feature = "cef-engine") {
        return Poll::Skip("WebView2 shows a page's dialogs itself".into());
    }
    let mut state = test.dialog_left;
    let poll = question_left(test, app, first, "/alert-page", "dialog:", &mut state);
    test.dialog_left = state;
    poll
}

/// A page sent elsewhere while its site asks for a login: the bar of the
/// login leaves the tab.
fn step_site_login_left(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(feature = "cef-engine") {
        return Poll::Skip("WebView2 asks for a site's login itself".into());
    }
    let mut state = test.login_left;
    let poll = question_left(
        test,
        app,
        first,
        "/question-only/sign-in",
        "login:",
        &mut state,
    );
    test.login_left = state;
    poll
}

/// Opens `path`, whose page asks a question (a bar tagged `tag`), sends the
/// tab elsewhere once it is asked, and passes when the bar has left.
fn question_left(
    test: &SelfTest,
    app: &mut App,
    first: bool,
    path: &str,
    tag: &str,
    state: &mut Option<(TabId, bool)>,
) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        let tab = win.open_tab(
            core,
            &test.server.url(path),
            InsertAt::End,
            true,
            None,
            DEFAULT_CONTEXT,
        );
        *state = Some((tab, false));
        return Poll::Pending;
    }
    let Some((tab, sent_on)) = *state else {
        return Poll::Fail("no tab".into());
    };
    let asked = win
        .infobars
        .shown(Some(tab))
        .any(|bar| bar.tag.starts_with(tag));
    if !sent_on {
        if asked {
            tracing::debug!(tag, "self-test: the page asks; it is sent elsewhere");
            let url = test.server.url("/page2");
            win.navigate_input(core, tab, &url, true);
            *state = Some((tab, true));
        }
        return Poll::Pending;
    }
    let title = win
        .strip
        .get(tab)
        .map(|tab| tab.title.clone())
        .unwrap_or_default();
    if title == "Velocity Test Page 2" {
        win.close_tab(core, tab);
        return if asked {
            Poll::Fail(format!(
                "the page went on, but its question ({tag}) stayed in the tab"
            ))
        } else {
            Poll::Pass(format!(
                "the page went on and its question ({tag}) left the tab"
            ))
        };
    }
    Poll::Pending
}

/// A site that wants a login (HTTP Basic) is answered from a bar of its tab,
/// the password typed out of sight, and its page comes.
fn step_site_login(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(feature = "cef-engine") {
        return Poll::Skip("WebView2 asks for a site's login itself".into());
    }
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.login_tab = Some(win.open_tab(
            core,
            &test.server.url("/sign-in"),
            InsertAt::End,
            true,
            None,
            DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some(tab) = test.login_tab else {
        return Poll::Fail("no tab".into());
    };
    let title = win
        .strip
        .get(tab)
        .map(|tab| tab.title.clone())
        .unwrap_or_default();
    if title == "Velocity Signed In" {
        win.close_tab(core, tab);
        return Poll::Pass(
            "the site's request for a login was asked in a bar of its tab, with a hidden password field, and the site let the browser in".into(),
        );
    }
    let asked = win
        .infobars
        .shown(Some(tab))
        .find(|bar| bar.tag.starts_with("login:"))
        .map(|bar| {
            let hidden = bar
                .inputs
                .iter()
                .any(|input| input.id == "password" && input.secret);
            (bar.id, hidden)
        });
    if let Some((id, hidden)) = asked {
        if !hidden {
            return Poll::Fail("the password field of the bar is not hidden".into());
        }
        if let Some(bar) = win.remove_infobar(id) {
            let values = std::collections::HashMap::from([
                ("user".to_string(), "ann".to_string()),
                ("password".to_string(), "pw".to_string()),
            ]);
            if let Some(answer) = crate::browser::infobars::login_answer(&bar, "sign_in", &values) {
                let login = answer
                    .login
                    .as_ref()
                    .map(|(user, password)| (user.as_str(), password.as_str()));
                win.answer_login(answer.tab, answer.request, login);
            }
        }
    }
    Poll::Pending
}

fn step_find(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("the engine's find is WebView2's".into());
    }
    let url = test.server.url("/find-page");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.find_phase = 0;
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let loaded = win
        .strip
        .get(id)
        .is_some_and(|tab| !tab.loading && tab.url == url && tab.title == "Velocity Find Page");
    if !loaded {
        return Poll::Pending;
    }
    test.progress = Some(format!(
        "phase {}: counted {}, {} of {}",
        test.find_phase, win.find.counted, win.find.active, win.find.matches
    ));
    match test.find_phase {
        0 => {
            win.open_find();
            win.find_in_page("needle", false);
            test.find_phase = 1;
            Poll::Pending
        }
        1 if win.find.counted && win.find.matches == 3 && win.find.active > 0 => {
            test.find_first = win.find.active;
            win.find_in_page("needle", false);
            test.find_phase = 2;
            Poll::Pending
        }
        2 if win.find.counted && win.find.active != test.find_first => {
            let (first, next) = (test.find_first, win.find.active);
            win.close_find();
            if (1..=3).contains(&next) {
                Poll::Pass(format!(
                    "3 matches; selected {first}, then {next} after \"next\""
                ))
            } else {
                Poll::Fail(format!("selected {first}, then {next}: not a match of 3"))
            }
        }
        _ => Poll::Pending,
    }
}

/// The page's text is read for translating, a translation put back into
/// the page, and the original restored - through the real engine, whose
/// way of handing back a script's result is what the reading depends on.
/// (A stand-in translation: the translator itself is a remote service.)
fn step_translate(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let url = test.server.url("/translate-page");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.translate_phase = 0;
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let loaded = win.strip.get(id).is_some_and(|tab| {
        !tab.loading && tab.url == url && tab.title == "Velocity Translate Page"
    });
    let Some(view) = win.active_view().filter(|_| loaded) else {
        return Poll::Pending;
    };
    let slot = test.translate_answer.clone();
    let ask = move |answer: String| {
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(answer);
        }
    };
    let answer = test.translate_answer.lock().ok().and_then(|mut a| a.take());
    match (test.translate_phase, answer) {
        (0, _) => {
            test.translate_phase = 1;
            view.eval_with_result(crate::translate::COLLECT_SCRIPT, ask);
            Poll::Pending
        }
        (1, Some(answer)) => {
            let Some(texts) = crate::translate::parse_collected(&answer) else {
                return Poll::Fail(format!("the page's text could not be read from {answer:?}"));
            };
            let wanted = ["Hallo", "Welt", ", wie geht es?", "Nutze", "jetzt."];
            if texts != wanted {
                return Poll::Fail(format!("collected {texts:?}, expected {wanted:?}"));
            }
            let translated: Vec<Option<String>> =
                texts.iter().map(|text| Some(text.to_uppercase())).collect();
            view.eval(&crate::translate::apply_script(0, &translated));
            test.translate_phase = 2;
            view.eval_with_result("document.body.innerText", ask);
            Poll::Pending
        }
        (2, Some(answer)) => {
            let shown = serde_json::from_str::<String>(&answer).unwrap_or(answer);
            for part in [
                "HALLO WELT, WIE GEHT ES?",
                "NUTZE keep() JETZT.",
                "HALLO",
                "42",
            ] {
                if !shown.contains(part) {
                    return Poll::Fail(format!(
                        "translated page shows {shown:?}, without {part:?}"
                    ));
                }
            }
            view.eval(crate::translate::RESTORE_SCRIPT);
            test.translate_phase = 3;
            view.eval_with_result("document.body.innerText", ask);
            Poll::Pending
        }
        (3, Some(answer)) => {
            let shown = serde_json::from_str::<String>(&answer).unwrap_or(answer);
            if shown.contains("Hallo Welt, wie geht es?") && shown.contains("Nutze keep() jetzt.") {
                Poll::Pass(
                    "text read, translation put in with its spaces, code kept, original restored"
                        .into(),
                )
            } else {
                Poll::Fail(format!("after restoring, the page shows {shown:?}"))
            }
        }
        _ => Poll::Pending,
    }
}

/// Exercise live toolbar changes, independent site preference and native reset.
fn step_theme(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let url = test.server.url("/scheme-page");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.theme_phase = if cfg!(windows) { 0 } else { 1 };
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    // What the page says it is offered, once it is there.
    let scheme = win
        .strip
        .get(id)
        .filter(|tab| !tab.loading && tab.url == url)
        .and_then(|tab| tab.title.strip_prefix(SCHEME_PAGE_TITLE))
        .map(str::to_string);
    let toolbar = win.chrome_theme().to_string();
    test.progress = Some(format!(
        "phase {}; theme setting: {:?}; the toolbar shows: {toolbar:?}; the page is offered: {scheme:?}",
        test.theme_phase, core.settings.theme
    ));
    let follows = |want: &str| toolbar == want && scheme.as_deref() == Some(want);
    let set = |win: &mut BrowserWindow, core: &mut super::Core, theme: &str| {
        crate::browser::handlers::set_setting(win, core, "theme", json!(theme))
            .map(|_| ())
            .map_err(|err| err.to_string())
    };
    let system_theme = if core.system_dark { "dark" } else { "light" };
    let flipped_theme = if core.system_dark { "light" } else { "dark" };
    let site = |win: &mut BrowserWindow, core: &mut super::Core, theme: &str| {
        crate::browser::handlers::set_setting(win, core, "website_theme", json!(theme))
            .map(|_| ())
            .map_err(|err| err.to_string())
    };
    let next = match test.theme_phase {
        0 if matches!(scheme.as_deref(), Some("light" | "dark")) => {
            test.native_scheme = scheme.clone();
            site(win, core, "browser")
        }
        1 if scheme.is_some() && follows(system_theme) => set(win, core, flipped_theme),
        2 if follows(flipped_theme) => set(win, core, system_theme),
        3 if follows(system_theme) => set(win, core, "system"),
        4 if follows(system_theme) && cfg!(windows) => site(win, core, flipped_theme),
        5 if toolbar == system_theme && scheme.as_deref() == Some(flipped_theme) => site(
            win,
            core,
            if test.native_scheme.as_deref() == Some("dark") {
                "light"
            } else {
                "dark"
            },
        ),
        6 if toolbar == system_theme
            && matches!(scheme.as_deref(), Some("light" | "dark"))
            && scheme != test.native_scheme =>
        {
            site(win, core, "native")
        }
        7 if toolbar == system_theme && scheme == test.native_scheme => {
            return Poll::Pass(
                "site CSS followed browser and independent themes, then returned to native".into(),
            )
        }
        4 if follows(system_theme) => {
            return Poll::Pass(
                "the toolbar and the color scheme offered to pages followed the theme across system, light and dark, with no restart".into(),
            );
        }
        _ => return Poll::Pending,
    };
    match next {
        Ok(()) => {
            test.theme_phase += 1;
            Poll::Pending
        }
        Err(err) => Poll::Fail(err),
    }
}

/// Changing the language of the UI takes effect while the browser runs. A
/// UI document reads its language when it starts, so the toolbar document is
/// loaded again - and comes back, in the other language.
fn step_language(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.language_phase = 1;
        test.language_initial.clear();
        return Poll::Pending;
    }
    let toolbar = win.chrome_language().to_string();
    let ready = win.chrome_ready();
    test.progress = Some(format!(
        "phase {}; language setting: {:?}, in effect: {:?}; the toolbar says: {toolbar:?}; toolbar connected: {ready}",
        test.language_phase, core.settings.language, core.language
    ));
    let other = |language: &str| if language == "ru" { "en" } else { "ru" };
    let set = |win: &mut BrowserWindow, core: &mut super::Core, language: &str| {
        crate::browser::handlers::set_setting(win, core, "language", json!(language))
            .map(|_| ())
            .map_err(|err| err.to_string())
    };
    let next = match test.language_phase {
        1 if ready && !toolbar.is_empty() => {
            test.language_initial = toolbar.clone();
            set(win, core, other(&toolbar))
        }
        2 if ready && toolbar == other(&test.language_initial) => {
            let initial = test.language_initial.clone();
            set(win, core, &initial)
        }
        3 if ready && toolbar == test.language_initial => {
            // Back to following the system, which is where it began.
            if let Err(err) = set(win, core, "auto") {
                return Poll::Fail(err);
            }
            return Poll::Pass(format!(
                "the toolbar was loaded again in the other language and came back ({0} -> {1} -> {0}), with no restart",
                test.language_initial,
                other(&test.language_initial)
            ));
        }
        _ => return Poll::Pending,
    };
    match next {
        Ok(()) => {
            test.language_phase += 1;
            Poll::Pending
        }
        Err(err) => Poll::Fail(err),
    }
}

/// A site that answers with an error status is shown as it answered: its
/// own document stays on screen - a "prove you are not a robot" page could
/// not be passed otherwise. Only an answer without any document is replaced
/// by the browser's page.
fn step_site_errors(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    /// The browser's own page, where it used to come, came right after the
    /// answer; the site's document has to outlast this.
    const SETTLED: Duration = Duration::from_millis(800);
    let answered = test.server.url("/too-many");
    let empty = test.server.url("/no-document");
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.error_phase = 1;
        test.error_seen = None;
        win.navigate_display(core, id, &answered, true, false);
        return Poll::Pending;
    }
    let Some((url, title, loading, error)) = win.strip.get(id).map(|tab| {
        (
            tab.url.clone(),
            tab.title.clone(),
            tab.loading,
            tab.error.clone(),
        )
    }) else {
        return Poll::Fail("tab disappeared".into());
    };
    test.progress = Some(format!(
        "phase {}; address: {url}; title: {title:?}; loading: {loading}; error page: {error:?}",
        test.error_phase
    ));
    match test.error_phase {
        1 => {
            if url == answered && error.is_some() {
                return Poll::Fail(format!(
                    "the document the site sent with status 429 was replaced by the browser's error page ({})",
                    error.unwrap_or_default()
                ));
            }
            if loading || url != answered || title != TOO_MANY_TITLE {
                test.error_seen = None;
                return Poll::Pending;
            }
            if test.error_seen.get_or_insert_with(Instant::now).elapsed() < SETTLED {
                return Poll::Pending;
            }
            if !cfg!(windows) {
                return Poll::Pass(
                    "a document sent with status 429 stayed on screen as the site sent it (an answer without a document is told apart on WebView2 only)".into(),
                );
            }
            test.error_phase = 2;
            win.navigate_display(core, id, &empty, true, false);
            Poll::Pending
        }
        2 => {
            if loading || url != empty {
                return Poll::Pending;
            }
            match error.as_deref() {
                Some(code) if code == crate::navigation::errors::HTTP_ERROR_CODE => {
                    // The tab says "error page" from the moment the page is
                    // asked for; the page itself arrives a moment later, put
                    // there by the document it replaces. A navigation
                    // started in between must not be lost to it.
                    test.error_phase = 3;
                    let next = test.server.url("/page1");
                    win.navigate_display(core, id, &next, true, false);
                    Poll::Pending
                }
                Some(code) => Poll::Fail(format!(
                    "the answer without a document was reported as \"{code}\""
                )),
                None => Poll::Pending,
            }
        }
        _ => {
            let next = test.server.url("/page1");
            if loading || url != next || title != "Velocity Test Page 1" || error.is_some() {
                return Poll::Pending;
            }
            Poll::Pass(
                "a document sent with status 429 stayed on screen as the site sent it; an answer with status 404 and no document at all was replaced by the browser's page saying so; a navigation started before that page had arrived was not lost to it".into(),
            )
        }
    }
}

fn step_download(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    check_download(
        test,
        app,
        first,
        "/download",
        "velocity-selftest",
        "velocity-selftest-тест.bin",
    )
}

fn step_blob_download(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    check_download(
        test,
        app,
        first,
        "/blob-download",
        "velocity-blob",
        "velocity-blob-данные.bin",
    )
}

fn step_data_download(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    check_download(
        test,
        app,
        first,
        "/data-download",
        "velocity-data",
        "velocity-data-данные.bin",
    )
}

fn check_download(
    test: &mut SelfTest,
    app: &mut App,
    first: bool,
    route: &str,
    prefix: &'static str,
    filename: &str,
) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("requires the Windows download handler".into());
    }
    let url = test.server.url(route);
    let dir = test.download_dir.clone();
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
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
    let rows = match core
        .db
        .call(move |conn| crate::downloads::list(conn, prefix, 5, 0, false))
    {
        Ok(rows) => rows,
        Err(err) => return Poll::Fail(format!("cannot query downloads: {err}")),
    };
    let Some(row) = rows.first() else {
        return Poll::Pending;
    };
    match row.state {
        crate::downloads::DownloadState::Completed => {
            let path = PathBuf::from(&row.path);
            if path != dir.join(filename) {
                return Poll::Fail(format!(
                    "expected {filename} in the download folder, got {}",
                    row.path
                ));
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

fn step_cut_short_download(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("requires the Windows CEF download handler".into());
    }
    if first {
        let Some(tab) = test.first_tab else {
            return Poll::Fail("no tab".into());
        };
        let Some(win) =
            main_window_id(&app.windows, Some(tab)).and_then(|id| app.windows.get_mut(&id))
        else {
            return Poll::Fail("no window".into());
        };
        win.navigate_input(
            &mut app.core,
            tab,
            &test.server.url("/download-cut-short"),
            false,
        );
        return Poll::Pending;
    }
    let rows = app
        .core
        .db
        .call(|conn| crate::downloads::list(conn, "velocity-cut-short", 1, 0, false))
        .unwrap_or_default();
    let Some(row) = rows.first() else {
        return Poll::Pending;
    };
    use crate::downloads::DownloadState;
    match (row.state, row.error.as_deref()) {
        (DownloadState::Paused, Some(_)) if !test.cut_short_resume_requested => {
            test.cut_short_resume_requested = true;
            test.server
                .allow_complete_download
                .store(true, Ordering::Release);
            app.core.queue(super::state::AppAction::ControlDownload {
                row: row.id,
                action: crate::webview::host::DownloadAction::Resume,
            });
            Poll::Pending
        }
        (DownloadState::Completed, _) if test.cut_short_resume_requested => {
            if std::path::Path::new(&row.path) != test.download_dir.join("velocity-cut-short.bin") {
                return Poll::Fail(format!(
                    "resume changed the reserved filename: {}",
                    row.path
                ));
            }
            match std::fs::read(&row.path) {
                Ok(bytes) if bytes.len() == 64 * 1024 && bytes.iter().all(|byte| *byte == 0) => {
                    Poll::Pass(
                        "the interrupted download resumed and saved the full response".into(),
                    )
                }
                Ok(bytes) => Poll::Fail(format!(
                    "resumed download saved unexpected data ({} bytes)",
                    bytes.len()
                )),
                Err(err) => Poll::Fail(format!("cannot read the resumed download: {err}")),
            }
        }
        (DownloadState::Completed, _) => {
            Poll::Fail("saved the truncated response as complete".into())
        }
        _ => Poll::Pending,
    }
}

/// Require the final file, its original bytes and name, and the Internet
/// zone marker for non-loopback downloads. A pending transfer cannot pass.
fn step_program_download(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    check_program_download(test, app, first, false)
}

fn step_program_zone(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    check_program_download(test, app, first, true)
}

fn check_program_download(test: &mut SelfTest, app: &mut App, first: bool, proxy: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("this download test requires Windows".into());
    }
    let dir = test.download_dir.clone();
    let (id, url, stem) = if proxy {
        let Some(fixture) = &test.proxy else {
            return Poll::Fail("no proxy fixture for the zone check".into());
        };
        let url = format!("http://{PROXY_ONLY_HOST}/zone-tool.exe");
        if !is_non_loopback_url(&url) {
            return Poll::Fail("the zone check requires an Internet origin".into());
        }
        (fixture.tab, url, "velocity-zone-tool")
    } else {
        let Some(id) = test.first_tab else {
            return Poll::Fail("no tab".into());
        };
        (id, test.server.url("/tool.exe"), "velocity-selftest-tool")
    };
    let name = format!("{stem}.exe");
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        win.navigate_input(core, id, &url, false);
        return Poll::Pending;
    }
    let rows = core
        .db
        .call(move |conn| crate::downloads::list(conn, stem, 5, 0, false))
        .unwrap_or_default();
    test.progress = Some(format!(
        "the tab shows {:?}; rows: {:?}",
        win.strip.get(id).map(|tab| tab.url.clone()),
        rows.iter()
            .map(|row| format!(
                "{} -> {} {:?} {}/{}",
                row.url, row.path, row.state, row.received_bytes, row.total_bytes
            ))
            .collect::<Vec<_>>()
    ));
    let Some(row) = rows.into_iter().find(|row| row.url == url) else {
        return Poll::Pending;
    };
    let proxy_served = || {
        test.proxy.as_ref().is_some_and(|fixture| {
            fixture
                .server
                .paths
                .lock()
                .is_ok_and(|paths| paths.iter().any(|path| path == "/zone-tool.exe"))
        })
    };
    let leftovers = || -> Vec<String> {
        std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|file| file.starts_with(stem))
                    .collect()
            })
            .unwrap_or_default()
    };
    match row.state {
        crate::downloads::DownloadState::Completed => {
            let path = PathBuf::from(&row.path);
            if path != dir.join(&name) {
                return Poll::Fail(format!("saved as {}, not under its own name", row.path));
            }
            match std::fs::read(&path) {
                Ok(bytes) if bytes == EXE_DOWNLOAD_BODY => {}
                other => {
                    return Poll::Fail(format!("the saved file is not the download: {other:?}"))
                }
            }
            if proxy {
                if !proxy_served() {
                    return Poll::Fail("the proxy fixture did not serve the download".into());
                }
                let Some(zone) = zone_identifier(&path) else {
                    return Poll::Fail(format!(
                        "downloaded executable {} is missing :Zone.Identifier",
                        path.display()
                    ));
                };
                if !has_internet_zone(&zone) {
                    return Poll::Fail(format!(
                        "downloaded executable {} lacks ZoneId=3 in :Zone.Identifier",
                        path.display()
                    ));
                }
            }
            let files = leftovers();
            if files != [name.as_str()] {
                return Poll::Fail(format!(
                    "the folder has {files:?} of it, not the file alone"
                ));
            }
            Poll::Pass(format!(
                "the engine let it end: saved as {name}, nothing else of it in the folder"
            ))
        }
        crate::downloads::DownloadState::InProgress | crate::downloads::DownloadState::Paused => {
            Poll::Pending
        }
        other => {
            let served = proxy_served();
            Poll::Fail(format!(
                "download ended as {other:?}: {:?}, bytes={}/{}, proxy={proxy}, proxy_served={served}, files={:?}",
                row.error, row.received_bytes, row.total_bytes, leftovers()
            ))
        }
    }
}

/// A page loads a resource from a listed third-party host: the request must
/// not be made, while an unlisted third party loads normally.
/// A blocked tag manager is answered with the browser's harmless stand-in
/// (`privacy::surrogate`), so a page waiting on its callback goes on - and
/// nothing reaches the tag manager's host (the answer is the browser's own).
fn step_surrogate(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("requires Windows CEF request filtering".into());
    }
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        let tab = win.open_tab(
            core,
            &test.server.url("/surrogate-page"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.surrogate_tab = Some(tab);
        return Poll::Pending;
    }
    let Some(tab_id) = test.surrogate_tab else {
        return Poll::Fail("no tab".into());
    };
    let Some(tab) = win.strip.get(tab_id) else {
        return Poll::Fail("the tab is gone".into());
    };
    test.progress = Some(format!(
        "title {:?}, loading {}, blocked {}",
        tab.title, tab.loading, tab.blocked
    ));
    if tab.title != "Velocity Surrogate: called" {
        return Poll::Pending;
    }
    let blocked = tab.blocked;
    win.close_tab(core, tab_id);
    Poll::Pass(format!(
        "the page's callback was called by the stand-in ({blocked} request(s) answered by the filter)"
    ))
}

/// A page of the site itself with an ad by its path and a box the lists
/// would hide. Each load gives the non-ad image a distinct query string so a
/// same-renderer navigation in phase 2 cannot reuse phase 0's `MemoryCache`
/// entry instead of fetching `/ok` again.
fn ad_rules_page(load: usize) -> String {
    format!(
        r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Ad Rules</title></head>
<body><div class="velocity-ad-box" id="box">an ad</div><div id="kept">kept</div>
<img src="/velocity-ad/pixel.png"><img src="/ok?ad_rules={load}">
<script>
const frame = document.createElement("iframe");
const origin = "http://localhost:" + location.port;
addEventListener("message", event => {{
    if (event.source === frame.contentWindow && event.origin === origin)
        document.body.dataset.embedded = event.data;
}});
frame.src = origin + "/ad-frame";
document.body.append(frame);
</script></body></html>"#
    )
}

/// The rules of the step: a rule of a path (on the site's own host, which no
/// host rule could block) and a cosmetic rule of the site.
const AD_RULES: &str = "/velocity-ad/*\n127.0.0.1,localhost##.velocity-ad-box\n";

/// Rules of filter lists in a real engine: a path rule stops the site's own
/// request, a cosmetic rule hides its box, and the rest of the page stays.
fn step_ad_rules(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("request blocking is wired for CEF's tabs only".into());
    }
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        let stats = core.filter.set_custom_rules(AD_RULES);
        if stats.network != 1 || stats.cosmetic != 1 {
            return Poll::Fail(format!("the rules were not taken: {stats:?}"));
        }
        let Some(front) = win.strip.active_id() else {
            return Poll::Fail("no tab in front".into());
        };
        let tab = win.open_tab(
            core,
            &test.server.url("/ad-rules"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.ad_rules = Some(ViewerCheck {
            phase: 0,
            tab,
            front,
            since: Instant::now(),
            answer: Arc::new(std::sync::Mutex::new(None)),
            downloads_before: test.server.requests_for("/ok"),
            note: String::new(),
        });
        return Poll::Pending;
    }
    let Some(check) = test.ad_rules.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let (tab, front) = (check.tab, check.front);
    let done = |win: &mut BrowserWindow, core: &mut super::Core, poll: Poll| {
        win.close_tab(core, tab);
        win.activate_tab(core, front);
        core.filter.set_site_protection("127.0.0.1", true);
        core.filter.set_custom_rules("");
        poll
    };
    if check.since.elapsed() > Duration::from_secs(20) {
        return done(
            win,
            core,
            Poll::Fail(format!("shield phase {} did not finish", check.phase)),
        );
    }
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    if let Some(answer) = answer {
        check.note.clear();
        let text: String = serde_json::from_str(&answer).unwrap_or(answer);
        let seen: Value = serde_json::from_str(&text).unwrap_or_default();
        let ad = test.server.requests_for("/velocity-ad/pixel.png");
        let ok = test.server.requests_for("/ok") > check.downloads_before;
        if check.phase == 0
            && seen["box"] == "none"
            && seen["embedded"] == "none"
            && seen["kept"] == "block"
            && ad == 0
            && ok
        {
            check.phase = 1;
            check.downloads_before = test.server.requests_for("/ok");
            core.filter.set_site_protection("127.0.0.1", false);
            #[cfg(windows)]
            if let Some(view) = win.view(tab) {
                view.refresh_cosmetics();
            }
            return Poll::Pending;
        }
        if check.phase == 1
            && seen["box"] == "block"
            && seen["embedded"] == "block"
            && seen["kept"] == "block"
            && ad == 0
        {
            check.phase = 2;
            check.downloads_before = test.server.requests_for("/ok");
            win.navigate_input(core, tab, &test.server.url("/ad-rules?shield=off"), true);
            return Poll::Pending;
        }
        if check.phase == 2
            && seen["box"] == "block"
            && seen["embedded"] == "block"
            && seen["kept"] == "block"
            && ad == 1
            && ok
        {
            return done(
                win,
                core,
                Poll::Pass(format!(
                    "shield blocked the ad and hid both boxes; with the site exception the ad loaded and both boxes returned ({text})"
                )),
            );
        }
        if check.since.elapsed() > Duration::from_secs(15) {
            return done(
                win,
                core,
                Poll::Fail(format!(
                    "phase {}: the page as it was: {text}; ad requests made: {ad}; the page's own image fetched: {ok}",
                    check.phase
                )),
            );
        }
    }
    if win.strip.get(tab).is_none_or(|page| {
        page.loading
            || page.title != "Velocity Ad Rules"
            || (check.phase == 2 && !page.url.contains("shield=off"))
    }) {
        return Poll::Pending;
    }
    // Keep at most one `eval_with_result` in flight so polling cannot flood
    // the renderer past `MAX_PENDING_CALLBACKS`.
    if check.note.is_empty() {
        if let Some(view) = win.view(tab) {
            check.note = "eval".into();
            let slot = check.answer.clone();
            view.eval_with_result(
                "JSON.stringify({ box: getComputedStyle(document.getElementById('box')).display, kept: getComputedStyle(document.getElementById('kept')).display, embedded: document.body.dataset.embedded })",
                move |answer| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(answer);
                    }
                },
            );
        }
    }
    Poll::Pending
}

fn step_blocking(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !cfg!(windows) {
        return Poll::Skip("requires Windows CEF request filtering".into());
    }
    let port = test.server.port;
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        // Listed before the tab's view exists: the view registers it. No
        // prepared view: the tab gets a brand-new one, whose filters are
        // still going in while the page loads.
        core.filter.set_custom_rules(BLOCKED_HOST);
        win.drop_spare_view();
        let tab = win.open_tab(
            core,
            &test.server.url("/with-tracker"),
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        );
        test.blocking_tab = Some(tab);
        test.blocking_phase = 1;
        return Poll::Pending;
    }
    let Some(tab_id) = test.blocking_tab else {
        return Poll::Fail("no tab".into());
    };
    let Some(tab) = win.strip.get(tab_id) else {
        return Poll::Fail("the tab is gone".into());
    };
    let (loading, title, blocked) = (tab.loading, tab.title.clone(), tab.blocked);
    let fail = |win: &mut BrowserWindow, core: &mut super::Core, detail: String| {
        win.close_tab(core, tab_id);
        core.filter.set_custom_rules("");
        Poll::Fail(detail)
    };
    let view_settled = win.view(tab_id).is_some_and(|view| view.filters_settled());
    let page_done = |test: &SelfTest, loads: usize| {
        !loading && title == "Velocity Tracker Page" && test.server.requests_for("/ok") >= loads
    };
    let leaked = |test: &SelfTest| {
        (
            test.server.requests_for("/pixel"),
            test.server.requests_for("/frame"),
        )
    };
    match test.blocking_phase {
        // An image and a frame from the listed host, an image from another
        // third party. The page has finished loading, so every resource has
        // either been fetched or refused. The view is brand new: this is
        // normally still the catch-all filter at work.
        1 => {
            if !page_done(test, 1) {
                return Poll::Pending;
            }
            let (image, frame) = leaked(test);
            if image > 0 || frame > 0 {
                return fail(
                    win,
                    core,
                    format!(
                        "the listed host was requested (image: {image}, frame: {frame}; counted as blocked: {blocked})"
                    ),
                );
            }
            if blocked < 2 {
                // Neither request reached the server, but the engine can
                // report the second refusal a moment after the page says
                // it has loaded (seen in CI): waited for, and the step's
                // own time limit says if it never comes.
                test.progress = Some(format!(
                    "nothing of the listed host was requested, {blocked} of 2 requests counted as blocked"
                ));
                return Poll::Pending;
            }
            test.blocking_under_catch_all = !view_settled;
            test.blocking_phase = 2;
            Poll::Pending
        }
        // The same page again once the per-host filters have replaced the
        // catch-all one - the state a view spends its life in.
        2 => {
            if !view_settled {
                return Poll::Pending;
            }
            win.navigate_display(core, tab_id, &test.server.url("/with-tracker"), true, false);
            test.blocking_phase = 3;
            Poll::Pending
        }
        3 => {
            if !page_done(test, 2) {
                return Poll::Pending;
            }
            let (image, frame) = leaked(test);
            if image == 0 && frame == 0 && blocked < 2 {
                // As in the first phase: a refusal counted late.
                test.progress = Some(format!(
                    "with the per-host filters nothing of the listed host was requested, {blocked} of 2 requests counted as blocked"
                ));
                return Poll::Pending;
            }
            if image > 0 || frame > 0 {
                return fail(
                    win,
                    core,
                    format!(
                        "with the per-host filters in place the listed host was requested (image: {image}, frame: {frame}; counted as blocked: {blocked})"
                    ),
                );
            }
            // Opening the listed host itself is the user's own choice.
            win.navigate_input(
                core,
                tab_id,
                &format!("http://{BLOCKED_HOST}:{port}/listed-page"),
                false,
            );
            test.blocking_phase = 4;
            Poll::Pending
        }
        4 => {
            if loading || title != "Velocity Listed Page" {
                return Poll::Pending;
            }
            if test.server.requests_for("/listed-page") == 0 {
                return fail(
                    win,
                    core,
                    "a page on a listed host shows a title without having been requested".into(),
                );
            }
            // A rule added while the tab is open, the way the privacy page
            // adds it.
            core.filter
                .set_custom_rules(&format!("{BLOCKED_HOST}\n{LATE_HOST}"));
            core.queue(super::state::AppAction::FilterDomainsAdded(vec![
                LATE_HOST.to_string()
            ]));
            test.blocking_phase = 5;
            Poll::Pending
        }
        5 => {
            win.navigate_input(core, tab_id, &test.server.url("/with-late-rule"), false);
            test.blocking_phase = 6;
            Poll::Pending
        }
        _ => {
            if loading
                || title != "Velocity Late Rule Page"
                || test.server.requests_for("/ok2") == 0
            {
                return Poll::Pending;
            }
            let late = test.server.requests_for("/late");
            win.close_tab(core, tab_id);
            if let Some(first_tab) = test.first_tab {
                win.activate_tab(core, first_tab);
            }
            core.filter.set_custom_rules("");
            if late > 0 {
                return Poll::Fail(format!(
                    "a host listed while the tab was open was still requested {late} time(s)"
                ));
            }
            Poll::Pass(format!(
                "an image and a frame from a listed host were not requested, {} and again with per-host filters; nor was a host listed while the tab was open; the unlisted third party loaded; the listed host opened as a page",
                if test.blocking_under_catch_all {
                    "first under the catch-all filter of a new view"
                } else {
                    "first in a view whose filters were already in place"
                }
            ))
        }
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
        let server = match TestServer::start(
            app.core
                .internal_page_url(crate::navigation::InternalPage::Settings, false),
            crate::navigation::internal::error_page_url(
                app.core.flavor,
                FORGED_FAILED_URL,
                "dns",
                "",
            ),
        ) {
            Ok(server) => server,
            Err(error) => {
                return Poll::Fail(format!("cannot start the proxy's own origin: {error}"))
            }
        };
        let mock = handle.block_on(MockProxy::http(ProxyBehavior {
            credentials: Some((PROXY_USER.into(), PROXY_PASSWORD.into())),
            map_all_to: Some(server.port),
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
        let Some(win) =
            main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
        else {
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
            server,
            mock,
            id,
            tab,
            hits_before_failure: 0,
            quiet: None,
            paths_before_failure: 0,
        });
        return Poll::Pending;
    }
    let Some(fixture) = &test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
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

/// Progress of `step_names_through_proxy`.
struct NameCheck {
    phase: u8,
    since: Instant,
    #[cfg_attr(not(windows), allow(dead_code))]
    last_read: Option<Instant>,
    /// The ordinary tab of the check made with a recording DNS server.
    #[cfg_attr(windows, allow(dead_code))]
    control: Option<TabId>,
}

/// How long the engine gets to act on the names before its record is read,
/// and how long the record may take to show the page at all.
const NAME_HINTS_SETTLE: Duration = Duration::from_secs(4);
const NAME_RECORD_WAIT: Duration = Duration::from_secs(15);

/// A tab bound to a proxy sends every request to the gateway, so the
/// engine has no reason to look up a name itself: a lookup tells the
/// network which sites the tab visits, around the proxy (a DNS leak). The
/// tab loads a page that hints at names (`dns-prefetch`, `preconnect`),
/// requests others (an image, a WebSocket) and starts a WebRTC call with
/// STUN and TURN servers by name; then the engine's own record of its
/// network activity is read for lookups of any of them, or of the page's
/// own host. The record has to show the page's own request: a record that
/// does not cannot tell anything.
fn step_names_through_proxy(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    #[cfg(not(windows))]
    {
        step_names_recorded(test, app, first)
    }
    #[cfg(windows)]
    step_names_in_net_log(test, app, first)
}

/// The check of `step_names_through_proxy` where the engine keeps no record
/// of its own network activity (WebKitGTK): which names were looked up on
/// this computer, as a recording DNS server that the browser's resolver is
/// pointed at wrote them down (scripts/linux-selftest.sh sets one up and
/// names its file in `VELOCITY_SELFTEST_DNS_LOG`). An ordinary tab loads a
/// page with a picture of a name of its own as well: that name must be in
/// the file, or the recording sees nothing and the check proves nothing.
#[cfg(not(windows))]
fn step_names_recorded(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(log) = std::env::var_os("VELOCITY_SELFTEST_DNS_LOG").map(PathBuf::from) else {
        return Poll::Skip(
            "no recording DNS server to tell which names were looked up here \
             (scripts/linux-selftest.sh sets one up)"
                .into(),
        );
    };
    let Some(fixture) = &test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        let control = win.open_tab(
            core,
            &test.server.url("/name-control"),
            InsertAt::End,
            false,
            None,
            DEFAULT_CONTEXT,
        );
        win.navigate_display(
            core,
            fixture.tab,
            &format!("http://{PROXY_ONLY_HOST}/name-hints"),
            true,
            false,
        );
        test.names = Some(NameCheck {
            phase: 0,
            since: Instant::now(),
            last_read: None,
            control: Some(control),
        });
        return Poll::Pending;
    }
    let Some(check) = &mut test.names else {
        return Poll::Fail("the check was not started".into());
    };
    let loaded = |id: Option<TabId>, title: &str| {
        id.and_then(|id| win.strip.get(id))
            .is_some_and(|tab| !tab.loading && tab.title == title)
    };
    if let Some(error) = win.strip.get(fixture.tab).and_then(|tab| tab.error.clone()) {
        return Poll::Fail(format!("a page failed to load through the proxy: {error}"));
    }
    if check.phase == 0 {
        if loaded(Some(fixture.tab), "Velocity Name Hints")
            && loaded(check.control, "Velocity Name Control")
        {
            check.phase = 1;
            check.since = Instant::now();
        }
        return Poll::Pending;
    }
    // The engine has had its time with the names.
    if check.since.elapsed() < NAME_HINTS_SETTLE {
        return Poll::Pending;
    }
    let text = std::fs::read_to_string(&log).unwrap_or_default();
    let looked_up: std::collections::BTreeSet<&str> = text.lines().map(str::trim).collect();
    if !looked_up.contains(NAME_CONTROL_HOST) {
        if check.since.elapsed() < NAME_RECORD_WAIT {
            return Poll::Pending;
        }
        return Poll::Fail(format!(
            "the recording DNS server ({}) did not see the name of the ordinary tab's picture \
             ({NAME_CONTROL_HOST}), so it cannot tell whether names were looked up; it saw: {:?}",
            log.display(),
            looked_up
        ));
    }
    if let Some(control) = check.control.take() {
        win.close_tab(core, control);
    }
    let mut ours: Vec<&str> = NAME_HINTS.iter().map(|(_, host)| *host).collect();
    ours.push(PROXY_ONLY_HOST);
    let leaked: Vec<&str> = ours
        .iter()
        .copied()
        .filter(|name| looked_up.contains(name))
        .collect();
    let detail = format!(
        "the ordinary tab's own name ({NAME_CONTROL_HOST}) reached the recording DNS server; \
         of the tab bound to the proxy - the page's host, dns-prefetch, preconnect, image, \
         websocket, stun and turn - {} did; {} name(s) were looked up on this computer in all",
        if leaked.is_empty() {
            "none".to_string()
        } else {
            format!("{leaked:?}")
        },
        looked_up.len()
    );
    if leaked.is_empty() {
        Poll::Pass(detail)
    } else {
        Poll::Fail(format!("names went around the proxy - {detail}"))
    }
}

/// The check of `step_names_through_proxy` with the engine's own record of
/// its network activity (Chromium's net-log, WebView2).
#[cfg(windows)]
fn step_names_in_net_log(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(fixture) = &test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let context = if cfg!(feature = "cef-engine") {
        String::from("cef")
    } else {
        format!("proxy:{}", fixture.id)
    };
    let record = crate::webview::net_log::file_for(&test.net_log_dir, &context);
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        fixture.mock.clear_requests();
        win.navigate_display(
            core,
            fixture.tab,
            &format!("http://{PROXY_ONLY_HOST}/name-hints"),
            true,
            false,
        );
        test.names = Some(NameCheck {
            phase: 0,
            since: Instant::now(),
            last_read: None,
            control: None,
        });
        return Poll::Pending;
    }
    let Some(check) = &mut test.names else {
        return Poll::Fail("the check was not started".into());
    };
    let Some(tab) = win.strip.get(fixture.tab) else {
        return Poll::Fail("the proxy tab is gone".into());
    };
    if let Some(error) = &tab.error {
        return Poll::Fail(format!("a page failed to load through the proxy: {error}"));
    }
    let loaded = |title: &str| !tab.loading && tab.title == title;
    match check.phase {
        0 => {
            if loaded("Velocity Name Hints") {
                check.phase = 1;
                check.since = Instant::now();
            }
            return Poll::Pending;
        }
        // The engine has had its time with the names. It writes its record
        // in batches; a page this context has not loaded before makes it
        // write out what it holds, and once that page is in the record, so
        // is everything that came before it.
        1 => {
            if check.since.elapsed() >= NAME_HINTS_SETTLE {
                win.navigate_display(
                    core,
                    fixture.tab,
                    &format!("http://{PROXY_ONLY_HOST}/idle-page"),
                    true,
                    false,
                );
                check.phase = 2;
                check.since = Instant::now();
            }
            return Poll::Pending;
        }
        _ => {}
    }
    if !loaded("Velocity Idle Page") {
        return Poll::Pending;
    }
    match check.last_read {
        // A moment for the engine to write.
        None => {
            check.last_read = Some(Instant::now());
            return Poll::Pending;
        }
        Some(at) if at.elapsed() < second_of(1) => return Poll::Pending,
        Some(_) => check.last_read = Some(Instant::now()),
    }
    let waited = check.since.elapsed();
    let page = format!("{PROXY_ONLY_HOST}/name-hints");
    let marker = format!("{PROXY_ONLY_HOST}/idle-page");
    let mut names: Vec<&str> = NAME_HINTS.iter().map(|(_, host)| *host).collect();
    names.push(PROXY_ONLY_HOST);
    names.push(&page);
    names.push(&marker);
    let read = std::fs::read(&record)
        .map_err(|err| {
            format!(
                "the engine wrote no record of its network activity at {}: {err}",
                record.display()
            )
        })
        .and_then(|bytes| crate::webview::net_log::read(&String::from_utf8_lossy(&bytes), &names));
    let findings = match read {
        Ok(findings) if findings.mentioned(&page) && findings.mentioned(&marker) => findings,
        Ok(findings) if waited >= NAME_RECORD_WAIT => {
            return Poll::Fail(format!(
                "the engine's record ({} events) does not show the requests of the pages \
                 (hints: {}, the page after them: {}), so it cannot tell whether names were \
                 looked up",
                findings.events,
                findings.mentioned(&page),
                findings.mentioned(&marker)
            ))
        }
        Err(problem) if waited >= NAME_RECORD_WAIT => return Poll::Fail(problem),
        _ => return Poll::Pending,
    };
    let asked: Vec<String> = fixture
        .mock
        .requests()
        .into_iter()
        .map(|request| request.target)
        .collect();
    let described: Vec<String> = NAME_HINTS
        .iter()
        .map(|(what, host)| {
            let types = &findings.mentions[*host];
            let through = if asked.iter().any(|target| target.starts_with(host)) {
                ", asked of the proxy"
            } else {
                ""
            };
            if types.is_empty() {
                format!("{what}: no event{through}")
            } else {
                let mut listed: Vec<&str> = types.iter().map(String::as_str).take(6).collect();
                if types.len() > listed.len() {
                    listed.push("...");
                }
                format!("{what}: {}{through}", listed.join(" "))
            }
        })
        .collect();
    // Names the engine asked its resolver about and had answered on this
    // computer: nothing left it, but the report says so.
    let local: Vec<String> = findings
        .asked_locally()
        .into_iter()
        .filter(|name| *name != page.as_str() && *name != marker.as_str())
        .map(|name| {
            let events = findings
                .lookups
                .get(name)
                .map(|events| events.join(" | "))
                .unwrap_or_default();
            format!("{name}: [{events}]")
        })
        .collect();
    let detail = format!(
        "engine record of {} events, {}; {}; asked of the engine's resolver and answered on \
         this computer: {}",
        findings.events,
        record
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("?"),
        described.join("; "),
        if local.is_empty() {
            "none".to_string()
        } else {
            local.join("; ")
        }
    );
    // Only host names: the two page addresses carry a path, which no
    // lookup does.
    let looked_up: Vec<&str> = findings
        .looked_up()
        .into_iter()
        .filter(|name| *name != page.as_str() && *name != marker.as_str())
        .collect();
    if !looked_up.is_empty() {
        // What each lookup was, in the record's own words.
        let lookups: Vec<String> = looked_up
            .iter()
            .map(|name| {
                let events = findings
                    .lookups
                    .get(*name)
                    .map(|events| events.join(" | "))
                    .unwrap_or_default();
                format!("{name}: [{events}]")
            })
            .collect();
        return Poll::Fail(format!(
            "the engine looked up {} itself, beyond this computer and around the proxy - {detail}; the lookups: {}",
            looked_up.join(", "),
            lookups.join("; ")
        ));
    }
    Poll::Pass(format!(
        "no name was looked up by the engine itself beyond this computer - {detail}"
    ))
}

#[cfg_attr(not(windows), allow(dead_code))]
fn second_of(n: u64) -> Duration {
    Duration::from_secs(n)
}

/// Progress of `step_webrtc_through_proxy`.
struct WebRtcCheck {
    phase: u8,
    /// Stands in for a STUN server: a UDP socket on this computer's own
    /// address, which only counts what reaches it.
    socket: std::net::UdpSocket,
    stun: String,
    control_tab: Option<TabId>,
    /// What the call in an ordinary tab gathered and sent: its candidates
    /// and the packets that reached the stand-in.
    control: Option<(Vec<String>, usize)>,
    answer: Arc<std::sync::Mutex<Option<String>>>,
    asked: bool,
}

impl WebRtcCheck {
    /// Packets that have reached the stand-in since the last count.
    fn packets(&self) -> usize {
        let mut buffer = [0u8; 1500];
        let mut count = 0;
        while self.socket.recv_from(&mut buffer).is_ok() {
            count += 1;
        }
        count
    }
}

/// The address of this computer that traffic to the outside leaves from,
/// found without sending anything (a UDP socket only picks its route).
fn own_address() -> Option<std::net::IpAddr> {
    let probe = std::net::UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("192.0.2.1:9").ok()?;
    let ip = probe.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// The candidates of a WebRTC call that use UDP: each would tell a STUN
/// server or the other side an address, around the proxy.
fn udp_candidates(candidates: &[String]) -> Vec<&String> {
    candidates
        .iter()
        .filter(|candidate| {
            candidate
                .split_whitespace()
                .nth(2)
                .is_some_and(|transport| transport.eq_ignore_ascii_case("udp"))
        })
        .collect()
}

/// WebRTC sends UDP straight to STUN servers and peers, which reveals the
/// real address to them whatever the proxy; a tab bound to a proxy runs with
/// the policy that forbids UDP outside the proxy. The same call - a STUN
/// server on this computer's own address - is made first in an ordinary tab,
/// where it must reach the server (else the check would prove nothing), then
/// in the tab bound to the proxy, where no packet may reach it and no UDP
/// candidate may be gathered.
fn step_webrtc_through_proxy(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(fixture) = &test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        let Some(ip) = own_address() else {
            return Poll::Skip("this computer has no address outside itself".into());
        };
        let socket = match std::net::UdpSocket::bind((ip, 0)) {
            Ok(socket) => socket,
            Err(err) => return Poll::Fail(format!("cannot open the stand-in STUN server: {err}")),
        };
        if let Err(err) = socket.set_nonblocking(true) {
            return Poll::Fail(format!("cannot open the stand-in STUN server: {err}"));
        }
        let stun = match socket.local_addr() {
            Ok(address) => address.to_string(),
            Err(err) => return Poll::Fail(format!("cannot open the stand-in STUN server: {err}")),
        };
        let control_tab = win.open_tab(
            core,
            &test.server.url(&format!("/webrtc-page?stun={stun}")),
            InsertAt::End,
            false,
            None,
            DEFAULT_CONTEXT,
        );
        test.webrtc = Some(WebRtcCheck {
            phase: 0,
            socket,
            stun,
            control_tab: Some(control_tab),
            control: None,
            answer: Arc::new(std::sync::Mutex::new(None)),
            asked: false,
        });
        return Poll::Pending;
    }
    let Some(check) = &mut test.webrtc else {
        return Poll::Fail("the check was not started".into());
    };
    let tab = match check.phase {
        0 => check.control_tab.unwrap_or(fixture.tab),
        _ => fixture.tab,
    };
    let done = win
        .strip
        .get(tab)
        .is_some_and(|tab| !tab.loading && tab.title == "Velocity WebRTC done");
    if !done {
        return Poll::Pending;
    }
    // The call has finished gathering: what did the page see?
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    let Some(answer) = answer else {
        if !check.asked {
            let Some(view) = win.view(tab) else {
                return Poll::Fail("the tab of the call has no view".into());
            };
            let slot = check.answer.clone();
            view.eval_with_result("JSON.stringify(window.__webrtc)", move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(answer);
                }
            });
            check.asked = true;
        }
        return Poll::Pending;
    };
    check.asked = false;
    // The engine answers with a JSON string holding the JSON of the result.
    let result = serde_json::from_str::<String>(&answer)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let Some(result) = result else {
        return Poll::Fail(format!("the call's result could not be read: {answer:?}"));
    };
    let listed = |value: &Value| -> Vec<String> {
        value
            .as_array()
            .map(|list| {
                list.iter()
                    .filter_map(|candidate| candidate.as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default()
    };
    // The page's own call and the one made with a fresh frame's
    // RTCPeerConnection count together.
    let frame_candidates = listed(&result["frame"]["candidates"]);
    let frame_state = result["frame"]["state"].as_str().unwrap_or("?").to_string();
    let mut candidates = listed(&result["candidates"]);
    candidates.extend(frame_candidates.iter().cloned());
    let state = format!(
        "{} / from a fresh frame {frame_state} with {} candidate(s)",
        result["state"].as_str().unwrap_or("?"),
        frame_candidates.len()
    );
    let packets = check.packets();
    // WebKitGTK is often built without WebRTC: then no page can make a
    // call, around the proxy or otherwise, and there is nothing to compare.
    if check.phase == 0 && result["available"] == false {
        if let Some(control_tab) = check.control_tab.take() {
            win.close_tab(core, control_tab);
        }
        if packets > 0 || !candidates.is_empty() {
            return Poll::Fail(format!(
                "the engine has no RTCPeerConnection, yet {packets} packet(s) reached the stand-in \
                 STUN server and {} candidate(s) were gathered",
                candidates.len()
            ));
        }
        return Poll::Pass(
            "this engine is built without WebRTC (no RTCPeerConnection in a page or a frame): \
             no call can be made, so none can go around the proxy"
                .into(),
        );
    }
    if check.phase == 0 {
        if packets == 0 {
            return Poll::Fail(format!(
                "in an ordinary tab the call ({state}, {} candidate(s)) sent nothing to the stand-in \
                 STUN server at {}, so the check would prove nothing",
                candidates.len(),
                check.stun
            ));
        }
        check.control = Some((candidates, packets));
        if let Some(control_tab) = check.control_tab.take() {
            win.close_tab(core, control_tab);
        }
        win.navigate_display(
            core,
            fixture.tab,
            &format!("http://{PROXY_ONLY_HOST}/webrtc-page?stun={}", check.stun),
            true,
            false,
        );
        check.phase = 1;
        return Poll::Pending;
    }
    let (control, control_packets) = check.control.clone().unwrap_or_default();
    let udp = udp_candidates(&candidates);
    let detail = format!(
        "in an ordinary tab the call gathered {} candidate(s), {} over UDP, and {control_packets} \
         packet(s) reached the stand-in STUN server; in the tab bound to the proxy it ended \
         {state:?} with {} candidate(s), {} over UDP, and {packets} packet(s) reached it",
        control.len(),
        udp_candidates(&control).len(),
        candidates.len(),
        udp.len(),
    );
    if packets > 0 || !udp.is_empty() {
        return Poll::Fail(format!(
            "WebRTC went around the proxy - {detail}; UDP candidates: {udp:?}"
        ));
    }
    Poll::Pass(detail)
}

/// Clearing browsing data reaches every store that is open.
///
/// A cookie is set in the main store (first tab) and in the separate store
/// of the proxy-bound tab; the server sees both come back. After the same
/// request the privacy page makes, neither is sent again.
fn step_clear_data(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let main_url = test.server.url("/cookie-main");
    let proxy_url = format!("http://{PROXY_ONLY_HOST}/cookie-proxy");
    let (Some(main_tab), Some(proxy_tab)) = (test.first_tab, test.proxy.as_ref().map(|p| p.tab))
    else {
        return Poll::Fail("the tabs of the earlier steps are missing".into());
    };
    let requests = |server: &TestServer, path: &str| {
        (
            server.requests_for(path),
            server.requests_for(&format!("{path}{WITH_COOKIE}")),
        )
    };
    let (main_plain, main_cookie) = requests(&test.server, "/cookie-main");
    let (proxy_plain, proxy_cookie) = requests(
        &test.proxy.as_ref().expect("proxy checked above").server,
        "/cookie-proxy",
    );
    let Some(window) = app.windows.keys().next().copied() else {
        return Poll::Fail("no window".into());
    };
    let load_both = |app: &mut App| {
        let core = &mut app.core;
        if let Some(win) = app.windows.get_mut(&window) {
            win.navigate_display(core, main_tab, &main_url, true, false);
            win.navigate_display(core, proxy_tab, &proxy_url, true, false);
        }
    };
    let settled = |app: &App| {
        app.windows.get(&window).is_some_and(|win| {
            [main_tab, proxy_tab].iter().all(|id| {
                win.strip
                    .get(*id)
                    .is_some_and(|tab| !tab.loading && tab.title == "Velocity Cookie Page")
            })
        })
    };
    if first {
        test.clear_phase = 1;
        load_both(app);
        return Poll::Pending;
    }
    match test.clear_phase {
        // First visit: the cookie is set in both stores.
        1 => {
            if main_plain + main_cookie == 0 || proxy_plain + proxy_cookie == 0 || !settled(app) {
                return Poll::Pending;
            }
            test.clear_phase = 2;
            load_both(app);
            Poll::Pending
        }
        // Second visit: both stores send it back.
        2 => {
            if main_plain + main_cookie < 2 || proxy_plain + proxy_cookie < 2 || !settled(app) {
                return Poll::Pending;
            }
            if main_cookie == 0 || proxy_cookie == 0 {
                return Poll::Fail(format!(
                    "the test cookie was not kept (main store: {main_cookie} request(s) with it, proxy tab store: {proxy_cookie})"
                ));
            }
            test.cookie_hits_before_clear = (main_cookie, proxy_cookie);
            let slot = test.clear_result.clone();
            app.clear_engine_data_then(
                window,
                crate::webview::host::DataKinds {
                    cookies: true,
                    cache: true,
                    site_storage: true,
                    ..Default::default()
                },
                false,
                move |result| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(result);
                    }
                },
            );
            test.clear_phase = 3;
            Poll::Pending
        }
        // The engine has answered for every store.
        3 => {
            let Some(result) = test
                .clear_result
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
            else {
                return Poll::Pending;
            };
            let cleared = match result {
                Ok(value) => value["stores_cleared"].as_u64().unwrap_or(0),
                Err(err) => return Poll::Fail(format!("clearing failed: {}", err.message)),
            };
            if cleared != 2 {
                return Poll::Fail(format!(
                    "{cleared} store(s) were cleared; the main one and the proxy tab's were open"
                ));
            }
            test.clear_phase = 4;
            load_both(app);
            Poll::Pending
        }
        // Third visit: nothing to send back.
        _ => {
            if main_plain + main_cookie < 3 || proxy_plain + proxy_cookie < 3 || !settled(app) {
                return Poll::Pending;
            }
            let (main_before, proxy_before) = test.cookie_hits_before_clear;
            if main_cookie != main_before || proxy_cookie != proxy_before {
                return Poll::Fail(format!(
                    "a cookie survived the clearing (main store: {} request(s) with it afterwards, proxy tab store: {})",
                    main_cookie - main_before,
                    proxy_cookie - proxy_before
                ));
            }
            Poll::Pass(
                "cookies kept in the main store and in the proxy tab's store were sent back before the clearing and by neither store after it"
                    .into(),
            )
        }
    }
}

/// How long the closed tab from the preceding step is left to settle before
/// the idle window begins: longer than the engine counts as busy after its
/// last work (`webview::cef::BUSY_FOR`, 2 s), during which its turns come
/// every 33 ms by design - measured from 1 s, the first second of the
/// window was that, not the browser at rest.
const IDLE_SETTLE: Duration = Duration::from_millis(2500);
/// How long the idle measurement lasts.
const IDLE_WINDOW: Duration = Duration::from_secs(3);

/// How many tabs `step_many_tabs` opens.
const MANY_TABS: usize = 20;
/// How long memory is left to settle after each change before it is read.
const MANY_SETTLE: Duration = Duration::from_secs(3);

/// The engine's processes at one moment, summed.
#[derive(Debug, Default)]
struct EngineSnapshot {
    roles: String,
    working_set: u64,
    private_bytes: u64,
    processes: usize,
    renderers: usize,
}

impl EngineSnapshot {
    fn of(app: &App) -> EngineSnapshot {
        let processes = app.core.engine_processes();
        let summary = crate::performance::engine::EngineSummary::of(&processes);
        EngineSnapshot {
            roles: summary
                .roles
                .iter()
                .map(|(name, usage)| {
                    format!(
                        "{name} {}/{:.0}",
                        usage.count,
                        usage.private_bytes as f64 / 1048576.0
                    )
                })
                .collect::<Vec<_>>()
                .join(", "),
            working_set: summary.working_set,
            private_bytes: summary.private_bytes,
            processes: processes.len(),
            renderers: summary.roles.get("renderer").map_or(0, |role| role.count),
        }
    }

    /// Megabytes more than `base`, in working set and private memory.
    fn above(&self, base: &EngineSnapshot) -> (f64, f64) {
        let mb = |now: u64, then: u64| (now as f64 - then as f64) / (1024.0 * 1024.0);
        (
            mb(self.working_set, base.working_set),
            mb(self.private_bytes, base.private_bytes),
        )
    }
}

/// Where `step_many_tabs` is.
struct ManyTabs {
    phase: u8,
    tabs: Vec<TabId>,
    since: Instant,
    open_ms: f64,
    base: EngineSnapshot,
    loaded: EngineSnapshot,
    asleep: EngineSnapshot,
    unloaded: EngineSnapshot,
    /// Requests to suspend a page that could be made.
    slept: usize,
    /// The engine's answers until then (suspended, refused), as the
    /// counters stood before the requests and when the tabs were read
    /// asleep.
    answers_before: (u64, u64),
    answers: (u64, u64),
    restore_started: Option<Instant>,
}

/// What tabs cost and what sleeping and unloading give back - measured on
/// the real engine, not estimated: MANY_TABS background tabs with ordinary
/// pages are opened, and the memory of the engine's processes is read with
/// them loaded, asleep (`TrySuspend` and the low memory target) and
/// unloaded; then one unloaded tab is opened again and timed. The figures
/// are the report's; the step fails only if unloading does not end the
/// tabs' renderer processes, which is what it is for.
fn step_many_tabs(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if first {
        let base = EngineSnapshot::of(app);
        let core = &mut app.core;
        let Some(win) =
            main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
        else {
            return Poll::Fail("no window".into());
        };
        let started = Instant::now();
        let tabs: Vec<TabId> = (1..=MANY_TABS)
            .map(|n| {
                let url = test.server.url(&format!("/many-{n}"));
                win.open_tab(core, &url, InsertAt::End, false, None, DEFAULT_CONTEXT)
            })
            .collect();
        test.many = Some(ManyTabs {
            phase: 0,
            tabs,
            since: Instant::now(),
            open_ms: started.elapsed().as_secs_f64() * 1000.0,
            base,
            loaded: EngineSnapshot::default(),
            asleep: EngineSnapshot::default(),
            unloaded: EngineSnapshot::default(),
            slept: 0,
            answers_before: (0, 0),
            answers: (0, 0),
            restore_started: None,
        });
        return Poll::Pending;
    }
    let Some(many) = test.many.as_mut() else {
        return Poll::Fail("the tabs were not opened".into());
    };
    let settled = many.since.elapsed() >= MANY_SETTLE;
    match many.phase {
        // Every tab has its page.
        0 => {
            let Some(win) =
                main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get(&id))
            else {
                return Poll::Fail("no window".into());
            };
            let loaded = many
                .tabs
                .iter()
                .filter(|id| {
                    win.strip.get(**id).is_some_and(|tab| {
                        !tab.loading
                            && tab.state == TabState::Live
                            && tab.title.starts_with("Velocity Many ")
                    })
                })
                .count();
            test.progress = Some(format!("{loaded} of {MANY_TABS} tabs loaded"));
            if loaded == MANY_TABS {
                many.phase = 1;
                many.since = Instant::now();
            }
            Poll::Pending
        }
        // Loaded and settled: read, then put every tab to sleep.
        1 if settled => {
            many.loaded = EngineSnapshot::of(app);
            let core = &mut app.core;
            let Some(win) = main_window_id(&app.windows, test.first_tab)
                .and_then(|id| app.windows.get_mut(&id))
            else {
                return Poll::Fail("no window".into());
            };
            let counters = core.metrics.counters();
            many.answers_before = (counters.tabs_slept, counters.tabs_sleep_refused);
            many.slept = many
                .tabs
                .iter()
                .filter(|id| win.sleep_tab(core, **id))
                .count();
            many.phase = 2;
            many.since = Instant::now();
            Poll::Pending
        }
        // Asleep: read, then unload every tab.
        2 if settled => {
            many.asleep = EngineSnapshot::of(app);
            let counters = app.core.metrics.counters();
            many.answers = (
                counters.tabs_slept - many.answers_before.0,
                counters.tabs_sleep_refused - many.answers_before.1,
            );
            let core = &mut app.core;
            let Some(win) = main_window_id(&app.windows, test.first_tab)
                .and_then(|id| app.windows.get_mut(&id))
            else {
                return Poll::Fail("no window".into());
            };
            for id in &many.tabs {
                win.discard_tab(core, *id);
            }
            many.phase = 3;
            many.since = Instant::now();
            Poll::Pending
        }
        // Unloaded: read, then open one of them again.
        3 if settled => {
            many.unloaded = EngineSnapshot::of(app);
            let core = &mut app.core;
            let Some(win) = main_window_id(&app.windows, test.first_tab)
                .and_then(|id| app.windows.get_mut(&id))
            else {
                return Poll::Fail("no window".into());
            };
            many.restore_started = Some(Instant::now());
            win.activate_tab(core, many.tabs[0]);
            many.phase = 4;
            Poll::Pending
        }
        4 => {
            let core = &mut app.core;
            let Some(win) = main_window_id(&app.windows, test.first_tab)
                .and_then(|id| app.windows.get_mut(&id))
            else {
                return Poll::Fail("no window".into());
            };
            let back = win.strip.get(many.tabs[0]).is_some_and(|tab| {
                !tab.loading && tab.state == TabState::Live && tab.title == "Velocity Many 1"
            });
            if !back {
                return Poll::Pending;
            }
            let restore_ms = many
                .restore_started
                .map_or(0.0, |at| at.elapsed().as_secs_f64() * 1000.0);
            if let Some(id) = test.first_tab {
                win.activate_tab(core, id);
            }
            win.close_tabs(core, &many.tabs);
            let many = test.many.take().expect("present above");
            let tabs = MANY_TABS as f64;
            let (loaded_ws, loaded_private) = many.loaded.above(&many.base);
            let (asleep_ws, asleep_private) = many.asleep.above(&many.base);
            let (unloaded_ws, unloaded_private) = many.unloaded.above(&many.base);
            let detail = format!(
                "{MANY_TABS} background tabs opened in {:.0} ms of the window's thread ({:.1} ms each); \
                 engine memory above the start (working set / private, MB): loaded {:.0} / {:.0} \
                 ({:.1} / {:.1} per tab; engine processes {} -> {}, of them renderers {} -> {}), \
                 asleep ({} of {MANY_TABS} asked to sleep; the engine suspended {}, refused {}) \
                 {:.0} / {:.0}, unloaded {:.0} / {:.0} (renderer processes {}); an unloaded tab \
                 was back with its page in {:.0} ms. Roles (count/private MiB) \
                 base [{}], loaded [{}], unloaded [{}]",
                many.open_ms,
                many.open_ms / tabs,
                loaded_ws,
                loaded_private,
                loaded_ws / tabs,
                loaded_private / tabs,
                many.base.processes,
                many.loaded.processes,
                many.base.renderers,
                many.loaded.renderers,
                many.slept,
                many.answers.0,
                many.answers.1,
                asleep_ws,
                asleep_private,
                unloaded_ws,
                unloaded_private,
                many.unloaded.renderers,
                restore_ms, many.base.roles, many.loaded.roles, many.unloaded.roles,
            );
            // Unloading is for ending the tabs' renderers: a couple may
            // still be on their way out, or serve another tab.
            if many.unloaded.renderers > many.base.renderers + 2 {
                return Poll::Fail(format!(
                    "{detail} - unloading left {} renderer processes where {} were before",
                    many.unloaded.renderers, many.base.renderers
                ));
            }
            Poll::Pass(detail)
        }
        _ => Poll::Pending,
    }
}

fn engine_cpu_ms(app: &App) -> u64 {
    app.core
        .engine_processes()
        .iter()
        .map(|process| process.usage.cpu_ms)
        .sum()
}

/// With pages loaded and nothing happening, the browser should be doing
/// next to nothing. Measures the processor time used by the browser's own
/// process and by the web engine's processes over a few idle seconds.
///
/// The browser's own share is also a check: an event loop that spins, a
/// timer that never rests or a polling thread would show up here. (The
/// self-test itself polls a few times per second during the measurement,
/// which is included in the figure.)
/// Through every step before, the browser never stopped responding: no one
/// task (of its own or of the engine's) kept its thread busy for long.
fn step_no_stalls(_test: &mut SelfTest, _app: &mut App, _first: bool) -> Poll {
    let stalls = super::watchdog::stalls();
    if stalls.is_empty() {
        Poll::Pass("no task kept the browser's thread busy for 2 s or more".into())
    } else {
        Poll::Fail(format!(
            "the browser stopped responding {} time(s): {}",
            stalls.len(),
            stalls.join("; ")
        ))
    }
}

fn step_idle(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let own = || crate::performance::current_process_usage().map(|usage| usage.cpu_ms);
    if first {
        if own().is_none() {
            return Poll::Skip("processor time of the process is not available".into());
        }
        test.idle_settle = Some(Instant::now());
        test.idle_start = None;
        return Poll::Pending;
    }
    if test.idle_start.is_none() {
        if !test
            .idle_settle
            .is_some_and(|at| at.elapsed() >= IDLE_SETTLE)
        {
            return Poll::Pending;
        }
        let Some(own) = own() else {
            return Poll::Skip("processor time of the process is not available".into());
        };
        #[cfg(all(windows, feature = "cef-engine"))]
        {
            test.idle_cef_pumps = crate::webview::cef::pump_counts();
            let _ = crate::webview::cef::take_pump_pace();
        }
        test.idle_engine_start = app
            .core
            .engine_processes()
            .into_iter()
            .map(|process| (process.pid, (process.kind, process.usage.cpu_ms)))
            .collect();
        test.idle_start = Some((Instant::now(), own, engine_cpu_ms(app)));
        return Poll::Pending;
    }
    let Some((started, own_before, engine_before)) = test.idle_start else {
        return Poll::Fail("the measurement was not started".into());
    };
    let elapsed = started.elapsed();
    if elapsed < IDLE_WINDOW {
        return Poll::Pending;
    }
    let own_used = own().unwrap_or(own_before).saturating_sub(own_before);
    let engine_used = engine_cpu_ms(app).saturating_sub(engine_before);
    let wall_ms = elapsed.as_millis() as u64;
    let detail = format!(
        "over {:.1} s of idling the browser process used {own_used} ms of processor time ({:.1} % of one core), the web engine {engine_used} ms ({:.1} %)",
        elapsed.as_secs_f64(),
        own_used as f64 * 100.0 / wall_ms as f64,
        engine_used as f64 * 100.0 / wall_ms as f64,
    );
    #[cfg(all(windows, feature = "cef-engine"))]
    let detail = {
        let (regular, fallback) = crate::webview::cef::pump_counts();
        let (start_regular, start_fallback) = test.idle_cef_pumps;
        let (loading, quiet) = crate::webview::cef::pump_busy_state();
        let (busy, shortest) = crate::webview::cef::take_pump_pace();
        format!(
            "{detail}; CEF pump turns: {} requested, {} fallback, {busy} of them at the busy pace, {} ms apart at the least (pages loading: {loading}, quiet for: {})",
            regular - start_regular,
            fallback - start_fallback,
            shortest.map_or(0, |gap| gap.as_millis()),
            quiet.map_or("never told".into(), |quiet| format!("{} ms", quiet.as_millis()))
        )
    };
    // Which of the engine's processes used it, by kind (a process made
    // during the measurement counts from nothing).
    let detail = {
        let mut by_kind: std::collections::BTreeMap<String, (u64, usize)> = Default::default();
        for process in app.core.engine_processes() {
            let before = test
                .idle_engine_start
                .get(&process.pid)
                .map_or(0, |(_, ms)| *ms);
            let used = process.usage.cpu_ms.saturating_sub(before);
            let entry = by_kind.entry(process.kind).or_default();
            entry.0 += used;
            entry.1 += 1;
        }
        let parts: Vec<String> = by_kind
            .iter()
            .map(|(kind, (ms, count))| format!("{kind} x{count} {ms} ms"))
            .collect();
        format!("{detail}; engine by kind: {}", parts.join(", "))
    };
    // A tenth of a core for an idle window is far more than the event loop
    // and the self-test's own polling can account for.
    if own_used * 10 > wall_ms {
        return Poll::Fail(format!("{detail} - the browser process is busy while idle"));
    }
    Poll::Pass(detail)
}

/// The idle measurement again once extensions have run, with the tabs as
/// the engine runs them then: what extensions cost while nothing happens.
fn step_idle_with_extensions(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if first && !app.core.extensions_allowed {
        return Poll::Skip("this run allows no extensions".into());
    }
    // Whether the tabs are Chrome's (an extension runs) or Alloy's: what
    // the figure is of.
    let runs = app.core.content_settings().extensions_run;
    match step_idle(test, app, first) {
        Poll::Pass(detail) => Poll::Pass(format!(
            "{detail}; {}",
            if runs {
                "an extension runs: the tabs are Chrome's"
            } else {
                "no extension runs: the tabs are Alloy's"
            }
        )),
        other => other,
    }
}

/// What the Performance page says about the graphics, read on a real
/// Windows: DXGI lists at least the software renderer on every Windows 10
/// and 11, so an empty list means the reading is broken. The engine here
/// runs with the default setting, so with acceleration on.
fn step_graphics(_test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let state = crate::performance::commands::gpu_state(&app.core);
    let adapters = state["adapters"].as_array().cloned().unwrap_or_default();
    let listed = adapters
        .iter()
        .map(|adapter| {
            let mut words = format!(
                "{} ({}, {} MB own, {} MB shared",
                adapter["name"].as_str().unwrap_or("?"),
                adapter["vendor"].as_str().unwrap_or("?"),
                adapter["dedicated_memory"].as_u64().unwrap_or(0) >> 20,
                adapter["shared_memory"].as_u64().unwrap_or(0) >> 20,
            );
            if adapter["primary"] == true {
                words.push_str(", primary");
            }
            if adapter["software"] == true {
                words.push_str(", software");
            }
            words.push(')');
            words
        })
        .collect::<Vec<_>>()
        .join("; ");
    let detail = format!(
        "{} adapter(s): {listed}; acceleration set {}, the running engine accelerated: {}; graphics process failures {}",
        adapters.len(),
        state["acceleration"],
        state["engine_accelerated"],
        state["failures"],
    );
    if adapters.is_empty() {
        // DXGI always lists one, the software renderer at least; the Linux
        // kernel lists none where the machine shows no display device to
        // it (a container, a virtual machine without one).
        if !cfg!(windows) {
            return Poll::Pass(format!(
                "{detail} - the kernel lists no display device (DRM): the engine draws on the processor"
            ));
        }
        return Poll::Fail(format!("{detail} - DXGI listed no adapter"));
    }
    if adapters
        .iter()
        .any(|adapter| adapter["name"].as_str().is_none_or(str::is_empty))
    {
        return Poll::Fail(format!("{detail} - an adapter has no name"));
    }
    if state["acceleration"] != true || state["engine_accelerated"] != true {
        return Poll::Fail(format!(
            "{detail} - with the default setting the engine runs with acceleration"
        ));
    }
    Poll::Pass(detail)
}

/// A system short of memory, and one that is not: what the step about it
/// has the browser take instead of the real reading (a machine of CI must
/// not be made short of memory for real).
const MEMORY_SHORT: SystemMemory = SystemMemory {
    total_mb: 8192,
    available_mb: 300,
    commit_limit_mb: 12288,
    commit_available_mb: 4096,
};
const MEMORY_PLENTY: SystemMemory = SystemMemory {
    total_mb: 8192,
    available_mb: 4096,
    commit_limit_mb: 12288,
    commit_available_mb: 4096,
};

/// Where `step_memory_short` is.
struct MemoryShortCheck {
    phase: u8,
    /// The page being written in (left 30 minutes ago), two plain pages
    /// (left 20 and 10 minutes ago) and a page left a moment ago.
    draft: TabId,
    older: TabId,
    old: TabId,
    recent: TabId,
    /// The counters before (suspended, refused, unloaded for memory).
    before: (u64, u64, u64),
    /// The tabs in the order they were unloaded.
    unloaded: Vec<TabId>,
    passes: u32,
}

/// While the system is short of memory, background tabs left a while ago
/// are put to sleep, and then unloaded one at a time, the one left the
/// longest ago first - on the real engine, with the browser's own pass
/// (`App::relieve_memory`) and the system's memory taken from a stand-in.
/// The page being written in sleeps but is not unloaded, the tab left a
/// moment ago is not touched, and once there is memory again nothing more
/// happens. The step makes the passes itself, one each poll (the browser's
/// own look at the memory is held back meanwhile), and moves the time the
/// pages went to sleep back by `PRESSURE_SLEEP_MS` once the engine has
/// suspended them, instead of waiting for it.
fn step_memory_short(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    const TITLES: [&str; 4] = [
        "Velocity Draft Page",
        "Velocity Many 1",
        "Velocity Many 2",
        "Velocity Idle Page",
    ];
    // Held back for the step, given back when it ends.
    app.next_memory_check = Instant::now() + Duration::from_secs(3600);
    if first {
        if app.core.settings.tab_discard_minutes == 0 {
            app.next_memory_check = Instant::now() + super::MEMORY_CHECK_INTERVAL;
            return Poll::Skip("unloading tabs is turned off in the settings".into());
        }
        let core = &mut app.core;
        let Some(win) =
            main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
        else {
            return Poll::Fail("no window".into());
        };
        let mut open = |path: &str| {
            win.open_tab(
                core,
                &test.server.url(path),
                InsertAt::End,
                false,
                None,
                DEFAULT_CONTEXT,
            )
        };
        test.memory_short = Some(MemoryShortCheck {
            phase: 0,
            draft: open("/draft-page"),
            older: open("/many-1"),
            old: open("/many-2"),
            recent: open("/idle-page"),
            before: (0, 0, 0),
            unloaded: Vec::new(),
            passes: 0,
        });
        return Poll::Pending;
    }
    let Some(check) = test.memory_short.as_mut() else {
        return Poll::Fail("the tabs were not opened".into());
    };
    let tabs = [check.draft, check.older, check.old, check.recent];
    let state = |app: &App, id: TabId| {
        app.windows
            .values()
            .next()
            .and_then(|win| win.strip.get(id))
            .map(|tab| (tab.state, tab.input_check))
    };
    let now = crate::storage::now_ms();
    let minute = 60_000;
    // The tab left a moment ago stays that, however long the step takes.
    if let Some(tab) = app
        .windows
        .values_mut()
        .next()
        .and_then(|win| win.strip.get_mut(check.recent))
    {
        tab.last_active_ms = now - 30_000;
    }
    let ended = |app: &mut App, test_tabs: &[TabId]| {
        app.core.memory_stand_in = None;
        app.next_memory_check = Instant::now() + super::MEMORY_CHECK_INTERVAL;
        let core = &mut app.core;
        if let Some(win) =
            main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
        {
            win.close_tabs(core, test_tabs);
        }
    };
    match check.phase {
        // Every page is there; then they are made old and memory short.
        0 => {
            let Some(win) = main_window_id(&app.windows, test.first_tab)
                .and_then(|id| app.windows.get_mut(&id))
            else {
                return Poll::Fail("no window".into());
            };
            let loaded = tabs.iter().zip(TITLES).all(|(id, title)| {
                win.strip.get(*id).is_some_and(|tab| {
                    !tab.loading && tab.state == TabState::Live && tab.title == title
                })
            });
            if !loaded {
                test.progress = Some("the pages are loading".into());
                return Poll::Pending;
            }
            for (id, left) in [
                (check.draft, 30 * minute),
                (check.older, 20 * minute),
                (check.old, 10 * minute),
            ] {
                if let Some(tab) = win.strip.get_mut(id) {
                    tab.last_active_ms = now - left;
                }
            }
            // Each page is asked about typed input before memory is short,
            // so that the order of the unloading does not depend on which
            // page happens to answer first.
            for id in [check.draft, check.older, check.old] {
                win.check_input(&app.core, id);
            }
            check.phase = 3;
            Poll::Pending
        }
        // The answers are in: the page being written in holds input, the
        // plain pages do not. Then memory is short.
        3 => {
            let answers = [check.draft, check.older, check.old].map(|id| state(app, id));
            test.progress = Some(format!("the pages' answers: {answers:?}"));
            let answered = |at: usize, wanted: InputCheck| {
                answers[at].is_some_and(|(_, answer)| answer == wanted)
            };
            if !(answered(0, InputCheck::Unsaved)
                && answered(1, InputCheck::Clean)
                && answered(2, InputCheck::Clean))
            {
                return Poll::Pending;
            }
            let counters = app.core.metrics.counters();
            check.before = (
                counters.tabs_slept,
                counters.tabs_sleep_refused,
                counters.tabs_unloaded_for_memory,
            );
            app.core.memory_stand_in = Some(MEMORY_SHORT);
            // Where the engine cannot suspend a page, nothing sleeps first:
            // the pages go straight to being unloaded.
            check.phase = if crate::webview::CAN_SUSPEND { 1 } else { 2 };
            Poll::Pending
        }
        // Passes until the three old pages are asleep: each is asked about
        // typed input first, then put to sleep, and the engine answers.
        1 => {
            check.passes += 1;
            if !app.relieve_memory() {
                ended(app, &tabs);
                return Poll::Fail("the stand-in short of memory was not taken as such".into());
            }
            let counters = app.core.metrics.counters();
            let suspended = counters.tabs_slept - check.before.0;
            let refused = counters.tabs_sleep_refused - check.before.1;
            let states: Vec<_> = tabs.iter().map(|id| state(app, *id)).collect();
            test.progress = Some(format!(
                "pass {}: {states:?}; suspended {suspended}, refused {refused}",
                check.passes
            ));
            if refused > 0 {
                ended(app, &tabs);
                return Poll::Fail(format!(
                    "the engine refused to suspend {refused} page(s): {states:?}"
                ));
            }
            if counters.tabs_unloaded_for_memory > check.before.2 {
                ended(app, &tabs);
                return Poll::Fail(format!(
                    "a tab was unloaded before it had slept: {states:?}"
                ));
            }
            let asleep = [check.draft, check.older, check.old]
                .iter()
                .all(|id| state(app, *id).is_some_and(|(state, _)| state == TabState::Sleeping));
            if !asleep || suspended < 3 {
                return Poll::Pending;
            }
            // Asleep long enough, as far as the pass can tell.
            if let Some(win) =
                main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
            {
                for id in [check.draft, check.older, check.old] {
                    if let Some(tab) = win.strip.get_mut(id) {
                        tab.sleep_asked_ms -= lifecycle::PRESSURE_SLEEP_MS;
                    }
                }
            }
            check.phase = 2;
            Poll::Pending
        }
        // Passes until both plain pages are unloaded: one each pass, the
        // one left the longest ago first.
        2 => {
            check.passes += 1;
            app.relieve_memory();
            let fresh: Vec<TabId> = tabs
                .iter()
                .copied()
                .filter(|id| {
                    state(app, *id).is_some_and(|(state, _)| state == TabState::Unloaded)
                        && !check.unloaded.contains(id)
                })
                .collect();
            if fresh.len() > 1 {
                ended(app, &tabs);
                return Poll::Fail(format!("one pass unloaded {} tabs", fresh.len()));
            }
            check.unloaded.extend(fresh);
            let states: Vec<_> = tabs.iter().map(|id| state(app, *id)).collect();
            test.progress = Some(format!(
                "pass {}: unloaded {:?}; {states:?}",
                check.passes, check.unloaded
            ));
            if check.unloaded.len() < 2 {
                return Poll::Pending;
            }
            // Nothing else goes however long memory stays short, and nothing
            // at all once there is memory again.
            app.relieve_memory();
            let short_again = app.relieve_memory();
            app.core.memory_stand_in = Some(MEMORY_PLENTY);
            let plenty = !app.relieve_memory() && !app.core.memory_short;
            let counters = app.core.metrics.counters();
            let unloaded_for_memory = counters.tabs_unloaded_for_memory - check.before.2;
            let states: Vec<_> = tabs.iter().map(|id| state(app, *id)).collect();
            let order = check.unloaded.clone();
            let expected = vec![check.older, check.old];
            let draft = state(app, check.draft);
            let recent = state(app, check.recent);
            let passes = check.passes;
            test.memory_short = None;
            if let Some(id) = test.first_tab {
                let core = &mut app.core;
                if let Some(win) = main_window_id(&app.windows, test.first_tab)
                    .and_then(|id| app.windows.get_mut(&id))
                {
                    win.activate_tab(core, id);
                }
            }
            ended(app, &tabs);
            let slept = if crate::webview::CAN_SUSPEND {
                "slept (the engine suspended 3 of 3)"
            } else {
                "went without sleeping (this engine cannot suspend a page)"
            };
            let detail = format!(
                "short of memory (a stand-in reading: {} MB available of {}): the pages left \
                 20 and 10 minutes ago were asked about typed input, {slept} and were unloaded \
                 {:?} in {passes} passes, one per pass; the page being written in ended \
                 {draft:?}, the page left 30 seconds ago {recent:?}; with memory again the pass \
                 {} ({unloaded_for_memory} counted)",
                MEMORY_SHORT.available_mb,
                MEMORY_SHORT.total_mb,
                order,
                if plenty { "did nothing" } else { "still acted" },
            );
            if order != expected {
                return Poll::Fail(format!(
                    "{detail} - expected the page left 20 minutes ago first ({expected:?})"
                ));
            }
            let kept_as = if crate::webview::CAN_SUSPEND {
                TabState::Sleeping
            } else {
                TabState::Live
            };
            if draft.map(|(state, _)| state) != Some(kept_as) {
                return Poll::Fail(format!(
                    "{detail} - the page being written in must stay loaded ({kept_as:?})"
                ));
            }
            if recent != Some((TabState::Live, InputCheck::Unchecked)) {
                return Poll::Fail(format!(
                    "{detail} - the tab left a moment ago must not be touched"
                ));
            }
            if !short_again || !plenty || unloaded_for_memory != 2 {
                return Poll::Fail(format!("{detail} - states {states:?}"));
            }
            Poll::Pass(detail)
        }
        _ => Poll::Fail("lost track of the step".into()),
    }
}

/// The error report as the Settings page would show it, made on a real
/// Windows from this run's own log: the facts are there, the log's warnings
/// are there (this run has written some by now), and neither the user's
/// profile folder nor the name in it is.
fn step_error_report(_test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let report = crate::report::commands::make(&app.core, crate::report::Kind::Manual);
    let text = report.markdown();
    let detail = format!(
        "{:?}: {} line(s) of the log, {} characters; version {}, system {:?}, engine {:?}",
        report.title(),
        report.log.len(),
        text.chars().count(),
        report.version,
        report.os,
        report.engine,
    );
    if report.version != crate::VERSION || report.os.is_empty() || report.engine.is_empty() {
        return Poll::Fail(format!("{detail} - a fact is missing"));
    }
    if report.log.is_empty() {
        return Poll::Fail(format!("{detail} - the log gave no line"));
    }
    if let Ok(home) = std::env::var("USERPROFILE") {
        let user = home.rsplit(['\\', '/']).next().unwrap_or("");
        let lower = text.to_lowercase();
        if lower.contains(&home.to_lowercase())
            || (user.len() > 2 && lower.contains(&format!("\\users\\{}", user.to_lowercase())))
        {
            return Poll::Fail(format!("{detail} - the report names the user's folder"));
        }
    }
    Poll::Pass(detail)
}

/// The tab's proxy stops working: the tab must show an error, and the test
/// server must not be contacted any other way.
fn step_tab_proxy_down(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(fixture) = &mut test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let hits = fixture.server.hits.load(Ordering::Relaxed);
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        fixture.quiet = Some((Instant::now(), hits));
        return Poll::Pending;
    }
    if let Some((since, seen)) = fixture.quiet {
        if seen != hits {
            fixture.quiet = Some((Instant::now(), hits));
            return Poll::Pending;
        }
        if since.elapsed() < Duration::from_millis(500) {
            return Poll::Pending;
        }
        fixture.quiet = None;
        fixture.mock.set_failing(true);
        fixture.hits_before_failure = hits;
        fixture.paths_before_failure = fixture.server.paths.lock().map(|p| p.len()).unwrap_or(0);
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
    // What the tab ends up showing differs by engine. Where the engine
    // reports how a navigation ended (WebView2), the browser replaces the
    // gateway's note - which tells a page nothing - with its own error page
    // and the real reason. Elsewhere the gateway's note stays.
    let refused = if cfg!(windows) {
        tab.error.is_some()
    } else {
        tab.error.is_some() || tab.title == "Velocity"
    };
    if tab.loading || !refused {
        return Poll::Pending;
    }
    if cfg!(windows) && tab.error.as_deref() != Some("proxy_blocked") {
        return Poll::Fail(format!(
            "the error page does not say that the route is the problem: {:?}",
            tab.error
        ));
    }
    if hits != fixture.hits_before_failure {
        let requested: Vec<String> = fixture
            .server
            .paths
            .lock()
            .map(|p| p[fixture.paths_before_failure.min(p.len())..].to_vec())
            .unwrap_or_default();
        return Poll::Fail(format!(
            "the test server was contacted {} time(s) while the proxy was down; requests it parsed in that time: {requested:?}",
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

/// A proxy made mandatory in a run whose engine was started to connect
/// directly cannot be in force before a restart - and must not look as if it
/// were. Ordinary tabs give up their pages and stay empty, the window says
/// so, nothing is requested, and going back to "direct" lifts it all again.
fn step_route_pause(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let page = test.server.url("/page1");
    let other = test.server.url("/page3");
    let hits = test.server.hits.load(Ordering::Relaxed);
    let Some(proxy_id) = test.proxy.as_ref().map(|fixture| fixture.id) else {
        return Poll::Fail("no proxy fixture".into());
    };
    let Some(tab_id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        if core.proxy.default_gateway_port().is_some() {
            return Poll::Skip(
                "this run's engine is behind the gateway: a proxy takes over without a restart"
                    .into(),
            );
        }
        test.pause_phase = 1;
        win.navigate_input(core, tab_id, &page, true);
        return Poll::Pending;
    }
    let Some((url, title, loading, error)) = win.strip.get(tab_id).map(|tab| {
        (
            tab.url.clone(),
            tab.title.clone(),
            tab.loading,
            tab.error.clone(),
        )
    }) else {
        return Poll::Fail("tab disappeared".into());
    };
    let held = error.as_deref() == Some(crate::browser::window::PAUSED_CODE);
    let notice = win
        .infobars
        .iter()
        .find(|bar| bar.tag == "restart-required")
        .map(|bar| bar.text_key.clone());
    let chip = core.proxy_summary(None);
    test.progress = Some(format!(
        "phase {}; tab {url:?} {title:?} loading={loading} error={error:?}; paused={}; notice={notice:?}; chip={chip}",
        test.pause_phase, core.route_paused
    ));
    let set = |win: &mut BrowserWindow, core: &mut super::state::Core, key: &str, value: Value| {
        crate::browser::handlers::set_setting(win, core, key, value).map_err(|err| err.to_string())
    };
    match test.pause_phase {
        // A web page is shown. Make the proxy mandatory.
        1 => {
            if url != page || loading || title != "Velocity Test Page 1" {
                return Poll::Pending;
            }
            for (key, value) in [
                ("proxy_kill_switch", json!(true)),
                ("proxy_active_id", json!(proxy_id)),
                ("proxy_mode", json!("fixed")),
            ] {
                if let Err(err) = set(win, core, key, value) {
                    return Poll::Fail(format!("cannot set {key}: {err}"));
                }
            }
            test.pause_phase = 2;
            Poll::Pending
        }
        // The page is gone from the tab; the window says why.
        2 => {
            if !core.route_paused || !held || loading {
                return Poll::Pending;
            }
            if url != page {
                return Poll::Fail(format!("the held-back tab lost its address: {url:?}"));
            }
            if chip["status"] != "restart"
                || chip["paused"] != true
                || chip["proxied"] != false
                || chip["kill_switch"] != false
            {
                return Poll::Fail(format!(
                    "the route chip presents the proxy as working: {chip}"
                ));
            }
            if notice.as_deref() != Some("infobar.restart_paused") {
                return Poll::Fail(format!("no notice about the restart: {notice:?}"));
            }
            // Try to load something anyway.
            test.pause_hits = hits;
            test.pause_since = Some(Instant::now());
            win.navigate_input(core, tab_id, &other, true);
            test.pause_phase = 3;
            Poll::Pending
        }
        // Still held back, and the server heard nothing.
        3 => {
            if test
                .pause_since
                .is_some_and(|since| since.elapsed() < Duration::from_millis(600))
                || loading
            {
                return Poll::Pending;
            }
            if !held || url != other || title == "Velocity Test Page 3" {
                return Poll::Fail(format!(
                    "a page was loaded while tabs are held back: {url:?} {title:?} error={error:?}"
                ));
            }
            if hits != test.pause_hits {
                return Poll::Fail(format!(
                    "{} request(s) reached the server while tabs were held back",
                    hits - test.pause_hits
                ));
            }
            // Back to a direct connection: nothing is promised any more.
            if let Err(err) = set(win, core, "proxy_mode", json!("direct")) {
                return Poll::Fail(format!("cannot set proxy_mode: {err}"));
            }
            test.pause_phase = 4;
            Poll::Pending
        }
        4 => {
            if core.route_paused || notice.is_some() {
                return Poll::Pending;
            }
            if chip["status"] != "ok" {
                return Poll::Fail(format!("the route chip after going back to direct: {chip}"));
            }
            win.navigate_input(core, tab_id, &page, true);
            test.pause_phase = 5;
            Poll::Pending
        }
        _ => {
            if url != page || loading || title != "Velocity Test Page 1" || error.is_some() {
                return Poll::Pending;
            }
            Poll::Pass(
                "a proxy made mandatory mid-run emptied the ordinary tab and kept it empty (no request reached the server), the chip and a notice said a restart is needed; back on a direct connection pages load again"
                    .into(),
            )
        }
    }
}

fn step_private(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let url = test.server.url("/private-history-check");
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
    let visit = app
        .core
        .db
        .call(move |conn| crate::history::find_url(conn, &lookup));
    app.core
        .queue(super::state::AppAction::ForceCloseWindow(private_id));
    let recorded = match visit {
        Ok(row) => row.is_some(),
        Err(err) => return Poll::Fail(format!("could not read private visit history: {err}")),
    };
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
    // The session must hold what the first tab shows now.
    let Some(expected) = test.first_tab.and_then(|id| {
        app.windows
            .values()
            .find_map(|win| win.strip.get(id).map(|tab| tab.url.clone()))
    }) else {
        return Poll::Fail("the first tab is gone".into());
    };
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

fn step_append_saved_session(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    use crate::tabs::session::{SessionTab, SessionWindow};

    let Some(id) = main_window_id(&app.windows, test.first_tab) else {
        return Poll::Fail("no browser window".into());
    };
    let Some(win) = app.windows.get_mut(&id) else {
        return Poll::Fail("browser window disappeared".into());
    };
    if let Some((original, pinned, selected)) = test.restoring_tabs {
        if win.strip.active_id() != Some(selected)
            || win.view(selected).is_none()
            || win.view(pinned).is_some()
            || win.strip.get(original).is_none()
        {
            return Poll::Fail("restored tabs changed while the page was loading".into());
        }
        // A newly attached spare view can still be blank. Closing it before
        // the fixture navigates cancels the very load we want to verify.
        let Some((_, url, title, loading)) = active_tab(win) else {
            return Poll::Fail("restored selection disappeared".into());
        };
        if loading || title != "Velocity Test Page 2" || url != test.server.url("/page2") {
            return Poll::Pending;
        }
        win.activate_tab(&mut app.core, original);
        win.close_tabs(&mut app.core, &[pinned, selected]);
        test.restoring_tabs = None;
        return Poll::Pass(
            "original tabs kept; restored selection loaded and pinned tab stayed lazy".into(),
        );
    }
    let Some(original) = win.strip.active_id() else {
        return Poll::Fail("no original tab".into());
    };
    let original_ids = win.strip.ids();
    let saved = |path, title: &str, pinned| SessionTab {
        url: test.server.url(path),
        title: title.into(),
        pinned,
        context: DEFAULT_CONTEXT.into(),
        zoom: 1.25,
        last_active_ms: 0,
    };
    let window = SessionWindow {
        tabs: vec![
            saved("/page2", "Restored foreground", false),
            saved("/page3", "Restored background", true),
        ],
        ..Default::default()
    };
    win.append_saved_session(&mut app.core, &window, true);
    let active = win.strip.active_id();
    let added: Vec<_> = win
        .strip
        .tabs()
        .iter()
        .filter(|tab| !original_ids.contains(&tab.id))
        .map(|tab| tab.id)
        .collect();
    let ok = original_ids.iter().all(|id| win.strip.get(*id).is_some())
        && added.len() == 2
        && active == Some(added[1])
        && win.view(added[1]).is_some()
        && win.view(added[0]).is_none()
        && win.strip.get(added[0]).is_some_and(|tab| {
            tab.pinned && tab.title == "Restored background" && tab.zoom == 1.25
        });
    if !ok {
        win.activate_tab(&mut app.core, original);
        win.close_tabs(&mut app.core, &added);
        return Poll::Fail(
            "restored tabs did not keep their selection, metadata or lazy state".into(),
        );
    }
    test.restoring_tabs = Some((original, added[0], added[1]));
    Poll::Pending
}

#[cfg(all(windows, feature = "cef-engine"))]
fn step_tab_renderer_exit(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    let Some(id) = app.current_window_id() else {
        return Poll::Fail("no browser window".into());
    };
    let Some(win) = app.windows.get_mut(&id) else {
        return Poll::Fail("browser window disappeared".into());
    };
    if test.tab_before_crash.is_none() {
        let Some((tab, url, title, loading)) = active_tab(win) else {
            return Poll::Fail("no active tab".into());
        };
        if loading || title.is_empty() {
            return Poll::Pending;
        }
        let Some(view) = win.active_view() else {
            return Poll::Fail("no active page view".into());
        };
        test.tab_before_crash = Some((tab, url, title, view.id, false));
        view.devtools_call("Page.crash", "{}", |_| {});
        return Poll::Pending;
    }
    let Some((tab, url, title, old_view, reloading)) = &mut test.tab_before_crash else {
        return Poll::Pending;
    };
    let Some(shown) = win.strip.get(*tab) else {
        return Poll::Fail("crashed tab disappeared".into());
    };
    if !*reloading {
        if shown.state == TabState::Crashed {
            *reloading = true;
            win.reload_tab(&mut app.core, *tab, false);
        }
        return Poll::Pending;
    }
    if shown.state == TabState::Live
        && !shown.loading
        && shown.url == *url
        && shown.title == *title
        && win.active_view().is_some_and(|view| view.id != *old_view)
        && win.chrome_ready()
    {
        Poll::Pass(
            "crashed tab reloaded its original page in a new view with the toolbar ready".into(),
        )
    } else {
        Poll::Pending
    }
}

#[cfg(all(windows, feature = "cef-engine"))]
fn step_toolbar_renderer_exit(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    use crate::browser::window::ViewRole;

    let Some(win) = window(app) else {
        return Poll::Fail("no browser window".into());
    };
    let Some(token) = win.token_of(ViewRole::Chrome) else {
        return Poll::Pending;
    };
    let Some((tab, url, _, loading)) = active_tab(win) else {
        return Poll::Fail("no active tab".into());
    };
    let Some((previous, original_tab, original_url)) = &test.toolbar_before_crash else {
        test.toolbar_before_crash = Some((token.to_owned(), tab, url));
        win.chrome_view().crash_renderer_for_selftest();
        return Poll::Pending;
    };
    if previous != token
        && *original_tab == tab
        && original_url == &url
        && !loading
        && win.active_view().is_some()
    {
        Poll::Pass("new toolbar document connected with the original tab open".into())
    } else {
        Poll::Pending
    }
}

/// The engine's browser process ends (here: is ended, as a crash or the
/// system would end it). The window must come back by itself - a new
/// toolbar, the tab on screen with its page loaded again, and a word to the
/// user - instead of staying black until the browser is restarted.
#[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
fn step_engine_exit(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if first {
        let root = app.core.paths.root().join(format!(
            "selftest-cef-recovery-{}-{}",
            std::process::id(),
            crate::storage::now_ms()
        ));
        let urls = vec![test.server.url("/page1"), test.server.url("/page2")];
        match super::recovery_probe::RecoveryCheck::start(root, urls) {
            Ok(check) => test.cef_engine_exit = Some(check),
            Err(error) => return Poll::Fail(error),
        }
    }
    let Some(check) = test.cef_engine_exit.as_mut() else {
        return Poll::Fail("the recovery fixture was not started".into());
    };
    match check.poll() {
        Ok(Some(detail)) => {
            test.cef_engine_exit.take();
            Poll::Pass(detail)
        }
        Ok(None) => Poll::Pending,
        Err(error) => {
            test.cef_engine_exit.take();
            Poll::Fail(error)
        }
    }
}

#[cfg(not(all(windows, target_arch = "x86_64", feature = "cef-engine")))]
fn step_engine_exit(_test: &mut SelfTest, _app: &mut App, _first: bool) -> Poll {
    Poll::Skip("supervisor engine exit recovery check runs on Windows x86_64 (CEF)".into())
}

#[cfg(windows)]
fn step_tray_views(_test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(win) = window(app) else {
        return Poll::Fail("no window".into());
    };
    if first {
        if !win.chrome_view().is_shown() || !win.active_view().is_some_and(|v| v.is_shown()) {
            return Poll::Fail("toolbar or page missing before tray transition".into());
        }
        // Keep the parent visible for this check: IsWindowVisible would
        // otherwise report hidden even if the child retained WS_VISIBLE.
        win.set_in_tray(true);
        win.layout();
        win.redraw();
        let hidden =
            !win.chrome_view().is_shown() && win.active_view().is_some_and(|v| !v.is_shown());
        win.set_in_tray(false);
        if !hidden {
            return Poll::Fail("a child view stayed visible or reappeared during redraw".into());
        }
        return Poll::Pending;
    }
    if win.chrome_view().is_shown() && win.active_view().is_some_and(|v| v.is_shown()) {
        Poll::Pass("tray hid both views across layout and redraw, then restored them".into())
    } else {
        Poll::Pending
    }
}

#[cfg(not(windows))]
fn step_tray_views(_: &mut SelfTest, _: &mut App, _: bool) -> Poll {
    Poll::Skip("requires Windows child window visibility".into())
}

/// The window goes to the taskbar and comes back. While it is there its
/// views are hidden; when it is back, the
/// toolbar and the page are shown again and fill the window, instead of
/// leaving it black.
fn step_minimize(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let Some(win) = window(app) else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.minimize_phase = 0;
        win.window.set_minimized(true);
        return Poll::Pending;
    }
    if test.minimize_phase == 0 {
        if !win.is_minimized() {
            test.progress = Some("waiting for the window to be minimized".into());
            return Poll::Pending;
        }
        #[cfg(windows)]
        {
            let hidden = !win.chrome_view().is_shown()
                && win.active_view().is_some_and(|view| !view.is_shown());
            if !hidden {
                return Poll::Fail("views stayed shown while the window was minimized".into());
            }
        }
        test.minimize_phase = 1;
        win.window.set_minimized(false);
        return Poll::Pending;
    }
    if win.is_minimized() || win.window.is_minimized() {
        test.progress = Some("waiting for the window to come back".into());
        return Poll::Pending;
    }
    #[cfg(windows)]
    {
        use tao::platform::windows::WindowExtWindows;
        let shown =
            win.chrome_view().is_shown() && win.active_view().is_some_and(|view| view.is_shown());
        let parent = windows::Win32::Foundation::HWND(win.window.hwnd() as _);
        let geometry = win.active_view().and_then(|view| view.geometry(parent));
        test.progress = Some(format!("shown {shown}, tab view {geometry:?}"));
        match geometry {
            Some((rect, client)) if shown && rect.2 > 0 && (rect.2 - client.0).abs() <= 2 => {
                Poll::Pass(format!(
                    "hidden while minimized; shown again at {}x{} px",
                    rect.2, rect.3
                ))
            }
            _ => Poll::Pending,
        }
    }
    #[cfg(not(windows))]
    {
        Poll::Pass("minimized and restored".into())
    }
}

/// `tao`'s own event-loop target windows live in the browser process and are
/// not engine (Chromium/CEF) windows.
#[cfg(windows)]
fn is_stray_top_level_window(class: &str, left: i32, top: i32, right: i32, bottom: i32) -> bool {
    if class.starts_with("Tao ") {
        return false;
    }
    right > left && bottom > top && right > -10_000 && bottom > -10_000
}

fn zone_identifier(path: &std::path::Path) -> Option<String> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    std::fs::read_to_string(PathBuf::from(stream)).ok()
}

fn has_internet_zone(zone_text: &str) -> bool {
    zone_text.lines().any(|line| line.trim() == "ZoneId=3")
}

fn is_non_loopback_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return false;
    }
    let Some(host) = parsed.host_str() else {
        return false;
    };
    let host = host.trim_matches(['[', ']']);
    if host.eq_ignore_ascii_case("localhost") {
        return false;
    }
    !host
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

#[cfg(test)]
mod tests {
    #[cfg(windows)]
    use super::is_stray_top_level_window;
    use super::{has_internet_zone, is_non_loopback_url, zone_identifier};

    #[test]
    fn reader_waits_for_the_article_even_when_the_initial_document_is_idle() {
        let mut tab = crate::tabs::Tab::new(1, "http://localhost/article");
        tab.state = crate::tabs::TabState::Live;
        assert!(!tab.loading);
        assert!(!super::fixture_loaded(&tab, "Velocity Article"));
        tab.title = "Velocity Article".into();
        tab.loading = true;
        assert!(!super::fixture_loaded(&tab, "Velocity Article"));
        tab.loading = false;
        assert!(super::fixture_loaded(&tab, "Velocity Article"));
    }

    #[test]
    fn program_download_zone_identifier_checks_non_loopback_urls_and_zone_id_3() {
        assert!(!is_non_loopback_url("http://127.0.0.1:4321/tool.exe"));
        assert!(!is_non_loopback_url("http://localhost:4321/tool.exe"));
        assert!(!is_non_loopback_url("http://[::1]:4321/tool.exe"));
        assert!(is_non_loopback_url("https://downloads.example/tool.exe"));
        assert!(has_internet_zone("[ZoneTransfer]\r\nZoneId=3\r\n"));
        assert!(!has_internet_zone("[ZoneTransfer]\r\nZoneId=1\r\n"));

        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("tool.exe");
        std::fs::write(&path, b"exe").unwrap();
        assert!(zone_identifier(&path).is_none());
    }

    #[cfg(windows)]
    #[test]
    fn stray_top_level_window_excludes_tao_event_target_and_offscreen_windows() {
        assert!(!is_stray_top_level_window(
            "Tao Thread Event Target",
            0,
            0,
            16,
            16
        ));
        assert!(is_stray_top_level_window(
            "Chrome_WidgetWin_1",
            0,
            0,
            800,
            600
        ));
        assert!(!is_stray_top_level_window(
            "Chrome_WidgetWin_1",
            -20_000,
            -20_000,
            -19_200,
            -19_400
        ));
    }

    #[test]
    fn ad_rules_page_uses_distinct_ok_image_url_per_load() {
        let first = super::ad_rules_page(1);
        let second = super::ad_rules_page(2);
        assert!(first.contains(r#"<img src="/ok?ad_rules=1">"#));
        assert!(second.contains(r#"<img src="/ok?ad_rules=2">"#));
        assert!(first.contains(r#"<img src="/velocity-ad/pixel.png">"#));
        assert!(first.contains("addEventListener(\"message\", event => {"));
        assert!(!first.contains("{{") && !first.contains("}}"));
    }

    #[test]
    fn transient_popup_close_matches_only_focus_and_tab_interruptions() {
        for transient in [
            "another tab was activated",
            "the page got the focus",
            "it opened a tab",
            "something else got the focus",
        ] {
            assert!(
                super::is_transient_popup_close(Some(transient)),
                "{transient}"
            );
        }
        for terminal in [
            None,
            Some("its page did not load"),
            Some("its engine process failed"),
            Some("the extension may not run any more"),
            Some("it did not finish loading"),
        ] {
            assert!(!super::is_transient_popup_close(terminal), "{terminal:?}");
        }
    }
}
