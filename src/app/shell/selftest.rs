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
    cell::RefCell,
    io::{BufRead, BufReader, Read, Write},
    net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream},
    path::PathBuf,
    rc::Rc,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use serde_json::{json, Value};

use super::App;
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

const PAGE2: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Test Page 2</title></head>
<body><p>page two</p></body></html>"#;

const PAGE3: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Test Page 3</title></head>
<body><p>page three</p></body></html>"#;

/// A page that opens a window by itself while it loads (nobody asked), and
/// has a link that opens one when the user clicks it.
const POPUP_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Popup Page</title></head>
<body><a href="/page3" target="_blank" style="position:fixed;left:0;top:0;right:0;height:40%;display:block">opens a new tab when clicked</a>
<script>window.open("/page2");</script>
<script>requestAnimationFrame(function () { requestAnimationFrame(function () { setTimeout(function () { document.title += " (painted)"; }, 50); }); });</script></body></html>"#;

/// A page with a color input across its top: the color it is given goes
/// into its title.
const COLOR_PAGE: &str = r##"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Color Page</title></head>
<body><input type="color" id="color" value="#336699" style="position:fixed;left:0;top:0;width:100%;height:40%;display:block">
<script>
document.getElementById("color").addEventListener("change", function () { document.title = "Velocity Color: " + this.value; });
requestAnimationFrame(function () { requestAnimationFrame(function () { setTimeout(function () { document.title += " (painted)"; }, 50); }); });
</script></body></html>"##;

/// A page with a file input across its top: what the page reads of the
/// chosen files goes into its title.
const UPLOAD_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Upload Page</title></head>
<body><input type="file" id="files" accept=".txt,image/png" multiple style="position:fixed;left:0;top:0;width:100%;height:40%;display:block">
<script>
document.getElementById("files").addEventListener("change", function () {
  var files = this.files;
  if (!files.length) { document.title = "Velocity Upload: none"; return; }
  var reader = new FileReader();
  reader.onload = function () { document.title = "Velocity Upload: " + files.length + " " + files[0].name + " " + reader.result; };
  reader.onerror = function () { document.title = "Velocity Upload: unreadable"; };
  reader.readAsText(files[0]);
});
requestAnimationFrame(function () { requestAnimationFrame(function () { setTimeout(function () { document.title += " (painted)"; }, 50); }); });
</script></body></html>"#;

/// A page whose title says which color scheme the engine offers it, and
/// keeps saying it when that changes.
const SCHEME_PAGE_TITLE: &str = "Velocity Scheme Page: ";
const SCHEME_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Scheme Page</title></head>
<body><p>color scheme</p><script>
var dark = matchMedia("(prefers-color-scheme: dark)");
function say() { document.title = "Velocity Scheme Page: " + (dark.matches ? "dark" : "light"); }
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

/// A page that plays a short tone through the engine's media: decoded and
/// rendered by Web Audio (no sound device needed), and opened by an
/// `<audio>` element. Its title says what came of it.
const MEDIA_PAGE_TITLE: &str = "Velocity Media: ";
const MEDIA_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Media Page</title></head>
<body><p>media</p><script>
function out(text) { document.title = "Velocity Media: " + text; }
(async function () {
  try {
    var data = await (await fetch("/tone.wav")).arrayBuffer();
    var context = new OfflineAudioContext(1, 8000, 8000);
    var buffer = await context.decodeAudioData(data);
    var source = context.createBufferSource();
    source.buffer = buffer;
    source.connect(context.destination);
    source.start();
    var rendered = await context.startRendering();
    var samples = rendered.getChannelData(0), peak = 0;
    for (var i = 0; i < samples.length; i++) peak = Math.max(peak, Math.abs(samples[i]));
    var audio = document.createElement("audio");
    audio.muted = true;
    audio.preload = "auto";
    var length = await new Promise(function (done, failed) {
      // The length may be told after the metadata (GStreamer says Infinity
      // first, now and then): the first finite one counts, or what the
      // element says once it has all of it.
      var told = function () { if (isFinite(audio.duration)) done(audio.duration); };
      audio.onloadedmetadata = told;
      audio.ondurationchange = told;
      // GStreamer may still say Infinity when everything is loaded, and tell
      // the length a moment later (`durationchange`, handled above): the
      // page waits for that, and says what the element says only after 5 s.
      audio.oncanplaythrough = function () {
        if (isFinite(audio.duration)) done(audio.duration);
        else setTimeout(function () { done(audio.duration); }, 5000);
      };
      audio.onerror = function () { failed("the element could not open it (" + (audio.error && audio.error.code) + ")"); };
      audio.src = "/tone.wav";
      audio.load();
    });
    out("decoded " + buffer.duration.toFixed(2) + " s, peak " + peak.toFixed(2) + ", element " + length.toFixed(2) + " s");
  } catch (e) {
    out("error " + e);
  }
})();
</script></body></html>"#;

/// A page that asks for full screen when clicked; its title says what
/// came of it.
const FULLSCREEN_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Fullscreen Page</title></head>
<body style="margin:0"><button id="go" style="position:fixed;left:0;top:0;width:100%;height:40%">full screen</button>
<script>
document.getElementById("go").addEventListener("click", function () {
  document.documentElement.requestFullscreen().then(function () {}, function (e) { document.title = "Velocity Fullscreen: refused " + e; });
});
document.addEventListener("fullscreenchange", function () {
  document.title = "Velocity Fullscreen: " + (document.fullscreenElement ? "in" : "out");
});
requestAnimationFrame(function () { requestAnimationFrame(function () { setTimeout(function () { document.title += " (painted)"; }, 50); }); });
</script></body></html>"#;

/// A page that plays the tone once, by itself (muted, so that it may).
const PLAYING_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Playing Page</title></head>
<body><audio src="/tone.wav" autoplay muted></audio></body></html>"#;

/// One second of a 440 Hz tone at half the full scale: 8 kHz, mono,
/// 16-bit PCM in a WAV file.
fn tone_wav() -> Vec<u8> {
    const RATE: u32 = 8000;
    let samples: Vec<i16> = (0..RATE)
        .map(|n| {
            let phase = 2.0 * std::f64::consts::PI * 440.0 * f64::from(n) / f64::from(RATE);
            (phase.sin() * 16384.0) as i16
        })
        .collect();
    let data_len = (samples.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_len as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_len).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&RATE.to_le_bytes());
    wav.extend_from_slice(&(RATE * 2).to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_len.to_le_bytes());
    for sample in samples {
        wav.extend_from_slice(&sample.to_le_bytes());
    }
    wav
}

/// A page with three matches of one word, for the find bar.
const FIND_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Find Page</title></head>
<body><p>needle one</p><p>needle two</p><p>and the third needle</p></body></html>"#;

/// A page to print, taller than a screen: a fixed green bar at the top, a
/// red block under it, a blue one at the very end.
const PRINT_TITLE: &str = "Velocity Print Page";
const PRINT_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Print Page</title>
<style>html,body{margin:0;background:#fff}#bar{position:fixed;top:0;left:0;right:0;height:40px;background:#00c000}
#top{height:200px;margin-top:60px;background:#e00000}#gap{height:2600px}#end{height:200px;background:#0000e0}</style></head>
<body><div id="bar"></div><div id="top"></div><div id="gap"></div><div id="end"></div></body></html>"#;

/// A sign-in form that stays on its page when sent.
const LOGIN_TITLE: &str = "Velocity Login Page";
const LOGIN_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Login Page</title></head>
<body><form id="f" onsubmit="event.preventDefault(); document.title = 'Velocity Login Sent';">
<input id="u" name="user" autocomplete="username"><input id="p" name="pass" type="password" autocomplete="current-password">
<button id="go" type="submit">Sign in</button></form></body></html>"#;

/// A contact form, with a card field and a hidden one that are never read.
const FORM_TITLE: &str = "Velocity Form Page";
const FORM_PAGE: &str = r#"<!doctype html><html><head><meta charset="utf-8"><title>Velocity Form Page</title></head>
<body><form id="f" onsubmit="event.preventDefault(); document.title = 'Velocity Form Sent';">
<input id="name" autocomplete="name"><input id="email" type="email"><input id="phone" name="phone">
<input id="city" name="city"><input id="card" autocomplete="cc-number"><input id="secret" type="hidden" name="email2">
<button id="go" type="submit">Send</button></form></body></html>"#;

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
/// How long the file and color steps wait for their page before they close
/// its tab and fail, short of their own timeout.
const STEP_TAB_PATIENCE: Duration = Duration::from_secs(25);
/// How long `/slow-page` takes to answer.
const SLOW_PAGE_DELAY: Duration = Duration::from_secs(3);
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
/// A download sent slowly (`/slow-download`): this many parts of 16 KiB,
/// one every 100 ms; part n is all bytes n.
const SLOW_PARTS: usize = 40;
const SLOW_PART: usize = 16 * 1024;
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
                    thread::spawn(move || {
                        serve(stream, &urls.0, &urls.1, port, &paths, &headers);
                    });
                }
            })?;
        Ok(TestServer {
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

/// A query value with its `%XX` written out.
fn percent_decoded(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = Vec::new();
    let mut at = 0;
    while at < bytes.len() {
        if bytes[at] == b'%' && at + 2 < bytes.len() {
            if let Some(byte) = std::str::from_utf8(&bytes[at + 1..at + 3])
                .ok()
                .and_then(|hex| u8::from_str_radix(hex, 16).ok())
            {
                out.push(byte);
                at += 3;
                continue;
            }
        }
        out.push(bytes[at]);
        at += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn serve(
    stream: TcpStream,
    internal_url: &str,
    redirect_target: &str,
    port: u16,
    paths: &std::sync::Mutex<Vec<String>>,
    navigation_headers: &std::sync::Mutex<Vec<String>>,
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
            }
            _ => break,
        }
    }
    let path = request_line.split_whitespace().nth(1).unwrap_or("/");
    let path = path.split('?').next().unwrap_or("/");
    if path == "/page1" {
        if let Ok(mut kept) = navigation_headers.lock() {
            if kept.is_empty() {
                *kept = header_lines.clone();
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
    if path == "/slow-download" {
        // A file sent slowly, to pause and resume while it comes.
        let mut stream = stream;
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Disposition: attachment; filename=\"velocity-selftest-slow.bin\"\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            SLOW_PARTS * SLOW_PART
        );
        if stream.write_all(head.as_bytes()).is_err() {
            return;
        }
        for part in 0..SLOW_PARTS {
            if stream.write_all(&[part as u8; SLOW_PART]).is_err() {
                return;
            }
            let _ = stream.flush();
            thread::sleep(Duration::from_millis(100));
        }
        return;
    }
    if path == "/slow-page" {
        // A page that answers only after a while: time for the user to
        // stop its loading.
        thread::sleep(SLOW_PAGE_DELAY);
        let mut stream = stream;
        let body = "<!doctype html><html><head><meta charset=\"utf-8\"><title>Velocity Slow Page</title></head><body><p>slow</p></body></html>";
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
            body.len()
        );
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body.as_bytes());
        let _ = stream.flush();
        return;
    }
    if path == "/cached-page" {
        // A page any cache may keep for an hour: only a load that skips the
        // cache asks for it again. Each document names itself with a random
        // number, so that a load from the cache is told from the one before.
        let mut stream = stream;
        let body = format!(
            "<!doctype html><html><head><meta charset=\"utf-8\"><title>Velocity Cached</title></head><body><p>cached</p><script>document.title = 'Velocity Cached {load} ' + Math.random();</script></body></html>"
        );
        let head = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nCache-Control: max-age=3600\r\nConnection: close\r\n\r\n",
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
        "/page2" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PAGE2.as_bytes().to_vec(),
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
        "/surrogate-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            SURROGATE_PAGE.as_bytes().to_vec(),
        ),
        "/media-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            MEDIA_PAGE.as_bytes().to_vec(),
        ),
        // What the request carried, as text (a network rule's changes to
        // headers are read from it).
        "/echo-headers" => (
            "200 OK",
            "text/plain; charset=utf-8",
            "Cache-Control: no-store\r\nX-Velocity-Server: yes\r\n",
            header_lines.join("\n").into_bytes(),
        ),
        // A sign-in page that sends the user back where the query says.
        "/auth-start" => {
            let to = request_line
                .split_whitespace()
                .nth(1)
                .and_then(|target| target.split_once("?to="))
                .map(|(_, to)| percent_decoded(to))
                .unwrap_or_default();
            (
                "302 Found",
                "text/plain",
                Box::leak(format!("Location: {to}\r\nCache-Control: no-store\r\n").into_boxed_str()),
                Vec::new(),
            )
        }
        "/tone.wav" => ("200 OK", "audio/wav", "", tone_wav()),
        "/fullscreen-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            FULLSCREEN_PAGE.as_bytes().to_vec(),
        ),
        "/playing-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PLAYING_PAGE.as_bytes().to_vec(),
        ),
        "/shown-in-its-tab.pdf" => ("200 OK", "application/pdf", "", square_pdf()),
        "/find-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            FIND_PAGE.as_bytes().to_vec(),
        ),
        "/form-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            FORM_PAGE.as_bytes().to_vec(),
        ),
        "/login-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            LOGIN_PAGE.as_bytes().to_vec(),
        ),
        "/print-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            PRINT_PAGE.as_bytes().to_vec(),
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
        "/color-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            COLOR_PAGE.as_bytes().to_vec(),
        ),
        "/upload-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            UPLOAD_PAGE.as_bytes().to_vec(),
        ),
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
        "/host-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Host page</title></head><body><p>A page an extension's content script is for.</p></body></html>".to_vec(),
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
        "/move-page" => (
            "200 OK",
            "text/html; charset=utf-8",
            "",
            b"<!doctype html><html><head><meta charset=\"utf-8\"><title>Moving tab</title></head><body><p>A tab that moves.</p><script>window.__loadedAt = Date.now();</script></body></html>".to_vec(),
        ),
        "/tool.exe" => (
            "200 OK",
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"velocity-selftest-tool.exe\"\r\n",
            EXE_DOWNLOAD_BODY.to_vec(),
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

/// Cookies the engine was asked for, as (name, value) pairs.
type CookiesRead = Result<Vec<crate::webview::host::StoredCookie>, String>;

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
    /// What the window showed before the engine was made to fail: the
    /// toolbar's view, the active tab, its address and title.
    /// Progress of the minimize step: 0 asked to minimize, 1 asked to restore.
    minimize_phase: u8,
    engine_exit: Option<(crate::webview::events::ViewId, TabId, String, String)>,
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
    /// Progress of `step_webauthn`.
    webauthn: Option<WebAuthnCheck>,
    /// Progress of `step_site_switch`.
    site_switch: Option<SwitchCheck>,
    extension_host: Option<SwitchCheck>,
    /// Progress of `step_geolocation`.
    geolocation: Option<SwitchCheck>,
    /// Where the engine writes its record of its network activity for the
    /// network contexts created during the test (see `webview::net_log`).
    net_log_dir: PathBuf,
    /// Progress of `step_names_through_proxy`.
    names: Option<NameCheck>,
    /// Progress of `step_webrtc_through_proxy`.
    webrtc: Option<WebRtcCheck>,
    /// Start of the idle measurement: when, and the processor time used
    /// until then by the browser process and by the engine (ms).
    idle_start: Option<(Instant, u64, u64)>,
    /// The browser's threads when the idle measurement started.
    idle_threads: Vec<crate::performance::ThreadCpu>,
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
    /// When the upload step clicked the file input, how often, and the
    /// file its stand-in for the user chose.
    upload_clicked: Option<Instant>,
    upload_clicks: u32,
    upload_file: Option<PathBuf>,
    upload_tab: Option<TabId>,
    color_tab: Option<TabId>,
    /// The hard reload step's tab, its stage, and the title it last saw.
    cached_tab: Option<TabId>,
    cached_stage: u8,
    cached_title: String,
    /// The stop step's tab, its stage, and when the stage began.
    stop_tab: Option<TabId>,
    stop_stage: u8,
    stop_at: Option<Instant>,
    /// When the color step clicked the color input, and how often.
    color_clicked: Option<Instant>,
    color_clicks: u32,
    /// Progress of the theme step.
    theme_phase: u8,
    /// Progress of the translation step, and the engine's last answer to
    /// one of its scripts.
    translate_phase: u8,
    translate_answer: Arc<std::sync::Mutex<Option<String>>>,
    /// Progress of the password step, and the engine's last answer to one
    /// of its scripts.
    password_phase: u8,
    password_answer: Arc<std::sync::Mutex<Option<String>>>,
    /// Progress of the pause step: its phase, since when, and the size of
    /// the file being written then.
    held_phase: u8,
    held_since: Option<Instant>,
    held_size: u64,
    /// The print step's PDF, once written: its pages, or why not.
    printed: Rc<RefCell<Option<Result<usize, String>>>>,
    print_asked: bool,
    /// What the PDF viewer's page said of its first page's picture.
    pdf_answer: Arc<std::sync::Mutex<Option<String>>>,
    pdf_asked: Option<Instant>,
    /// The toast of `site_notification_is_shown_by_windows`, once shown.
    #[cfg_attr(not(windows), allow(dead_code))]
    toast_tag: Option<String>,
    /// Progress of the find step, and the selected match it saw first.
    find_phase: u8,
    find_first: u32,
    /// The tab of the stand-in script step.
    surrogate_tab: Option<TabId>,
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
    /// The engine takes cookies (WebView2, Servo): the import's are read
    /// back from it.
    import_cookie_taken: bool,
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
    extension_phase: u8,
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
    /// What the engine had of the extension's window's forms: (filled,
    /// passwords saved), once `step_extension` read it.
    extension_window_forms: Option<(bool, bool)>,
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
    mock: crate::proxy::testkit::MockProxy,
    /// Id of the proxy profile pointing at `mock`.
    id: i64,
    tab: TabId,
    /// Requests the test web server had seen before the failure scenario.
    hits_before_failure: u64,
    /// Requests recorded by the test web server before the failure scenario.
    paths_before_failure: usize,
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
// A fresh frame's window: an engine may give it only once the frame's
// first document is there.
async function frameWindow() {
  const frame = document.createElement("iframe");
  document.body.appendChild(frame);
  for (let waited = 0; !frame.contentWindow && waited < 5000; waited += 50) {
    await new Promise((resolve) => setTimeout(resolve, 50));
  }
  return frame.contentWindow;
}
(async () => {
  try {
    const page = await call(window.RTCPeerConnection);
    const inFrame = await frameWindow();
    const fromFrame = inFrame
      ? await call(inFrame.RTCPeerConnection)
      : { state: "error: the frame has no window", candidates: [] };
    // An engine built without WebRTC has no RTCPeerConnection at all.
    const available = typeof window.RTCPeerConnection === "function"
      || (inFrame ? typeof inFrame.RTCPeerConnection === "function" : null);
    window.__webrtc = { available, state: page.state, candidates: page.candidates, frame: fromFrame };
  } catch (error) {
    window.__webrtc = { error: String(error) };
  }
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
pub const WATCHDOG_LIMIT: Duration = Duration::from_secs(150);

/// A small dump of the stuck process beside the report (`<report>.dmp`):
/// every thread's stack, so the place the UI thread waits in can be read
/// (CI prints it with cdb). Windows only; elsewhere nothing is written.
pub fn write_stuck_dump(report_path: &std::path::Path) {
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::{
            Foundation::{CloseHandle, GENERIC_WRITE},
            Storage::FileSystem::{
                CreateFileW, CREATE_ALWAYS, FILE_ATTRIBUTE_NORMAL, FILE_SHARE_NONE,
            },
            System::{
                Diagnostics::Debug::{MiniDumpNormal, MiniDumpWriteDump},
                Threading::{GetCurrentProcess, GetCurrentProcessId},
            },
        };
        let mut path = report_path.as_os_str().to_owned();
        path.push(".dmp");
        // SAFETY: the file is created, written by MiniDumpWriteDump with
        // this process's pseudo-handle, and closed here.
        unsafe {
            let file = match CreateFileW(
                &HSTRING::from(path.as_os_str()),
                GENERIC_WRITE.0,
                FILE_SHARE_NONE,
                None,
                CREATE_ALWAYS,
                FILE_ATTRIBUTE_NORMAL,
                None,
            ) {
                Ok(file) => file,
                Err(err) => {
                    tracing::error!(%err, "cannot create the dump of the stuck run");
                    return;
                }
            };
            if let Err(err) = MiniDumpWriteDump(
                GetCurrentProcess(),
                GetCurrentProcessId(),
                file,
                MiniDumpNormal,
                None,
                None,
                None,
            ) {
                tracing::error!(%err, "cannot write the dump of the stuck run");
            }
            let _ = CloseHandle(file);
        }
    }
    #[cfg(not(windows))]
    let _ = report_path;
}

/// Written by the watchdog when the run did not finish: the scenario could
/// not report for itself because the UI thread is stuck.
pub fn write_stuck_report(
    report_path: &std::path::Path,
    stage: &str,
    running: Duration,
    metrics: &crate::performance::Metrics,
    engine: &(&str, Option<String>),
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
            "engine": engine.0,
            "engine_version": engine.1,
        },
    });
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    eprintln!("{text}");
    if let Err(err) = std::fs::write(report_path, text) {
        tracing::error!(%err, "cannot write the self-test report");
    }
}

/// The report of a run that could not start because the web engine is not
/// installed.
#[cfg(windows)]
pub fn write_missing_runtime_report(report_path: &std::path::Path) {
    let report = json!({
        "ok": false,
        "error": "webview2_runtime_missing",
        "detail": "The Microsoft Edge WebView2 Runtime is not installed; the browser cannot start without it.",
        "environment": {
            "version": crate::VERSION,
            "os": super::platform::os_description(),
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

/// The Linux development shell's engine (WebKitGTK), on which some of the
/// browser's features are not wired.
fn development_shell() -> bool {
    crate::webview::engine::Engine::current() == crate::webview::engine::Engine::WebKitGtk
}

/// WebView2: the engine whose own tools (its network log, its virtual
/// authenticator, its processes) some steps look into.
fn webview2() -> bool {
    crate::webview::engine::Engine::current() == crate::webview::engine::Engine::WebView2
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
        Ok(SelfTest {
            report_path,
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
                    name: "file_chosen_reaches_the_page",
                    timeout: second(30),
                    run: step_upload,
                },
                Step {
                    name: "color_chosen_reaches_the_page",
                    timeout: second(30),
                    run: step_color,
                },
                Step {
                    name: "hard_reload_skips_the_cache",
                    timeout: second(30),
                    run: step_hard_reload,
                },
                Step {
                    name: "stop_cancels_a_page_on_its_way",
                    timeout: second(30),
                    run: step_stop,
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
                    name: "find_in_page_counts_matches",
                    timeout: second(20),
                    run: step_find,
                },
                Step {
                    name: "pdf_is_shown_in_its_tab",
                    timeout: second(30),
                    run: step_pdf,
                },
                Step {
                    name: "pdf_text_is_found_and_selected",
                    timeout: second(20),
                    run: step_pdf_text,
                },
                Step {
                    name: "pdf_is_saved_from_its_viewer",
                    timeout: second(20),
                    run: step_pdf_save,
                },
                Step {
                    name: "site_notification_is_shown_by_windows",
                    timeout: second(20),
                    run: step_site_toast,
                },
                Step {
                    name: "sound_is_decoded_and_played_by_the_engine",
                    timeout: second(30),
                    run: step_media,
                },
                Step {
                    name: "page_fullscreen_is_entered_and_left",
                    timeout: second(20),
                    run: step_page_fullscreen,
                },
                Step {
                    name: "tab_shows_that_it_plays",
                    timeout: second(20),
                    run: step_playing,
                },
                Step {
                    name: "password_is_saved_and_filled",
                    timeout: second(40),
                    run: step_password,
                },
                Step {
                    name: "form_is_kept_and_filled",
                    timeout: second(40),
                    run: step_autofill,
                },
                Step {
                    name: "page_is_printed_to_pdf",
                    timeout: second(60),
                    run: step_print,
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
                    name: "download_pauses_and_resumes",
                    timeout: second(40),
                    run: step_download_pause,
                },
                Step {
                    name: "program_download_ends_or_waits_for_a_decision",
                    timeout: second(40),
                    run: step_program_download,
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
                    name: "tab_proxy_routes_through_the_gateway",
                    timeout: second(40),
                    run: step_tab_proxy,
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
                    name: "extension_window_fills_forms_as_chosen",
                    timeout: second(5),
                    run: step_extension_window_forms,
                },
                Step {
                    name: "webauthn_signs_in_with_a_passkey_in_a_tab",
                    timeout: second(60),
                    run: step_webauthn,
                },
                Step {
                    name: "tab_moves_to_another_window_as_it_is",
                    timeout: second(40),
                    run: step_tab_move,
                },
                Step {
                    name: "extension_opens_a_window_of_its_own",
                    timeout: second(60),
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
                    name: "page_asks_where_the_device_is",
                    timeout: second(40),
                    run: step_geolocation,
                },
                Step {
                    name: "extension_runs_on_the_browsers_runtime",
                    timeout: second(60),
                    run: step_extension_host,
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
                    name: "minimize_and_restore_show_the_views_again",
                    timeout: second(20),
                    run: step_minimize,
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
            download_dir,
            chrome_height_before: 0.0,
            minimize_phase: 0,
            engine_exit: None,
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
            webauthn: None,
            site_switch: None,
            extension_host: None,
            geolocation: None,
            net_log_dir,
            names: None,
            webrtc: None,
            idle_start: None,
            idle_threads: Vec::new(),
            menu_phase: 0,
            menu_shape: (0, 0),
            menu_load: 0,
            menu_clicks: 0,
            menu_clicked: None,
            popup_clicked: None,
            popup_clicks: 0,
            upload_clicked: None,
            upload_clicks: 0,
            upload_file: None,
            upload_tab: None,
            color_tab: None,
            cached_tab: None,
            cached_stage: 0,
            cached_title: String::new(),
            stop_tab: None,
            stop_stage: 0,
            stop_at: None,
            color_clicked: None,
            color_clicks: 0,
            theme_phase: 0,
            translate_phase: 0,
            translate_answer: Arc::new(std::sync::Mutex::new(None)),
            password_phase: 0,
            password_answer: Arc::new(std::sync::Mutex::new(None)),
            held_phase: 0,
            held_since: None,
            held_size: 0,
            printed: Rc::new(RefCell::new(None)),
            print_asked: false,
            surrogate_tab: None,
            pdf_answer: Arc::default(),
            pdf_asked: None,
            toast_tag: None,
            find_phase: 0,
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
            import_cookie_taken: false,
            import_source: String::new(),
            import_locked: None,
            #[cfg(windows)]
            import_cookie_lock: None,
            import_cookie_value: String::new(),
            import_cookie_expires: 0,
            import_other: None,
            extension_phase: 0,
            extension_id: String::new(),
            extension_report: Arc::new(std::sync::Mutex::new(None)),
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
            extension_window_forms: None,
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
            .is_some_and(|tab| !tab.loading && tab.title == title && tab.state == TabState::Live)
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
            // As the timers will see the two tabs a day after they were
            // last used, with the default timers: asleep by then where the
            // engine can suspend a page, still running where it cannot.
            let policy = LifecyclePolicy {
                sleep_minutes: 15,
                discard_minutes: 120,
                can_suspend: crate::webview::can_suspend(),
            };
            let later = crate::storage::now_ms() + 24 * 3_600_000;
            let decision = |id: TabId| {
                let mut tab = win.strip.get(id)?.clone();
                if crate::webview::can_suspend() {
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
            if !win.spare_view_is_idle() || test.step_started.elapsed() < Duration::from_millis(700)
            {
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
    if development_shell() {
        return Poll::Skip("the page context menu is not wired for the development shell".into());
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
                // The browser's entries for a link (the page's screenshot,
                // offered on the page itself, is not one).
                let links = menu
                    .actions
                    .iter()
                    .filter(|action| {
                        **action != crate::browser::context_menu::ContextAction::CapturePage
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
    if development_shell() {
        return Poll::Skip(
            "the development shell does not report whether a user gesture is behind a new window"
                .into(),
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

/// A page's file input: a click opens the system's "Open" dialog (answered
/// here by a stand-in for the user), with the types the page accepts, and
/// the page reads the file chosen.
fn step_upload(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::app::shell::platform::{answer_open_dialogs_with, open_dialogs_asked};
    if webview2() || development_shell() {
        return Poll::Skip(
            "the engine shows its own file dialog, which the self-test cannot answer".into(),
        );
    }
    const CONTENT: &str = "velocity-upload-content";
    let url = test.server.url("/upload-page");
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        let file = std::env::temp_dir().join(format!(
            "velocity-selftest-upload-{}.txt",
            std::process::id()
        ));
        if let Err(err) = std::fs::write(&file, CONTENT) {
            return Poll::Fail(format!("the file to choose could not be written: {err}"));
        }
        answer_open_dialogs_with(Some(vec![file.clone()]));
        test.upload_file = Some(file);
        test.upload_clicks = 0;
        test.upload_clicked = None;
        // A tab of its own, closed when done: the steps after it find the
        // window as it was.
        test.upload_tab = Some(win.open_tab(
            core,
            &url,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some(tab_id) = test.upload_tab else {
        return Poll::Fail("the step was not started".into());
    };
    let title = win
        .strip
        .get(tab_id)
        .map(|tab| (tab.loading, tab.title.clone()))
        .unwrap_or_default();
    let painted = !title.0 && title.1.strip_suffix(PAINTED) == Some("Velocity Upload Page");
    let asked = open_dialogs_asked();
    test.progress = Some(format!(
        "clicks sent: {}; loading: {}; title: {:?}; dialogs asked: {asked:?}",
        test.upload_clicks, title.0, title.1
    ));
    let read = title
        .1
        .strip_prefix("Velocity Upload: ")
        .map(|read| read.trim_end_matches(PAINTED).to_string());
    if let Some(read) = read {
        let asked = answer_open_dialogs_with(None);
        win.close_tab(core, tab_id);
        test.upload_tab = None;
        if let Some(file) = test.upload_file.take() {
            let _ = std::fs::remove_file(file);
        }
        let name = format!("velocity-selftest-upload-{}.txt", std::process::id());
        if read != format!("1 {name} {CONTENT}") {
            return Poll::Fail(format!("the page read {read:?}"));
        }
        let Some((pattern, multiple)) = asked.first() else {
            return Poll::Fail("the page got a file without the dialog being asked".into());
        };
        let pattern = pattern.clone().unwrap_or_default();
        if !pattern.split(';').any(|one| one == "*.txt")
            || !pattern.split(';').any(|one| one == "*.png")
            || !multiple
        {
            return Poll::Fail(format!(
                "the dialog was asked for {pattern:?}, several: {multiple}"
            ));
        }
        return Poll::Pass(format!(
            "a click on the file input asked the dialog for {pattern} (several allowed); the page read the chosen file's name and content"
        ));
    }
    // Short of the step's time: its tab goes, so that the steps after
    // it find the window as it was, and the failure says what was seen.
    if test.step_started.elapsed() > STEP_TAB_PATIENCE {
        answer_open_dialogs_with(None);
        win.close_tab(core, tab_id);
        test.upload_tab = None;
        let tabs = win.strip.len();
        return Poll::Fail(format!(
            "no answer in {} s; {}; {tabs} tab(s) left",
            STEP_TAB_PATIENCE.as_secs(),
            test.progress.clone().unwrap_or_default()
        ));
    }
    if !painted && test.upload_clicks == 0 {
        return Poll::Pending;
    }
    // A click the engine dropped gets no answer; repeat it.
    let due = asked.is_empty()
        && test
            .upload_clicked
            .is_none_or(|at| at.elapsed() > CLICK_PATIENCE);
    if due {
        let page_height = (win.logical_size().1 - win.chrome_height()).max(100.0);
        let clicked = win
            .view(tab_id)
            .is_some_and(|view| view.synthetic_left_click(80.0, page_height * 0.2));
        if !clicked {
            return Poll::Fail("the click could not be sent".into());
        }
        test.upload_clicks += 1;
        test.upload_clicked = Some(Instant::now());
    }
    Poll::Pending
}

/// A page's color input: a click opens the system's color dialog (answered
/// here by a stand-in for the user) at the input's color, and the page gets
/// the color chosen.
/// Ctrl+F5: a page the cache keeps comes from the cache when it is loaded
/// again, and from the server when it is reloaded past the cache.
fn step_hard_reload(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let url = test.server.url("/cached-page");
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.cached_stage = 0;
        test.cached_title.clear();
        test.cached_tab = Some(win.open_tab(
            core,
            &url,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some(tab_id) = test.cached_tab else {
        return Poll::Fail("the step was not started".into());
    };
    let (loading, title) = win
        .strip
        .get(tab_id)
        .map(|tab| (tab.loading, tab.title.clone()))
        .unwrap_or_default();
    // "Velocity Cached <server's count> <random>", of a document not seen yet.
    let served = title
        .strip_prefix("Velocity Cached ")
        .and_then(|rest| rest.split_whitespace().next())
        .and_then(|count| count.parse::<usize>().ok());
    let fresh = !loading && served.is_some() && title != test.cached_title;
    test.progress = Some(format!(
        "stage {}; loading: {loading}; title: {title:?}",
        test.cached_stage
    ));
    // Its tab goes when the step ends: the steps after it find the window
    // as it was.
    fn finish(win: &mut BrowserWindow, core: &mut super::Core, tab: TabId, poll: Poll) -> Poll {
        win.close_tab(core, tab);
        poll
    }
    if test.step_started.elapsed() > STEP_TAB_PATIENCE {
        let seen = test.progress.clone().unwrap_or_default();
        return {
            test.cached_tab = None;
            finish(
                win,
                core,
                tab_id,
                Poll::Fail(format!(
                    "no answer in {} s; {seen}",
                    STEP_TAB_PATIENCE.as_secs()
                )),
            )
        };
    }
    if !fresh {
        return Poll::Pending;
    }
    let served = served.unwrap_or_default();
    test.cached_title = title;
    let ends = !matches!((test.cached_stage, served), (0, 1) | (1, 1));
    if ends {
        test.cached_tab = None;
    }
    match (test.cached_stage, served) {
        (0, 1) => {
            // Loaded again, as by typing its address: from the cache.
            test.cached_stage = 1;
            win.navigate_display(core, tab_id, &url, false, false);
            Poll::Pending
        }
        (1, 1) => {
            test.cached_stage = 2;
            win.reload_tab(core, tab_id, true);
            Poll::Pending
        }
        (2, 2) => finish(
            win,
            core,
            tab_id,
            Poll::Pass("loaded again from the cache (the server asked once), then reloaded past it (asked a second time)".into()),
        ),
        (1, _) => finish(
            win,
            core,
            tab_id,
            Poll::Fail(format!("loading the page again asked the server again ({served} times): the cache was not used")),
        ),
        (stage, _) => finish(
            win,
            core,
            tab_id,
            Poll::Fail(format!("stage {stage}: the server was asked {served} times")),
        ),
    }
}

/// Stop: a page on its way, asked for but not yet answered, does not come
/// after the user stopped it, and the page that was there stays.
fn step_stop(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let page = test.server.url("/page1");
    let slow = test.server.url("/slow-page");
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        test.stop_stage = 0;
        test.stop_at = None;
        test.stop_tab = Some(win.open_tab(
            core,
            &page,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some(tab_id) = test.stop_tab else {
        return Poll::Fail("the step was not started".into());
    };
    let (loading, title) = win
        .strip
        .get(tab_id)
        .map(|tab| (tab.loading, tab.title.clone()))
        .unwrap_or_default();
    let asked = test.server.requests_for("/slow-page");
    test.progress = Some(format!(
        "stage {}; loading: {loading}; title: {title:?}; slow page asked {asked} time(s)",
        test.stop_stage
    ));
    let end = |test: &mut SelfTest, win: &mut BrowserWindow, core: &mut super::Core, poll| {
        win.close_tab(core, tab_id);
        test.stop_tab = None;
        poll
    };
    if test.step_started.elapsed() > STEP_TAB_PATIENCE {
        let seen = test.progress.clone().unwrap_or_default();
        return end(
            test,
            win,
            core,
            Poll::Fail(format!(
                "no answer in {} s; {seen}",
                STEP_TAB_PATIENCE.as_secs()
            )),
        );
    }
    let since = test.stop_at.map(|at| at.elapsed()).unwrap_or_default();
    match test.stop_stage {
        0 if !loading && title.starts_with("Velocity Test Page 1") => {
            test.stop_stage = 1;
            test.stop_at = Some(Instant::now());
            win.navigate_display(core, tab_id, &slow, false, false);
            Poll::Pending
        }
        // Asked for, and not answered yet: the user stops it.
        1 if asked > 0 && since < SLOW_PAGE_DELAY / 2 => {
            test.stop_stage = 2;
            test.stop_at = Some(Instant::now());
            win.run_command(core, Command::Stop);
            Poll::Pending
        }
        1 if since >= SLOW_PAGE_DELAY / 2 => end(
            test,
            win,
            core,
            Poll::Fail(format!(
                "the slow page was not asked for in {} ms",
                (SLOW_PAGE_DELAY / 2).as_millis()
            )),
        ),
        2 if title.contains("Slow") => end(
            test,
            win,
            core,
            Poll::Fail("the page that was stopped came all the same".into()),
        ),
        // Well past the time the server answered.
        2 if since > SLOW_PAGE_DELAY + Duration::from_secs(2) => {
            if loading || !title.starts_with("Velocity Test Page 1") {
                let seen = test.progress.clone().unwrap_or_default();
                return end(
                    test,
                    win,
                    core,
                    Poll::Fail(format!("after the stop: {seen}")),
                );
            }
            end(
                test,
                win,
                core,
                Poll::Pass(format!(
                    "a page on its way was stopped and did not come ({} s after the stop, with its server's answer {} s after it was asked for); the page that was there stayed",
                    (SLOW_PAGE_DELAY + Duration::from_secs(2)).as_secs(),
                    SLOW_PAGE_DELAY.as_secs()
                )),
            )
        }
        _ => Poll::Pending,
    }
}

fn step_color(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::app::shell::platform::{answer_color_dialogs_with, color_dialogs_asked};
    if webview2() || development_shell() {
        return Poll::Skip(
            "the engine shows its own color dialog, which the self-test cannot answer".into(),
        );
    }
    let url = test.server.url("/color-page");
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        answer_color_dialogs_with(Some((0x12, 0xab, 0xef)));
        test.color_clicks = 0;
        test.color_clicked = None;
        // A tab of its own, closed when done: the steps after it find the
        // window as it was.
        test.color_tab = Some(win.open_tab(
            core,
            &url,
            crate::tabs::InsertAt::End,
            true,
            None,
            crate::tabs::DEFAULT_CONTEXT,
        ));
        return Poll::Pending;
    }
    let Some(tab_id) = test.color_tab else {
        return Poll::Fail("the step was not started".into());
    };
    let title = win
        .strip
        .get(tab_id)
        .map(|tab| (tab.loading, tab.title.clone()))
        .unwrap_or_default();
    let painted = !title.0 && title.1.strip_suffix(PAINTED) == Some("Velocity Color Page");
    let asked = color_dialogs_asked();
    test.progress = Some(format!(
        "clicks sent: {}; loading: {}; title: {:?}; dialogs asked: {asked:?}",
        test.color_clicks, title.0, title.1
    ));
    if let Some(read) = title.1.strip_prefix("Velocity Color: ") {
        let read = read.trim_end_matches(PAINTED).to_string();
        let asked = answer_color_dialogs_with(None);
        win.close_tab(core, tab_id);
        test.color_tab = None;
        if read != "#12abef" {
            return Poll::Fail(format!("the page got {read:?}"));
        }
        if asked.first() != Some(&Some((0x33, 0x66, 0x99))) {
            return Poll::Fail(format!(
                "the dialog did not start at the input's color: {asked:?}"
            ));
        }
        return Poll::Pass(
            "a click on the color input opened the dialog at the input's color (#336699), and the page got the color chosen (#12abef)".into(),
        );
    }
    // Short of the step's time: its tab goes, so that the steps after
    // it find the window as it was, and the failure says what was seen.
    if test.step_started.elapsed() > STEP_TAB_PATIENCE {
        answer_color_dialogs_with(None);
        win.close_tab(core, tab_id);
        test.color_tab = None;
        let tabs = win.strip.len();
        return Poll::Fail(format!(
            "no answer in {} s; {}; {tabs} tab(s) left",
            STEP_TAB_PATIENCE.as_secs(),
            test.progress.clone().unwrap_or_default()
        ));
    }
    if !painted && test.color_clicks == 0 {
        return Poll::Pending;
    }
    // A click the engine dropped gets no answer; repeat it.
    let due = asked.is_empty()
        && test
            .color_clicked
            .is_none_or(|at| at.elapsed() > CLICK_PATIENCE);
    if due {
        let page_height = (win.logical_size().1 - win.chrome_height()).max(100.0);
        let clicked = win
            .view(tab_id)
            .is_some_and(|view| view.synthetic_left_click(80.0, page_height * 0.2));
        if !clicked {
            return Poll::Fail("the click could not be sent".into());
        }
        test.color_clicks += 1;
        test.color_clicked = Some(Instant::now());
    }
    Poll::Pending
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
        .find(|item| item["url"] == url.as_str())
        .and_then(|item| item["id"].as_i64());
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
    let on_bar =
        |core: &super::Core, url: &str| core.bookmarks_bar.iter().any(|item| item["url"] == url);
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
            // The cookie: taken by the engine (WebView2, Servo), which is
            // then asked for it back; the development shell's engine has no
            // way in.
            let cookies = report.cookies.clone().unwrap_or_default();
            test.import_cookie_taken = !cookies.unsupported;
            if cfg!(windows) || test.import_cookie_taken {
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
        2 if test.import_cookie_taken && test.import_cookie_checked.is_none() => {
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
                } else if test.import_cookie_taken {
                    format!(
                        "a profile in the layout of Chrome was found, its bookmarks and history were read while its database was held open and locked, its cookies went into the engine and were read back from it ({}){}; the bookmarks bar showed what was on that browser's bar, and nothing of that browser's was changed or left copied",
                        test.import_cookie_checked.clone().unwrap_or_default(),
                        test.import_locked
                            .as_deref()
                            .map(|locked| format!("; {locked}"))
                            .unwrap_or_default()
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
  try {
    const active = await chrome.tabs.query({ active: true, currentWindow: true });
    out.active = active.map((tab) => tab.url || "");
    const tabs = await chrome.tabs.query({ url: "*://*/switch-page*" });
    out.found = tabs.length;
    const { site } = await chrome.storage.local.get({ site: false });
    await chrome.storage.local.set({ site: !site });
    out.sent = 0;
    for (const tab of tabs) {
      try {
        await chrome.tabs.sendMessage(tab.id, { site: !site });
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
const HOST_MANIFEST: &str = r#"{
  "manifest_version": 3,
  "name": "Velocity self-test runtime",
  "version": "1.0",
  "permissions": ["storage", "tabs", "webRequest", "contextMenus", "notifications", "cookies", "history", "bookmarks", "webNavigation", "offscreen", "topSites", "sessions", "downloads", "declarativeNetRequest", "identity"],
  "host_permissions": ["<all_urls>"],
  "content_scripts": [{ "matches": ["<all_urls>"], "js": ["content.js"] }],
  "background": { "service_worker": "background.js" },
  "action": { "default_popup": "popup.html" }
}"#;
const HOST_BACKGROUND: &str = r#"const seen = [];
let offscreenReady = false;
let lastHistory = null;
let lastDom = null;
chrome.webNavigation.onHistoryStateUpdated.addListener((details) => { lastHistory = details.url; });
chrome.webNavigation.onDOMContentLoaded.addListener((details) => { lastDom = details.url; });
chrome.declarativeNetRequest.updateDynamicRules({
  removeRuleIds: [777],
  addRules: [{ id: 777, priority: 1, action: { type: "modifyHeaders", requestHeaders: [
    { header: "x-velocity-selftest", operation: "set", value: "changed" },
    { header: "x-velocity-drop", operation: "remove" }],
    responseHeaders: [
    { header: "x-velocity-server", operation: "remove" },
    { header: "x-velocity-added", operation: "set", value: "yes" }] },
    condition: { urlFilter: "/echo-headers", resourceTypes: ["xmlhttprequest"] } }],
}).catch(() => {});
chrome.downloads.onCreated.addListener(() => {});
chrome.downloads.onChanged.addListener(() => {});
chrome.history.onVisited.addListener(() => {});
const markEvents = [];
chrome.bookmarks.onCreated.addListener((id, mark) => { if (mark.url === "https://velocity-selftest.example/mark") markEvents.push(id); });
const cookieEvents = [];
chrome.cookies.onChanged.addListener((info) => { if (info.cookie.name === "vt") cookieEvents.push(info.removed ? "removed" : "added"); });
const until = (test, ms) => new Promise((done) => { const started = Date.now(); const poll = () => (test() || Date.now() - started > ms ? done() : setTimeout(poll, 100)); poll(); });
let lastMenuClick = null;
chrome.contextMenus.onClicked.addListener((info, tab) => { lastMenuClick = { id: info.menuItemId, page: info.pageUrl, tab: tab && tab.id }; });
chrome.webRequest.onBeforeRequest.addListener((details) => { seen.push(details); }, { urls: ["<all_urls>"] });
const sentHeaders = [];
chrome.webRequest.onBeforeSendHeaders.addListener((details) => { sentHeaders.push(details); }, { urls: ["<all_urls>"] }, ["requestHeaders"]);
const received = [];
chrome.webRequest.onHeadersReceived.addListener((details) => { received.push(details); }, { urls: ["<all_urls>"] }, ["responseHeaders"]);
let sentAfter = 0;
chrome.webRequest.onSendHeaders.addListener((details) => { if (details.url.includes("/host-page")) sentAfter++; }, { urls: ["<all_urls>"] }, ["requestHeaders"]);
chrome.runtime.onMessage.addListener((message, sender, respond) => {
  if (message && message.offscreenReady) {
    offscreenReady = true;
    return;
  }
  if (message && message.offscreen) {
    chrome.offscreen.createDocument({ url: "offscreen.html", reasons: ["TESTING"], justification: "self-test" })
      .then(() => new Promise((done) => { const started = Date.now(); const poll = () => (offscreenReady || Date.now() - started > 8000 ? done() : setTimeout(poll, 100)); poll(); }))
      .then(() => chrome.offscreen.closeDocument())
      .then(() => respond({ ready: offscreenReady, closed: true }))
      .catch((error) => respond({ error: String((error && error.message) || error) }));
    return true;
  }
  if (message && message.capture) {
    chrome.tabs.captureVisibleTab()
      .then((url) => respond({ prefix: url.slice(0, 22), size: url.length }))
      .catch((error) => respond({ error: String((error && error.message) || error) }));
    return true;
  }
  if (message && message.history) {
    respond({ history: lastHistory, dom: lastDom });
    return;
  }
  if (message && message.data) {
    Promise.all([chrome.history.search({ text: "", maxResults: 3 }), chrome.bookmarks.getTree(), chrome.topSites.get(), chrome.sessions.getRecentlyClosed({ maxResults: 5 })])
      .then(([pages, tree, top, closed]) => {
        const address = "https://velocity-selftest.example/ext-history";
        return Promise.all([chrome.storage.managed.get({ fallback: 1 }).then((got) => chrome.storage.managed.set({ x: 1 }).then(() => "writable", () => got.fallback === 1 ? "read-only" : "wrong"))]).then(([managed]) => Promise.all([chrome.downloads.search({}), chrome.downloads.download({ url: "https://velocity-selftest.example/x" }).then(() => "started", (error) => String((error && error.message) || error))]).then(([listed, refused]) => chrome.history.addUrl({ url: address })
          .then(() => chrome.history.search({ text: "velocity-selftest.example", maxResults: 5 }))
          .then((found) => chrome.history.deleteUrl({ url: address }).then(() => chrome.history.search({ text: "velocity-selftest.example", maxResults: 5 })).then((gone) =>
            chrome.bookmarks.create({ title: "Self-test", url: "https://velocity-selftest.example/mark" })
              .then((mark) => until(() => markEvents.length > 0, 4000).then(() => chrome.bookmarks.update(mark.id, { title: "Self-test 2" }))
                .then((renamed) => chrome.bookmarks.search({ url: "https://velocity-selftest.example/mark" })
                  .then((hits) => chrome.bookmarks.remove(mark.id).then(() => chrome.bookmarks.search({ url: "https://velocity-selftest.example/mark" })
                    .then((after) => respond({ pages: Array.isArray(pages) ? pages.length : -1, top: Array.isArray(top) && Array.isArray(closed), root: tree[0].id, roots: tree[0].children.length,
                      created: markEvents.length, added: found.length, deleted: gone.length, downloads: Array.isArray(listed) ? listed.length : -1, download: String(refused), renamed: renamed.title, hits: hits.length, after: after.length, managed }))))))))));
      })
      .catch((error) => respond({ error: String((error && error.message) || error) }));
    return true;
  }
  if (message && message.cookies) {
    const url = sender.tab.url;
    chrome.cookies.set({ url, name: "vt", value: "1", path: "/" })
      .then(() => chrome.cookies.get({ url, name: "vt" }))
      .then((got) => until(() => cookieEvents.includes("added"), 4000).then(() => chrome.cookies.getAll({ url }).then((all) =>
        chrome.cookies.remove({ url, name: "vt" }).then((removed) =>
          chrome.cookies.get({ url, name: "vt" }).then((after) =>
            until(() => cookieEvents.includes("removed"), 4000).then(() =>
              respond({ value: got && got.value, listed: all.some((c) => c.name === "vt"), removed: !!removed, after, events: cookieEvents.join() })))))))
      .catch((error) => respond({ error: String((error && error.message) || error) }));
    return true;
  }
  if (message && message.auth) {
    const origin = new URL(sender.tab.url).origin;
    const back = chrome.identity.getRedirectURL("cb") + "?code=abc";
    chrome.identity.launchWebAuthFlow({ url: origin + "/auth-start?to=" + encodeURIComponent(back), interactive: true })
      .then((got) => respond({ got, redirect: chrome.identity.getRedirectURL() }), (error) => respond({ error: String((error && error.message) || error) }));
    return true;
  }
  if (message && message.notify) {
    chrome.notifications
      .create({ type: "basic", title: "Self-test", message: "hello", iconUrl: "icon.png" })
      .then((id) => chrome.notifications.getAll().then((all) => chrome.notifications.clear(id).then((cleared) => respond({ id, listed: !!all[id], cleared }))));
    return true;
  }
  if (message && message.menu) {
    chrome.contextMenus.create({ id: "selftest-entry", title: "Self-test entry", contexts: ["all"] }, () => respond({ created: !chrome.runtime.lastError }));
    return true;
  }
  if (message && message.menuclick) {
    respond({ clicked: lastMenuClick });
    return;
  }
  if (message && message.zoom) {
    chrome.tabs.setZoom(sender.tab.id, 1.5)
      .then(() => chrome.tabs.getZoom(sender.tab.id))
      .then((zoom) => chrome.management.getSelf().then((me) => respond({ zoom, name: me.name })));
    return true;
  }
  if (message && message.seen) {
    respond({ page: seen.filter((d) => d.url.includes("/host-page")).length, other: seen.filter((d) => !d.url.includes("/host-page")).length, type: (seen.find((d) => d.url.includes("/host-page")) || {}).type, before: sentHeaders.filter((d) => d.url.includes("/host-page") && Array.isArray(d.requestHeaders)).length, after: sentAfter,
      got: received.filter((d) => d.url.includes("/host-page") && d.statusCode === 200 && Array.isArray(d.responseHeaders) && d.responseHeaders.some((h) => h.name.toLowerCase() === "content-type") && /^HTTP\/1\.1 200/.test(d.statusLine)).length });
    return;
  }
  if (message && message.window) {
    chrome.windows
      .create({ url: "popup.html", type: "popup", width: 320, height: 240 })
      .then((made) => respond({ type: made.type, tabs: made.tabs ? made.tabs.length : 0 }), (error) => respond({ error: String(error && error.message || error) }));
    return true;
  }
  if (!message || message.hello === undefined) return;
  chrome.storage.local
    .set({ hello: message.hello })
    .then(() => chrome.action.setBadgeText({ text: "7", tabId: sender.tab.id }))
    .then(() => chrome.storage.local.get("hello"))
    .then((got) => respond({ stored: got.hello, tab: sender.tab ? sender.tab.id : null }));
  return true;
});
"#;
const HOST_CONTENT: &str = r#"if (location.pathname.startsWith("/host-page")) {
  const set = (name, value) => document.documentElement.setAttribute("data-host-" + name, String(value));
  set("ready", 1);
  chrome.runtime.sendMessage({ hello: 7 }).then(
    (answer) => {
      set("answer", JSON.stringify(answer));
      // Its background listens now: a step of the page is heard.
    history.pushState({}, "", "/host-page?pushed");
    // The step of the page reaches the background a moment later: asked
    // until it has heard.
    const asked = Date.now();
    const askHistory = () =>
      chrome.runtime.sendMessage({ history: 1 }).then(
        (answer) => {
          if (answer && answer.history || Date.now() - asked > 8000) set("history", JSON.stringify(answer));
          else setTimeout(askHistory, 200);
        },
        (error) => set("error", (error && error.message) || error)
      );
    setTimeout(askHistory, 200);
      // Its background listens now: a request of the page's own is seen.
      return fetch("/host-page?second")
        .catch(() => {})
        .then(() => chrome.runtime.sendMessage({ seen: 1 }))
        .then((seen) => set("seen", JSON.stringify(seen)));
    },
    (error) => set("error", (error && error.message) || error)
  );

  // A network rule of the extension changes the headers of this request.
  const tried = { n: 0 };
  const askEcho = () =>
    fetch("/echo-headers", { headers: { "x-velocity-drop": "1" } })
      .then((reply) => reply.text().then((text) => [reply, text]))
      .then(([reply, text]) => {
        const result = { changed: /x-velocity-selftest: changed/i.test(text), dropped: !/x-velocity-drop/i.test(text),
          answerDropped: reply.headers.get("x-velocity-server") === null, answerAdded: reply.headers.get("x-velocity-added") === "yes" };
        if ((result.changed && result.dropped && result.answerDropped && result.answerAdded) || ++tried.n > 10) set("headers", JSON.stringify(result));
        else setTimeout(askEcho, 500);
      })
      .catch((error) => set("headers", "error " + error));
  setTimeout(askEcho, 800);
  chrome.runtime.sendMessage({ offscreen: 1 }).then(
    (answer) => set("offscreen", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ capture: 1 }).then(
    (answer) => set("capture", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ data: 1 }).then(
    (answer) => set("data", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ cookies: 1 }).then(
    (answer) => set("cookies", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ auth: 1 }).then(
    (answer) => set("auth", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ notify: 1 }).then(
    (answer) => set("notify", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ menu: 1 }).then(
    (answer) => set("menu", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ zoom: 1 }).then(
    (answer) => set("zoom", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
  chrome.runtime.sendMessage({ window: 1 }).then(
    (answer) => set("window", JSON.stringify(answer)),
    (error) => set("error", (error && error.message) || error)
  );
}
"#;
const HOST_POPUP: &str = r#"<!doctype html><html><head><meta charset="utf-8"><script src="popup.js"></script></head><body>popup</body></html>"#;
const HOST_OFFSCREEN: &str = r#"<!doctype html><html><head><meta charset="utf-8"><script src="offscreen.js"></script></head><body>offscreen</body></html>"#;
const HOST_OFFSCREEN_SCRIPT: &str = "chrome.runtime.sendMessage({ offscreenReady: true });\n";
const HOST_POPUP_SCRIPT: &str = r#"chrome.runtime.sendMessage({ menuclick: 1 }).then(
  (answer) => document.documentElement.setAttribute("data-host-click", JSON.stringify(answer)),
  (error) => document.documentElement.setAttribute("data-host-error", String((error && error.message) || error))
);
chrome.tabs.query({ active: true, currentWindow: true }).then(
  (tabs) => document.documentElement.setAttribute("data-host-popup", JSON.stringify(tabs.map((tab) => tab.url || ""))),
  (error) => document.documentElement.setAttribute("data-host-error", String((error && error.message) || error))
);
"#;
/// Where a probe's answer goes.
type Answered = Box<dyn Fn(String) + Send>;
const HOST_PROBE: &str = "JSON.stringify(Object.fromEntries([...document.documentElement.attributes].filter((a) => a.name.startsWith('data-host-')).map((a) => [a.name.slice(10), a.value])))";

/// An extension runs on the browser's own runtime (an engine with no
/// extensions of its own: Servo): its background starts, its content script
/// is put into a site's page and its message reaches the background, which
/// keeps it in `chrome.storage`, sets its button's badge in that tab and
/// answers with the tab it came from; the toolbar shows the badge; its
/// window (popup) asks for the active tab and is given the site's. Then it
/// is turned off.
fn step_extension_host(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::extensions::{
        package::Package,
        store,
        zip::testkit::{archive, File},
    };
    if !crate::extensions::runtime::shared::installed() {
        return Poll::Skip(
            "the engine runs extensions of its own (or none): no runtime of the browser's".into(),
        );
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
            File::new("manifest.json", HOST_MANIFEST.as_bytes()),
            File::new("content.js", HOST_CONTENT.as_bytes()),
            File::new("background.js", HOST_BACKGROUND.as_bytes()),
            File::new("popup.html", HOST_POPUP.as_bytes()),
            File::new("popup.js", HOST_POPUP_SCRIPT.as_bytes()),
            File::new("offscreen.html", HOST_OFFSCREEN.as_bytes()),
            File::new("offscreen.js", HOST_OFFSCREEN_SCRIPT.as_bytes()),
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
        test.extension_host = Some(check);
        app.core.db_then(
            move |conn| Ok(store::install(conn, &root, &package, "").map_err(|err| err.to_string())),
            move |app, installed| match installed {
                Ok(Ok(_)) => sync(app, slot),
                other => {
                    let err = match other {
                        Ok(Err(err)) => err,
                        Err(err) => err.to_string(),
                        Ok(Ok(_)) => String::new(),
                    };
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(Err(format!("it could not be installed: {err}")));
                    }
                }
            },
        );
        return Poll::Pending;
    }
    let page = test.server.url("/host-page");
    let Some(check) = test.extension_host.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let id = check.id.clone();
    let report = check.report.lock().ok().and_then(|mut slot| slot.take());
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    let seen = answer
        .as_deref()
        .and_then(|answer| serde_json::from_str::<Value>(answer).ok())
        .and_then(|answer| answer.as_str().map(str::to_string))
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let ask = |check: &mut SwitchCheck, eval: Option<&dyn Fn(Answered)>| {
        if check
            .asked
            .is_some_and(|asked| asked.elapsed() < Duration::from_millis(300))
        {
            return;
        }
        if let Some(eval) = eval {
            let slot = check.answer.clone();
            eval(Box::new(move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(answer);
                }
            }));
            check.asked = Some(Instant::now());
        }
    };
    let waited = |check: &SwitchCheck, ms: u64| {
        check
            .since
            .is_some_and(|since| since.elapsed() >= Duration::from_millis(ms))
    };
    test.progress = Some(format!("phase {}; seen {seen:?}", check.phase));
    match check.phase {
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
                    "the runtime does not run the extension: {:?}, refused {:?}",
                    report.present, report.refused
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
        // The content script's message went to the background and back.
        1 => {
            match seen {
                Some(seen)
                    if seen.get("answer").is_some()
                        && seen.get("window").is_some()
                        && seen.get("seen").is_some()
                        && seen.get("zoom").is_some()
                        && seen.get("menu").is_some()
                        && seen.get("notify").is_some()
                        && seen.get("headers").is_some()
                        && seen.get("auth").is_some()
                        && seen.get("cookies").is_some()
                        && seen.get("data").is_some()
                        && seen.get("history").is_some()
                        && seen.get("capture").is_some()
                        && seen.get("offscreen").is_some() =>
                {
                    let offscreen: Value = seen["offscreen"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if offscreen["ready"] != true || offscreen["closed"] != true {
                        return Poll::Fail(format!("chrome.offscreen answered {offscreen}"));
                    }
                    check
                        .notes
                        .push("its offscreen document ran, spoke and was closed".into());
                    let capture: Value = seen["capture"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if capture["prefix"] != "data:image/png;base64," {
                        return Poll::Fail(format!("tabs.captureVisibleTab answered {capture}"));
                    }
                    check
                        .notes
                        .push("tabs.captureVisibleTab gave a picture of the page".into());
                    let moved: Value = seen["history"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if !moved["history"]
                        .as_str()
                        .is_some_and(|url| url.ends_with("/host-page?pushed"))
                    {
                        return Poll::Fail(format!(
                            "webNavigation.onHistoryStateUpdated did not hear the page's pushState: {moved}"
                        ));
                    }
                    check
                        .notes
                        .push("webNavigation heard the page's pushState".into());
                    let data: Value = seen["data"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if data["top"] != true
                        || data["root"] != "0"
                        || data["roots"].as_u64().unwrap_or(0) < 1
                        || data["pages"].as_i64().unwrap_or(-1) < 0
                        || data["managed"] != "read-only"
                        || data["created"] != 1
                        || data["added"] != 1
                        || data["deleted"] != 0
                        || data["renamed"] != "Self-test 2"
                        || data["hits"] != 1
                        || data["after"] != 0
                        || data["downloads"].as_i64().unwrap_or(-1) < 0
                        || !data["download"]
                            .as_str()
                            .is_some_and(|said| said.contains("not supported"))
                    {
                        return Poll::Fail(format!("chrome.history/bookmarks answered {data}"));
                    }
                    check
                        .notes
                        .push("history was searched, added to and deleted from; the bookmarks' tree was read and a bookmark made, renamed and removed".into());
                    let headers: Value = seen["headers"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if headers["changed"] != true
                        || headers["dropped"] != true
                        || headers["answerDropped"] != true
                        || headers["answerAdded"] != true
                    {
                        return Poll::Fail(format!(
                            "declarativeNetRequest modifyHeaders did not change the request's headers: {headers} ({})",
                            seen["headers"]
                        ));
                    }
                    check
                        .notes
                        .push("a modifyHeaders rule set one request header and removed another, removed one response header and set another".into());
                    let auth: Value = seen["auth"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    let wanted = format!("{}cb?code=abc", auth["redirect"].as_str().unwrap_or("?"));
                    if auth["got"] != wanted.as_str() || !wanted.contains(".chromiumapp.org/") {
                        return Poll::Fail(format!(
                            "identity.launchWebAuthFlow answered {auth}, not {wanted}"
                        ));
                    }
                    check.notes.push(
                        "identity.launchWebAuthFlow opened a page that went to the redirect address, and said so"
                            .into(),
                    );
                    let cookies: Value = seen["cookies"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if cookies["value"] != "1"
                        || cookies["listed"] != true
                        || cookies["removed"] != true
                        || !cookies["after"].is_null()
                    {
                        return Poll::Fail(format!("chrome.cookies answered {cookies}"));
                    }
                    if cookies["events"] != "added,removed" {
                        return Poll::Fail(format!(
                            "cookies.onChanged told {} instead of added,removed",
                            cookies["events"]
                        ));
                    }
                    check.notes.push(
                        "a cookie was set, read, listed and removed, and onChanged told of both"
                            .into(),
                    );
                    let notified: Value = seen["notify"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if notified["listed"] != true
                        || notified["cleared"] != true
                        || !notified["id"].is_string()
                    {
                        return Poll::Fail(format!("chrome.notifications answered {notified}"));
                    }
                    check
                        .notes
                        .push("a notification was shown, listed and cleared".into());
                    // The page menu offers the extension's entry, and a
                    // choice of it reaches the extension.
                    let page_url = app
                        .windows
                        .values()
                        .find_map(|win| win.strip.get(tab).map(|tab| tab.url.clone()))
                        .unwrap_or_default();
                    let on_page = crate::extensions::runtime::context_menus::Target {
                        page_url,
                        ..Default::default()
                    };
                    let groups = crate::extensions::runtime::shared::with(|host| {
                        host.menus_for(&on_page, false, &|_| None)
                    })
                    .unwrap_or_default();
                    let offered = groups
                        .iter()
                        .flat_map(|(_, _, entries)| entries.iter())
                        .any(|entry| {
                            entry.id == "selftest-entry" && entry.label == "Self-test entry"
                        });
                    if !offered {
                        return Poll::Fail(format!(
                            "the page menu does not offer the entry: {groups:?}"
                        ));
                    }
                    if let Some(out) = crate::extensions::runtime::shared::with(|host| {
                        host.menu_clicked(&id, "selftest-entry", &on_page, tab)
                    }) {
                        crate::extensions::runtime::shared::for_browser(out);
                    }
                    check
                        .notes
                        .push("its entry is in the page menu and its click reached it".into());
                    let zoom: Value = seen["zoom"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    let applied = app
                        .windows
                        .values()
                        .find_map(|win| win.strip.get(tab).map(|tab| tab.zoom));
                    if zoom["zoom"] != 1.5
                        || applied != Some(1.5)
                        || zoom["name"] != "Velocity self-test runtime"
                    {
                        return Poll::Fail(format!(
                            "tabs.setZoom/getZoom answered {zoom}, the tab's zoom is {applied:?}"
                        ));
                    }
                    // Back to 100 %, for the steps after this one.
                    let core = &mut app.core;
                    if let Some(win) = app
                        .windows
                        .values_mut()
                        .find(|win| win.strip.get(tab).is_some())
                    {
                        win.set_tab_zoom(core, tab, 1.0);
                    }
                    check
                        .notes
                        .push("tabs.setZoom changed the page's zoom, getZoom told it".into());
                    let told: Value = seen["seen"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if told["page"].as_u64().unwrap_or(0) < 1 || told["type"] != "xmlhttprequest" {
                        return Poll::Fail(format!(
                            "chrome.webRequest.onBeforeRequest did not see the page: {told}"
                        ));
                    }
                    if told["before"].as_u64().unwrap_or(0) < 1
                        || told["after"].as_u64().unwrap_or(0) < 1
                        || told["got"].as_u64().unwrap_or(0) < 1
                    {
                        return Poll::Fail(format!(
                            "webRequest.onBeforeSendHeaders/onSendHeaders did not see the page: {told}"
                        ));
                    }
                    check.notes.push(
                        "webRequest.onBeforeRequest, onBeforeSendHeaders, onSendHeaders and onHeadersReceived saw its page's request"
                            .into(),
                    );
                    let window: Value = seen["window"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if window["type"] != "popup" || window["tabs"] != 1 {
                        return Poll::Fail(format!("chrome.windows.create answered {window}"));
                    }
                    if app.extension_windows.open_windows().is_empty() {
                        return Poll::Fail("the extension's window was not opened".into());
                    }
                    check
                        .notes
                        .push("it opened a window of its own with one tab".into());
                    let answer: Value = seen["answer"]
                        .as_str()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if answer["stored"] != 7 || answer["tab"] != tab {
                        return Poll::Fail(format!("the background answered {answer} (tab {tab})"));
                    }
                    check
                        .notes
                        .push(format!("the background kept and answered {answer}"));
                    let core = &mut app.core;
                    let Some(win) = app
                        .windows
                        .values_mut()
                        .find(|win| win.strip.get(tab).is_some())
                    else {
                        return Poll::Fail("no window".into());
                    };
                    // Its button shows the badge it set in this tab.
                    let bar = win.toolbar_extensions(core);
                    let button = bar["items"]
                        .as_array()
                        .and_then(|items| items.iter().find(|item| item["id"] == id.as_str()))
                        .cloned()
                        .unwrap_or_default();
                    if button["badge"] != "7" || button["popup"] != true {
                        return Poll::Fail(format!("its toolbar button is {button}"));
                    }
                    check.notes.push("its button shows the badge it set".into());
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
                Some(seen) if seen.get("error").is_some() => {
                    return Poll::Fail(format!("the content script's message failed: {seen}"));
                }
                Some(seen) if waited(check, 20_000) => {
                    return Poll::Fail(format!("the content script did not hear back: {seen}"));
                }
                _ => {
                    let view = app.windows.values().find_map(|win| win.view(tab));
                    let eval = view.map(|view| {
                        move |done: Box<dyn Fn(String) + Send>| {
                            view.eval_with_result(HOST_PROBE, done)
                        }
                    });
                    ask(check, eval.as_ref().map(|eval| eval as &dyn Fn(_)));
                }
            }
            Poll::Pending
        }
        // The window asked for the active tab.
        2 => {
            let popup = seen
                .as_ref()
                .and_then(|seen| seen["popup"].as_str().map(str::to_string));
            let clicked = seen
                .as_ref()
                .and_then(|seen| seen["click"].as_str().map(str::to_string));
            match popup.filter(|_| clicked.is_some()) {
                Some(popup) => {
                    let clicked: Value = clicked
                        .as_deref()
                        .and_then(|text| serde_json::from_str(text).ok())
                        .unwrap_or_default();
                    if clicked["clicked"]["id"] != "selftest-entry" {
                        return Poll::Fail(format!(
                            "the extension heard {clicked} of the menu click"
                        ));
                    }
                    if !popup.contains("/host-page") {
                        return Poll::Fail(format!("the window was given the tabs {popup}"));
                    }
                    check
                        .notes
                        .push(format!("its window found the active tab {popup}"));
                    let core = &mut app.core;
                    if let Some(win) = app
                        .windows
                        .values_mut()
                        .find(|win| win.strip.get(tab).is_some())
                    {
                        win.close_extension_popup("self-test", false);
                        let _ = core;
                    }
                    let id = id.clone();
                    let slot = check.report.clone();
                    app.core.db_then(
                        move |conn| {
                            Ok(store::set_enabled(conn, &id, false).map_err(|err| err.to_string()))
                        },
                        move |app, _| sync(app, slot),
                    );
                    check.phase = 3;
                }
                None if waited(check, 20_000) => {
                    return Poll::Fail(format!("the extension's window did not answer: {seen:?}"));
                }
                None => {
                    let win = app
                        .windows
                        .values()
                        .find(|win| win.strip.get(tab).is_some());
                    let view = win.and_then(|win| win.extension_popup_view());
                    let eval = view.map(|view| {
                        move |done: Box<dyn Fn(String) + Send>| {
                            view.eval_with_result(HOST_PROBE, done);
                        }
                    });
                    ask(check, eval.as_ref().map(|eval| eval as &dyn Fn(_)));
                }
            }
            Poll::Pending
        }
        // Turned off: it runs no more.
        _ => {
            let Some(report) = report else {
                return Poll::Pending;
            };
            let running = report.ok().is_some_and(|report| {
                report
                    .present
                    .iter()
                    .any(|(present, running)| *present == id && *running)
            });
            if running {
                return Poll::Fail("the extension still runs once turned off".into());
            }
            if !app.extension_windows.open_windows().is_empty() {
                return Poll::Fail(
                    "a window of the extension stayed open once it was turned off".into(),
                );
            }
            Poll::Pass(format!(
                "its background started; {}; turned off, it runs no more, and its window closed",
                check.notes.join("; ")
            ))
        }
    }
}

/// What the host asks the page: what the extension's parts left on it.
const SWITCH_PROBE: &str = "JSON.stringify(Object.fromEntries([...document.documentElement.attributes].filter((a) => a.name.startsWith('data-switch-')).map((a) => [a.name.slice(12), a.value])))";

/// A page that asks where the device is (`navigator.geolocation`) is told
/// the truth about the system's location service: a position within the
/// globe's range, or - where the user turned location off in Windows, or the
/// system has no service - the error that says so, never a made-up position.
/// The site is allowed first (the browser's own prompt is not what this
/// checks). Only the engine that answers for itself (Servo): the others have
/// their own.
fn step_geolocation(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("the engine answers geolocation itself".into());
    }
    let Some(tab) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let page = test.server.url("/find-page");
    let site = crate::navigation::origin_of(&page).unwrap_or_default();
    if first {
        app.core.remember_permission(&site, "geolocation", true);
        let core = &mut app.core;
        if let Some(win) = app
            .windows
            .values_mut()
            .find(|win| win.strip.get(tab).is_some())
        {
            win.activate_tab(core, tab);
            win.navigate_display(core, tab, &page, true, false);
        }
        test.geolocation = Some(SwitchCheck::default());
        return Poll::Pending;
    }
    let Some(check) = test.geolocation.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
    let view = app.windows.values().find_map(|win| win.view(tab));
    let loaded = app.windows.values().any(|win| {
        win.strip
            .get(tab)
            .is_some_and(|tab| !tab.loading && tab.url.contains("/find-page"))
    });
    let forget = |app: &mut App| app.core.forget_permission(&site, Some("geolocation"));
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    let eval = |check: &mut SwitchCheck, script: &'static str| {
        if check
            .asked
            .is_some_and(|asked| asked.elapsed() < Duration::from_millis(300))
        {
            return;
        }
        if let Some(view) = &view {
            let slot = check.answer.clone();
            view.eval_with_result(
                script,
                Box::new(move |answer| {
                    if let Ok(mut slot) = slot.lock() {
                        *slot = Some(answer);
                    }
                }),
            );
            check.asked = Some(Instant::now());
        }
    };
    test.progress = Some(format!(
        "phase {}, loaded {loaded}, answer {answer:?}",
        check.phase
    ));
    match check.phase {
        0 => {
            if loaded {
                eval(
                    check,
                    "navigator.geolocation.getCurrentPosition((p) => { window.__geo = { lat: p.coords.latitude, lon: p.coords.longitude, accuracy: p.coords.accuracy }; }, (e) => { window.__geo = { error: e.code }; }, { timeout: 25000 }); 'asked'",
                );
                if answer.is_some() {
                    check.phase = 1;
                    check.asked = None;
                }
            }
            Poll::Pending
        }
        _ => {
            let told = answer
                .as_deref()
                .and_then(|answer| serde_json::from_str::<Value>(answer).ok())
                .and_then(|value| value.as_str().map(str::to_string))
                .and_then(|text| serde_json::from_str::<Value>(&text).ok())
                .filter(|value| !value.is_null());
            let Some(told) = told else {
                eval(check, "JSON.stringify(window.__geo || null)");
                return Poll::Pending;
            };
            forget(app);
            // The position itself is the user's: it is not written down.
            if let (Some(lat), Some(lon), Some(accuracy)) = (
                told["lat"].as_f64(),
                told["lon"].as_f64(),
                told["accuracy"].as_f64(),
            ) {
                return if (-90.0..=90.0).contains(&lat)
                    && (-180.0..=180.0).contains(&lon)
                    && accuracy >= 0.0
                {
                    Poll::Pass("the page was given the system's position (not logged)".into())
                } else {
                    Poll::Fail("the position the page was given is out of range".into())
                };
            }
            match told["error"].as_u64() {
                Some(1) => Poll::Pass(
                    "the page was told the permission was denied (location is off in the system)"
                        .into(),
                ),
                Some(2) => Poll::Pass(
                    "the page was told the position is unavailable (no location service answered)"
                        .into(),
                ),
                other => Poll::Fail(format!("the page was told {other:?} ({told})")),
            }
        }
    }
}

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
    if !cfg!(windows) && !crate::extensions::runtime::shared::installed() {
        return Poll::Skip("extensions run in WebView2 only".into());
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
                    if waited(check, 15_000) {
                        return Poll::Fail("the extension's window did not say what it did".into());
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
                }
                _ => ask_page(app, check),
            }
            Poll::Pending
        }
        // Loaded again: the switch is still on. A page that still carries
        // what reached it before is the document before the reload, not
        // yet replaced: it is asked again.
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
    if !webview2() {
        return Poll::Skip("the engine's virtual authenticator is WebView2's".into());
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
struct TabMoveCheck {
    phase: u8,
    tab: TabId,
    home: tao::window::WindowId,
    view: crate::webview::events::ViewId,
    /// The last answer of the page, with the view that gave it.
    loaded_at: Arc<std::sync::Mutex<Option<(crate::webview::events::ViewId, String)>>>,
    first_answer: String,
    since: Instant,
}

/// A tab moves to a new window and back - as when it is dragged out of its
/// window and then onto the first window's tabs - as it is: the same view
/// (the page is not loaded again, and still answers), the new window made
/// for it and, emptied, closed again.
fn step_tab_move(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use super::state::{AppAction, TabDestination};
    // Does the engine give the tab's view to the other window, or load
    // its page again there?
    let moves_views = crate::webview::engine::Engine::current()
        .capabilities()
        .move_views;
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
    // What a time-out reports: where the step was waiting.
    if let Some(check) = test.tab_move.as_ref() {
        let tab = app.windows.iter().find_map(|(id, win)| {
            win.strip.get(check.tab).map(|tab| {
                (
                    *id == check.home,
                    tab.loading,
                    win.view(check.tab).map(|view| view.id),
                )
            })
        });
        test.progress = Some(format!(
            "phase {}; the tab (in its first window, loading, view): {tab:?}; {} window(s); {hits} request(s) for the page",
            check.phase,
            app.windows.len(),
        ));
    }
    let Some(check) = test.tab_move.as_mut() else {
        return Poll::Fail("the step was not started".into());
    };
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
    // An answer is the tab's view's of now: one a view the tab has left
    // gave late (asked before the move) says nothing of the page now.
    let current_view = place.and_then(|(_, _, view, _)| view);
    let answer = check
        .loaded_at
        .lock()
        .ok()
        .and_then(|mut slot| slot.take())
        .filter(|(view, _)| Some(*view) == current_view)
        .map(|(_, answer)| answer);
    let ask = |app: &App, check: &TabMoveCheck| {
        let view = app.windows.values().find_map(|win| win.view(check.tab));
        if let Some(view) = view {
            let slot = check.loaded_at.clone();
            let id = view.id;
            view.eval_with_result("String(window.__loadedAt)", move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some((id, answer));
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
                    app.core.queue(AppAction::MoveTab {
                        from: check.home,
                        tab: check.tab,
                        to: TabDestination::NewWindow { at: None },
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
            if count != 1 || app.windows.len() < 2 {
                return Poll::Fail(format!(
                    "moved to a new window, the window has {count} tab(s), the browser {} window(s)",
                    app.windows.len()
                ));
            }
            if moves_views && view != Some(check.view) {
                return Poll::Fail(format!(
                    "moved to a new window, the tab has view {view:?} (was {})",
                    check.view
                ));
            }
            if !moves_views && (view.is_none() || view == Some(check.view)) {
                // A view of the new window's own, once there is one.
                if view == Some(check.view) {
                    return Poll::Fail("the moved tab kept a view of its first window".into());
                }
                return Poll::Pending;
            }
            match answer {
                Some(answer) => {
                    if moves_views && (answer != check.first_answer || hits != 1) {
                        return Poll::Fail(format!(
                            "the page was loaded again: it says {answer} (was {}), {hits} request(s) for it",
                            check.first_answer
                        ));
                    }
                    if !moves_views {
                        // Loaded again, in the new window's view: once its
                        // page has said when it loaded.
                        if answer.trim_matches('"').parse::<f64>().is_err() {
                            ask(app, check);
                            return Poll::Pending;
                        }
                        if answer == check.first_answer || hits != 2 {
                            return Poll::Fail(format!(
                                "in the new window the page says {answer} (was {}), {hits} request(s) for it",
                                check.first_answer
                            ));
                        }
                        check.first_answer = answer;
                        if let Some(view) = view {
                            check.view = view;
                        }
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
            if moves_views && view != Some(check.view) {
                return Poll::Fail(format!(
                    "back home, the tab has view {view:?}, not {}",
                    check.view
                ));
            }
            if !moves_views && (view.is_none() || view == Some(check.view)) {
                if view == Some(check.view) {
                    return Poll::Fail("back home, the tab kept the new window's view".into());
                }
                return Poll::Pending;
            }
            // Loaded once, or - by an engine that cannot move a view - once
            // in each window.
            let loads = if moves_views { 1 } else { 3 };
            match answer {
                Some(answer) if moves_views && answer == check.first_answer && hits == loads => {
                    check.phase = 3;
                    check.since = Instant::now();
                    Poll::Pending
                }
                Some(answer)
                    if !moves_views && answer.trim_matches('"').parse::<f64>().is_err() =>
                {
                    ask(app, check);
                    Poll::Pending
                }
                Some(answer) if !moves_views && answer != check.first_answer && hits == loads => {
                    if let Some(view) = view {
                        check.view = view;
                    }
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
            if !moves_views {
                return Poll::Pass(
                    "moved to a new window and back onto the first window's tabs; this engine cannot give a view to another window, so the page was loaded again in each and answered there; the window made for it closed when it was emptied, and no other tab of the first window was left shown under it".into(),
                );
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
const WINDOWS_PROBE: &str = "document.documentElement.getAttribute('data-velocity-windows')";

/// Progress of `step_extension_windows`.
#[derive(Default)]
struct WindowsCheck {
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
        return Poll::Skip("extensions run in WebView2 only".into());
    }
    if !app.core.extensions_allowed {
        return Poll::Skip("the engine of this run runs no extensions".into());
    }
    // What this step checks is WebView2's: the windows Velocity gives an
    // extension the engine runs itself, through its bridge page. Where the
    // browser runs extensions itself (Servo), chrome.windows is the
    // runtime's, and opening windows is not done yet there
    // (docs/SERVO-EXTENSIONS.md).
    if !crate::webview::engine::Engine::current()
        .capabilities()
        .chrome_extensions
    {
        return Poll::Skip(
            "this step drives WebView2's bridge for windows; on Servo the browser's own runtime opens them, checked by extension_runs_on_the_browsers_runtime (docs/SERVO-EXTENSIONS.md)"
                .into(),
        );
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
            let bridges = app.extension_windows.bridges();
            if !bridges.contains(&(id.clone(), true)) {
                return Poll::Pending;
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

/// What the engine has of the extension window's settings, against what the
/// browser gives it: white behind a page that paints no background and no
/// drag regions of the window declared by its page. Its forms (filled and
/// saved as the user chose) are kept in `forms` for
/// `step_extension_window_forms`.
#[cfg(windows)]
fn extension_window_settings(
    win: &BrowserWindow,
    forms: &mut Option<(bool, bool)>,
) -> Result<String, String> {
    let Some(seen) = win
        .extension_popup_view()
        .and_then(|view| view.engine_settings())
    else {
        return Err("the engine did not say how the extension's window is set up".into());
    };
    *forms = Some((seen.general_autofill, seen.password_autosave));
    let wanted = (crate::webview::host::EXTENSION_BACKGROUND, false);
    if (seen.background, seen.drag_regions) != wanted {
        return Err(format!(
            "the engine has the extension's window set up as {seen:?}, expected background {:?} and no drag regions",
            wanted.0
        ));
    }
    Ok("the engine has white behind its page and no drag regions of the window for it".into())
}

#[cfg(not(windows))]
fn extension_window_settings(
    _win: &BrowserWindow,
    _forms: &mut Option<(bool, bool)>,
) -> Result<String, String> {
    Err("extension windows are WebView2's".into())
}

/// The extension's window opened by `step_extension` fills forms and saves
/// passwords as the user chose.
fn step_extension_window_forms(test: &mut SelfTest, app: &mut App, _first: bool) -> Poll {
    if crate::webview::engine::Engine::current() == crate::webview::engine::Engine::Servo {
        return Poll::Skip(
            "not done on Servo: Servo fills no forms and saves no passwords of its own, and the browser's own form filling is offered in a tab's bar, which an extension's window has not (docs/SERVO-PARITY.md)".into(),
        );
    }
    let Some((general_autofill, password_autosave)) = test.extension_window_forms else {
        return Poll::Skip(
            "the extension's window was not opened in this run (extension_installed_and_kept_to_websites)".into(),
        );
    };
    let settings = &app.core.settings;
    let wanted = (settings.general_autofill, settings.password_autosave);
    if (general_autofill, password_autosave) != wanted {
        return Poll::Fail(format!(
            "the engine has form filling {general_autofill} and password saving {password_autosave} in the extension's window, expected {} and {}",
            wanted.0, wanted.1
        ));
    }
    Poll::Pass(format!(
        "the engine has form filling {} and password saving {} in the extension's window, as chosen",
        if general_autofill { "on" } else { "off" },
        if password_autosave { "on" } else { "off" }
    ))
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
  const bridge = await import("../js/lib/bridge.js");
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
    // Pages the ordinary tabs of earlier steps have visited already: the
    // step about the private window counts on "/page2" not being in the
    // history.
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
            let set_up = match extension_window_settings(win, &mut test.extension_window_forms) {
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
            Poll::Pass(if crate::extensions::runtime::shared::installed() {
                "the extensions page sent a package to the host in pieces, was told what it asks for, and installed it; the browser runs extensions itself here, and what they do is checked by extension_runs_on_the_browsers_runtime; the extension was removed again".into()
            } else if cfg!(windows) {
                "the extensions page sent a package to the host in pieces, was told what it asks for, and installed it; the engine was started without extensions (none was installed before, and --allow-extensions was not given), so the page said a restart is needed; the extension was removed again".into()
            } else {
                "the extensions page sent a package to the host in pieces, was told what it asks for, and installed it; extensions are run by WebView2 only, so the page said it does not run here; the extension was removed again".into()
            })
        }
    }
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

/// The find bar finds with the engine's own find: the number of matches
/// and which one is selected come back, and "next" moves on.
fn step_find(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if development_shell() {
        return Poll::Skip("the development shell's find counts nothing".into());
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

/// A one-page PDF (200 x 300 points) with a black square on it, and two
/// lines of text with a needle in each.
fn square_pdf() -> Vec<u8> {
    let content = "0 0 0 rg 50 50 100 100 re f \
                   BT /F1 12 Tf 20 250 Td (A needle here) Tj 0 -20 Td (and a needle there) Tj ET";
    let objects = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents 4 0 R \
         /Resources << /Font << /F1 5 0 R >> >> >>"
            .to_string(),
        format!(
            "<< /Length {} >>\nstream\n{content}\nendstream",
            content.len()
        ),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut pdf = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::new();
    for (index, object) in objects.iter().enumerate() {
        offsets.push(pdf.len());
        pdf.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", index + 1).as_bytes());
    }
    let xref = pdf.len();
    pdf.extend_from_slice(
        format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes(),
    );
    for offset in offsets {
        pdf.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
    }
    pdf.extend_from_slice(
        format!(
            "trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n",
            objects.len() + 1
        )
        .as_bytes(),
    );
    pdf
}

/// What the PDF viewer shows of its first page: the picture's size, once
/// drawn and loaded.
const PDF_PROBE: &str = "(() => { const img = document.images[0]; \
    return img && img.complete ? img.naturalWidth + 'x' + img.naturalHeight : ''; })()";

/// A PDF the tab goes to is shown in it, not saved. WebView2 has a viewer
/// of its own; on Servo the browser's (drawn in Rust) shows it.
fn step_pdf(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("this engine shows PDFs with a viewer of its own".into());
    }
    let url = test.server.url("/shown-in-its-tab.pdf");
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
        test.pdf_asked = None;
        if let Ok(mut slot) = test.pdf_answer.lock() {
            *slot = None;
        }
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let shown = win.strip.get(id).is_some_and(|tab| {
        tab.url.starts_with("https://velocity-pdf.localhost/")
            && tab.title == "shown-in-its-tab.pdf"
            && !tab.loading
    });
    if !shown {
        return Poll::Pending;
    }
    let answer = test.pdf_answer.lock().ok().and_then(|mut slot| slot.take());
    match answer.as_deref().map(|answer| answer.trim_matches('"')) {
        // Drawn at 2 pixels a point.
        Some("400x600") => {
            let saved = core
                .db
                .call(|conn| crate::downloads::list(conn, "shown-in-its-tab", 5, 0, false))
                .unwrap_or_default();
            return if saved.is_empty() {
                Poll::Pass(
                    "the PDF opened in its tab, its page drawn (400 x 600 pixels), not saved"
                        .into(),
                )
            } else {
                Poll::Fail("the PDF was shown, and saved as a download too".into())
            };
        }
        Some(other) if !other.is_empty() => {
            return Poll::Fail(format!("the page's picture is {other}, not 400x600"))
        }
        _ => {}
    }
    if test
        .pdf_asked
        .is_none_or(|asked| asked.elapsed() > Duration::from_millis(300))
    {
        if let Some(view) = win.view(id) {
            let slot = test.pdf_answer.clone();
            view.eval_with_result(PDF_PROBE, move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(answer);
                }
            });
            test.pdf_asked = Some(Instant::now());
        }
    }
    Poll::Pending
}

/// The text of a PDF in its tab is the browser's find's to count and show,
/// and selected where it is: the viewer lays it over the page's picture.
/// Runs on the PDF `pdf_is_shown_in_its_tab` left in the tab.
fn step_pdf_text(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("this engine shows PDFs with a viewer of its own".into());
    }
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    let shown = win.strip.get(id).is_some_and(|tab| {
        tab.url.starts_with("https://velocity-pdf.localhost/")
            && tab.title == "shown-in-its-tab.pdf"
    });
    if !shown {
        return Poll::Fail("the PDF is not in the tab (pdf_is_shown_in_its_tab)".into());
    }
    if first {
        test.find_phase = 0;
        test.pdf_asked = None;
        if let Ok(mut slot) = test.pdf_answer.lock() {
            *slot = None;
        }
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
        1 if win.find.counted && win.find.matches == 2 && win.find.active > 0 => {
            test.find_phase = 2;
            Poll::Pending
        }
        1 if win.find.counted && win.find.matches != 2 => {
            win.close_find();
            Poll::Fail(format!("{} matches of \"needle\", not 2", win.find.matches))
        }
        2 => {
            let answer = test.pdf_answer.lock().ok().and_then(|mut slot| slot.take());
            if let Some(answer) = answer {
                win.close_find();
                let selected = answer.trim_matches('"');
                return if selected.eq_ignore_ascii_case("needle") {
                    Poll::Pass("2 matches in the PDF's text, the active one selected".into())
                } else {
                    Poll::Fail(format!("the selection is {selected:?}, not the match"))
                };
            }
            if test.pdf_asked.is_none() {
                if let Some(view) = win.view(id) {
                    let slot = test.pdf_answer.clone();
                    view.eval_with_result("String(window.getSelection())", move |answer| {
                        if let Ok(mut slot) = slot.lock() {
                            *slot = Some(answer);
                        }
                    });
                    test.pdf_asked = Some(Instant::now());
                }
            }
            Poll::Pending
        }
        _ => Poll::Pending,
    }
}

/// The PDF viewer's save button hands the document to the browser's
/// downloads: the same bytes are saved, and the viewer stays in the tab.
/// Runs on the PDF `pdf_is_shown_in_its_tab` left in the tab.
fn step_pdf_save(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("this engine shows PDFs with a viewer of its own".into());
    }
    let Some(id) = test.first_tab else {
        return Poll::Fail("no tab".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    let on_viewer = |win: &BrowserWindow| {
        win.strip.get(id).is_some_and(|tab| {
            tab.url.starts_with("https://velocity-pdf.localhost/")
                && tab.title == "shown-in-its-tab.pdf"
        })
    };
    if !on_viewer(win) {
        return Poll::Fail("the PDF's viewer is not in the tab".into());
    }
    let dir = test.download_dir.clone();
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
        let Some(view) = win.view(id) else {
            return Poll::Fail("no view".into());
        };
        view.eval("document.getElementById('save').click()");
        return Poll::Pending;
    }
    let rows = core
        .db
        .call(|conn| crate::downloads::list(conn, "shown-in-its-tab", 5, 0, false))
        .unwrap_or_default();
    let Some(row) = rows.first() else {
        return Poll::Pending;
    };
    match row.state {
        crate::downloads::DownloadState::Completed
            if !PathBuf::from(&row.path).starts_with(&dir) =>
        {
            Poll::Fail(format!("saved outside the download folder: {}", row.path))
        }
        crate::downloads::DownloadState::Completed => match std::fs::read(&row.path) {
            Ok(bytes) if bytes == square_pdf() => Poll::Pass(format!(
                "saved as {} ({} bytes, the document's own), the viewer still shown",
                PathBuf::from(&row.path)
                    .file_name()
                    .map(|name| name.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                bytes.len()
            )),
            Ok(bytes) => Poll::Fail(format!("saved {} bytes, not the document's", bytes.len())),
            Err(err) => Poll::Fail(format!("cannot read the saved file: {err}")),
        },
        crate::downloads::DownloadState::InProgress | crate::downloads::DownloadState::Paused => {
            Poll::Pending
        }
        other => Poll::Fail(format!("the save ended as {other:?}: {:?}", row.error)),
    }
}

/// A site's notification goes to Windows, as WebView2's do: the toast is
/// handed over and turns up in the notification centre, and is taken out
/// of it again.
fn step_site_toast(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    #[cfg(not(windows))]
    {
        let _ = (test, app, first);
        Poll::Skip("toasts are Windows'".into())
    }
    #[cfg(windows)]
    {
        use super::site_toast;
        if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
            return Poll::Skip("this engine shows sites' notifications itself".into());
        }
        if first {
            let Some(win) =
                main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get(&id))
            else {
                return Poll::Fail("no window".into());
            };
            test.toast_tag = win.show_site_notification(
                &app.core,
                test.first_tab,
                "selftest.example",
                "Velocity self-test",
                "A site's notification, shown by Windows",
            );
            if test.toast_tag.is_none() {
                return Poll::Fail("Windows refused the toast (see the log)".into());
            }
            return Poll::Pending;
        }
        let Some(tag) = test.toast_tag.clone() else {
            return Poll::Fail("no toast".into());
        };
        match site_toast::delivered(&tag) {
            Ok(true) => match site_toast::remove(&tag) {
                Ok(()) => Poll::Pass("shown in the notification centre and taken out".into()),
                Err(err) => Poll::Fail(err),
            },
            Ok(false) => Poll::Pending,
            Err(err) => Poll::Fail(err),
        }
    }
}

/// The engine's media: a page decodes a tone and renders it with Web Audio,
/// and an `<audio>` element opens it. On Servo this is GStreamer's work.
fn step_media(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if development_shell() {
        return Poll::Skip("the development shell plays what the machine's own plugins can".into());
    }
    let url = test.server.url("/media-page");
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
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let Some(said) = win
        .strip
        .get(id)
        .filter(|tab| tab.url == url)
        .and_then(|tab| tab.title.strip_prefix(MEDIA_PAGE_TITLE))
        .map(str::to_string)
    else {
        return Poll::Pending;
    };
    media_verdict(&said)
}

/// A page's own full screen (a video's button): a click on the page asks
/// for it, the window goes full screen with it, and when the browser leaves
/// it (Escape), the page is told and leaves it too.
fn step_page_fullscreen(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("checked on Servo, whose full screen the browser wires itself".into());
    }
    let url = test.server.url("/fullscreen-page");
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
        test.upload_clicks = 0;
        test.upload_clicked = None;
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let Some(title) = win
        .strip
        .get(id)
        .filter(|tab| !tab.loading && tab.url == url)
        .map(|tab| tab.title.clone())
    else {
        return Poll::Pending;
    };
    let window_full = win.window.fullscreen().is_some();
    test.progress = Some(format!(
        "phase {}; clicks sent: {}; title: {title:?}; window full screen: {window_full}",
        test.find_phase, test.upload_clicks
    ));
    match test.find_phase {
        0 if title.starts_with("Velocity Fullscreen: refused") => Poll::Fail(title),
        0 if win.page_fullscreen && window_full && title == "Velocity Fullscreen: in" => {
            // Escape, as the browser handles it.
            win.set_page_fullscreen(false);
            test.find_phase = 1;
            Poll::Pending
        }
        0 => {
            if title.ends_with(PAINTED)
                && test
                    .upload_clicked
                    .is_none_or(|at| at.elapsed() > CLICK_PATIENCE)
            {
                let page_height = (win.logical_size().1 - win.chrome_height()).max(100.0);
                let clicked = win
                    .view(id)
                    .is_some_and(|view| view.synthetic_left_click(80.0, page_height * 0.2));
                if !clicked {
                    return Poll::Fail("the click could not be sent".into());
                }
                test.upload_clicks += 1;
                test.upload_clicked = Some(Instant::now());
            }
            Poll::Pending
        }
        1 if title == "Velocity Fullscreen: out" && !window_full && !win.page_fullscreen => {
            Poll::Pass(format!(
                "a click took the page and the window full screen ({} click(s)); Escape took both out",
                test.upload_clicks
            ))
        }
        _ => Poll::Pending,
    }
}

/// A tab whose page plays sound says so (its sound icon), from the
/// engine: on Servo, the page's media session playing.
fn step_playing(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if development_shell() {
        return Poll::Skip("the development shell plays what the machine's own plugins can".into());
    }
    let url = test.server.url("/playing-page");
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
        if let Some(tab) = win.strip.get_mut(id) {
            tab.audible = false;
        }
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let Some(tab) = win.strip.get(id).filter(|tab| tab.url == url) else {
        return Poll::Pending;
    };
    if tab.audible {
        Poll::Pass("the tab said it plays".into())
    } else {
        Poll::Pending
    }
}

/// What the media page's title says, judged: a second of tone decoded, a
/// sound rendered from it, and the element's length a second too.
fn media_verdict(said: &str) -> Poll {
    let number = |label: &str| -> Option<f64> {
        let rest = said.split(label).nth(1)?;
        rest.trim_start()
            .split(|c: char| !(c.is_ascii_digit() || c == '.'))
            .next()?
            .parse()
            .ok()
    };
    match (number("decoded"), number("peak"), number("element")) {
        (Some(decoded), Some(peak), Some(element))
            if (0.9..=1.1).contains(&decoded) && peak > 0.2 && (0.9..=1.1).contains(&element) =>
        {
            Poll::Pass(format!("a second of tone: {said}"))
        }
        _ => Poll::Fail(said.to_string()),
    }
}

/// The browser's own password keeping, through the engine: a sign-in form
/// sent is offered to be saved, saved, and on the next visit the account is
/// offered and put into the form.
fn step_password(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    const USER: &str = "anna";
    const PASSWORD: &str = "Velocity-s3cret";
    let url = test.server.url("/login-page");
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
        test.password_phase = 0;
        if let Ok(mut slot) = test.password_answer.lock() {
            *slot = None;
        }
        if !core.settings.password_offer_save || !core.settings.password_autofill {
            return Poll::Fail("saving or filling passwords is off in the settings".into());
        }
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let shown = |win: &crate::browser::window::BrowserWindow, title: &str| {
        win.strip
            .get(id)
            .is_some_and(|tab| !tab.loading && tab.url == url && tab.title == title)
    };
    // The bar of the tab whose tag starts so, and its actions.
    let bar = |win: &crate::browser::window::BrowserWindow, tag: &str| {
        win.infobars
            .iter()
            .find(|bar| bar.tab == Some(id) && bar.tag.starts_with(tag))
            .map(|bar| (bar.id, bar.tag.clone(), bar.actions.clone()))
    };
    let slot = test.password_answer.clone();
    let answer = move |text: String| {
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(text);
        }
    };
    let answered = test.password_answer.lock().ok().and_then(|mut a| a.take());
    test.progress = Some(format!("phase {}", test.password_phase));
    match test.password_phase {
        0 if shown(win, LOGIN_TITLE) => {
            let Some(view) = win.active_view() else {
                return Poll::Pending;
            };
            view.eval(&format!(
                "document.getElementById('u').value = {USER:?};                  document.getElementById('p').value = {PASSWORD:?};                  document.getElementById('go').click();"
            ));
            test.password_phase = 1;
            Poll::Pending
        }
        1 => {
            // As the user's click on the bar's "save".
            let Some((bar_id, tag, _)) = bar(win, "password-save:") else {
                return Poll::Pending;
            };
            win.remove_infobar(bar_id);
            win.password_bar_action(core, &tag, "save");
            win.navigate_display(core, id, &url, true, false);
            test.password_phase = 2;
            Poll::Pending
        }
        2 if shown(win, LOGIN_TITLE) => {
            let Some((bar_id, tag, actions)) = bar(win, "password-fill:") else {
                return Poll::Pending;
            };
            let Some(fill) = actions.iter().find(|action| action.id.starts_with("fill:")) else {
                return Poll::Fail(format!(
                    "the account was offered without a way to fill it: {tag}"
                ));
            };
            win.remove_infobar(bar_id);
            win.password_bar_action(core, &tag, &fill.id);
            test.password_phase = 3;
            Poll::Pending
        }
        3 => {
            if let Some(view) = win.active_view() {
                view.eval_with_result(
                    "document.getElementById('u').value + '|' + document.getElementById('p').value",
                    answer,
                );
            }
            test.password_phase = 4;
            Poll::Pending
        }
        4 => {
            let Some(text) = answered else {
                return Poll::Pending;
            };
            let filled = serde_json::from_str::<String>(&text).unwrap_or(text);
            if filled == format!("{USER}|{PASSWORD}") {
                Poll::Pass(
                    "a sent sign-in was offered to be saved and saved; on the next visit the \
                     account was offered and filled in"
                        .into(),
                )
            } else if filled == "|" {
                // Not filled yet (the password is read from the store first).
                test.password_phase = 3;
                Poll::Pending
            } else {
                Poll::Fail(format!("the form holds {filled:?} after filling"))
            }
        }
        _ => Poll::Pending,
    }
}

/// The browser's own form filling (Servo, which has none): a contact form
/// sent is offered to be kept, kept sealed, and on the next visit offered
/// and filled in - but never its card field.
fn step_autofill(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("this engine fills forms itself".into());
    }
    const SENT: [(&str, &str); 4] = [
        ("name", "Anna Petrova"),
        ("email", "anna@example.com"),
        ("phone", "+371 2000 0000"),
        ("city", "Riga"),
    ];
    let url = test.server.url("/form-page");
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
        test.password_phase = 0;
        if let Ok(mut slot) = test.password_answer.lock() {
            *slot = None;
        }
        if !core.settings.general_autofill {
            return Poll::Fail("form filling is off in the settings".into());
        }
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let shown = |win: &crate::browser::window::BrowserWindow| {
        win.strip
            .get(id)
            .is_some_and(|tab| !tab.loading && tab.url == url && tab.title == FORM_TITLE)
    };
    let bar = |win: &crate::browser::window::BrowserWindow, tag: &str| {
        win.infobars
            .iter()
            .find(|bar| bar.tab == Some(id) && bar.tag.starts_with(tag))
            .map(|bar| (bar.id, bar.tag.clone(), bar.actions.clone()))
    };
    let slot = test.password_answer.clone();
    let answer = move |text: String| {
        if let Ok(mut slot) = slot.lock() {
            *slot = Some(text);
        }
    };
    let answered = test.password_answer.lock().ok().and_then(|mut a| a.take());
    test.progress = Some(format!("phase {}", test.password_phase));
    match test.password_phase {
        0 if shown(win) => {
            let Some(view) = win.active_view() else {
                return Poll::Pending;
            };
            let mut script = String::new();
            for (field, value) in SENT {
                script.push_str(&format!(
                    "document.getElementById({field:?}).value = {value:?};"
                ));
            }
            script.push_str(
                "document.getElementById('card').value = '4111111111111111';\
                 document.getElementById('go').click();",
            );
            view.eval(&script);
            test.password_phase = 1;
            Poll::Pending
        }
        1 => {
            let Some((bar_id, tag, _)) = bar(win, "autofill-save:") else {
                return Poll::Pending;
            };
            win.remove_infobar(bar_id);
            win.autofill_bar_action(core, &tag, "save");
            let path = crate::autofill::Store::path(core.profile_paths.dir());
            let sealed = std::fs::read(&path).unwrap_or_default();
            if sealed.is_empty() {
                return Poll::Fail(format!("nothing was written to {}", path.display()));
            }
            if String::from_utf8_lossy(&sealed).contains("anna@example.com") {
                return Poll::Fail("the kept form data lies in its file unsealed".into());
            }
            let kept = core
                .autofill
                .as_ref()
                .map(|store| store.entries.clone())
                .unwrap_or_default();
            if kept
                .iter()
                .any(|entry| entry.values.values().any(|value| value.contains("4111")))
            {
                return Poll::Fail("the card number was kept".into());
            }
            win.navigate_display(core, id, &url, true, false);
            test.password_phase = 2;
            Poll::Pending
        }
        2 if shown(win) => {
            let Some((bar_id, tag, actions)) = bar(win, "autofill-fill:") else {
                return Poll::Pending;
            };
            let Some(fill) = actions.iter().find(|action| action.id.starts_with("fill:")) else {
                return Poll::Fail(format!(
                    "the entry was offered without a way to fill it: {tag}"
                ));
            };
            win.remove_infobar(bar_id);
            win.autofill_bar_action(core, &tag, &fill.id);
            test.password_phase = 3;
            Poll::Pending
        }
        3 => {
            if let Some(view) = win.active_view() {
                view.eval_with_result(
                    "['name','email','phone','city','card'].map((id) => document.getElementById(id).value).join('|')",
                    answer,
                );
            }
            test.password_phase = 4;
            Poll::Pending
        }
        4 => {
            let Some(text) = answered else {
                return Poll::Pending;
            };
            let filled = serde_json::from_str::<String>(&text).unwrap_or(text);
            let wanted = format!(
                "{}|",
                SENT.iter()
                    .map(|(_, value)| *value)
                    .collect::<Vec<_>>()
                    .join("|")
            );
            if filled == wanted {
                Poll::Pass(
                    "a sent contact form was offered to be kept and kept sealed, without its card \
                     number; on the next visit it was offered and filled in"
                        .into(),
                )
            } else if filled == "||||" {
                test.password_phase = 3;
                Poll::Pending
            } else {
                Poll::Fail(format!(
                    "the form holds {filled:?} after filling, not {wanted:?}"
                ))
            }
        }
        _ => Poll::Pending,
    }
}

/// The browser's own printing (Servo, which cannot print): a page taller
/// than the screen is taken screen by screen into a PDF, all of it, with
/// what stays in place on the screen (a fixed bar) printed once.
fn step_print(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("this engine prints with its own dialog".into());
    }
    let url = test.server.url("/print-page");
    let path = test.download_dir.join("velocity-selftest-print.pdf");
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
        test.print_asked = false;
        *test.printed.borrow_mut() = None;
        let _ = std::fs::remove_file(&path);
        win.activate_tab(core, id);
        win.navigate_display(core, id, &url, true, false);
        return Poll::Pending;
    }
    let loaded = win
        .strip
        .get(id)
        .is_some_and(|tab| !tab.loading && tab.url == url && tab.title == PRINT_TITLE);
    let Some(view) = win.active_view().filter(|_| loaded) else {
        return Poll::Pending;
    };
    if !test.print_asked {
        test.print_asked = true;
        let slot = test.printed.clone();
        view.print_to_pdf(
            path,
            Box::new(move |pages| *slot.borrow_mut() = Some(pages)),
        );
        return Poll::Pending;
    }
    let Some(pages) = test.printed.borrow_mut().take() else {
        return Poll::Pending;
    };
    let pages = match pages {
        Ok(pages) => pages,
        Err(err) => return Poll::Fail(format!("no PDF: {err}")),
    };
    let file = match std::fs::read(&path) {
        Ok(file) => file,
        Err(err) => return Poll::Fail(format!("{}: {err}", path.display())),
    };
    let pictures = crate::print::pdf::pictures(&file);
    if pictures.len() != pages || pages < 2 {
        return Poll::Fail(format!(
            "{pages} page(s) told, {} in the file; the page is taller than one",
            pictures.len()
        ));
    }
    // Rows of each page that hold a colour, mostly.
    let rows_of = |rgb: &[u8], width: u32, test: fn(&[u8]) -> bool| {
        rgb.chunks_exact(width as usize * 3)
            .filter(|row| {
                let hits = row
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .filter(|pixel| test(&pixel[..]))
                    .count();
                hits * 2 > width as usize
            })
            .count()
    };
    let green = |p: &[u8]| p[1] > 150 && p[0] < 80 && p[2] < 80;
    let red = |p: &[u8]| p[0] > 150 && p[1] < 80 && p[2] < 80;
    let blue = |p: &[u8]| p[2] > 150 && p[0] < 80 && p[1] < 80;
    let count = |test: fn(&[u8]) -> bool| -> Vec<usize> {
        pictures
            .iter()
            .map(|(width, _, rgb)| rows_of(rgb, *width, test))
            .collect()
    };
    let (greens, reds, blues) = (count(green), count(red), count(blue));
    let last = pictures.len() - 1;
    let seen = format!("rows of green {greens:?}, red {reds:?}, blue {blues:?} by page");
    let on_first_only = |rows: &[usize]| rows[0] > 0 && rows[1..].iter().all(|&n| n == 0);
    if !on_first_only(&greens) || !on_first_only(&reds) || blues[last] == 0 {
        return Poll::Fail(format!(
            "the fixed bar and the red block belong on the first page only, the blue block on the last: {seen}"
        ));
    }
    // The blocks are 200 CSS pixels high, the bar 40: whole, not cut off
    // or printed twice.
    let (red_rows, blue_rows): (usize, usize) = (reds.iter().sum(), blues.iter().sum());
    let ratio = blue_rows as f64 / red_rows.max(1) as f64;
    if !(0.95..=1.05).contains(&ratio) || greens[0] * 4 > red_rows {
        return Poll::Fail(format!("blocks of the same height came out unlike: {seen}"));
    }
    Poll::Pass(format!("{pages} pages of {} bytes; {seen}", file.len()))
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

/// Changing the theme takes effect while the browser runs: the toolbar
/// repaints, and (on WebView2) pages are offered the matching color scheme.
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
        test.theme_phase = 1;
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
    let next = match test.theme_phase {
        // A new profile starts in the system theme.
        1 if scheme.is_some() && follows(system_theme) => set(win, core, flipped_theme),
        2 if follows(flipped_theme) => set(win, core, system_theme),
        3 if follows(system_theme) => set(win, core, "system"),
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
            if !webview2() {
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
    if development_shell() {
        // wry's WebKitGTK backend does not turn attachment responses into
        // downloads.
        return Poll::Skip("downloads are not wired for the development shell".into());
    }
    let url = test.server.url("/download");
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
    let rows = core
        .db
        .call(|conn| crate::downloads::list(conn, "velocity-selftest", 5, 0, false))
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

/// A download is paused while it comes: what is written of it stops
/// growing, and the browser shows it as paused; resumed, it ends whole.
/// Servo's downloads are the browser's own (WebView2 pauses its own).
fn step_download_pause(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    use crate::downloads::DownloadState;
    use crate::webview::host::DownloadAction;
    if crate::webview::engine::Engine::current() != crate::webview::engine::Engine::Servo {
        return Poll::Skip("this engine pauses its own downloads".into());
    }
    let url = test.server.url("/slow-download");
    let dir = test.download_dir.clone();
    let name = "velocity-selftest-slow.bin";
    let part = dir.join(format!("{name}{}", crate::downloads::transfer::PART_SUFFIX));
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
        test.held_phase = 0;
        test.held_since = None;
        win.navigate_input(core, id, &url, false);
        return Poll::Pending;
    }
    let rows = core
        .db
        .call(|conn| crate::downloads::list(conn, "velocity-selftest-slow", 5, 0, false))
        .unwrap_or_default();
    let Some(row) = rows.first() else {
        return Poll::Pending;
    };
    let size = std::fs::metadata(&part).map_or(0, |meta| meta.len());
    let total = (SLOW_PARTS * SLOW_PART) as u64;
    test.progress = Some(format!(
        "phase {}: {:?}, {} bytes recorded, {size} written",
        test.held_phase, row.state, row.received_bytes
    ));
    let control = |core: &mut super::Core, action| {
        core.queue(super::state::AppAction::ControlDownload {
            row: row.id,
            action,
        })
    };
    match test.held_phase {
        // Under way: paused.
        0 if row.state == DownloadState::InProgress && size > 0 => {
            if size >= total {
                return Poll::Fail("the download was whole before it could be paused".into());
            }
            control(core, DownloadAction::Pause);
            test.held_phase = 1;
            Poll::Pending
        }
        // Shown as paused; what was under way when it was paused is
        // written within a moment.
        1 if row.state == DownloadState::Paused => {
            test.held_since = Some(Instant::now());
            test.held_size = size;
            test.held_phase = 2;
            Poll::Pending
        }
        2 => {
            let since = test.held_since.map_or(Duration::ZERO, |at| at.elapsed());
            if since < Duration::from_millis(500) {
                test.held_size = size;
                return Poll::Pending;
            }
            if size != test.held_size {
                return Poll::Fail(format!(
                    "paused, the file still grew from {} to {size} bytes",
                    test.held_size
                ));
            }
            if since < Duration::from_millis(1500) {
                return Poll::Pending;
            }
            if row.state != DownloadState::Paused || size >= total {
                return Poll::Fail(format!("paused, it is {:?} with {size} bytes", row.state));
            }
            control(core, DownloadAction::Resume);
            test.held_phase = 3;
            Poll::Pending
        }
        3 => match row.state {
            DownloadState::Completed => {
                let bytes = match std::fs::read(&row.path) {
                    Ok(bytes) => bytes,
                    Err(err) => return Poll::Fail(format!("{}: {err}", row.path)),
                };
                let whole = bytes.len() as u64 == total
                    && bytes
                        .chunks(SLOW_PART)
                        .enumerate()
                        .all(|(n, part)| part.iter().all(|&byte| byte == n as u8));
                if whole {
                    Poll::Pass(format!(
                        "paused with {} of {total} bytes written, nothing more was written for a second, and once resumed it ended whole",
                        test.held_size
                    ))
                } else {
                    Poll::Fail(format!(
                        "resumed, it ended with {} bytes not as sent",
                        bytes.len()
                    ))
                }
            }
            DownloadState::InProgress | DownloadState::Paused => Poll::Pending,
            other => Poll::Fail(format!("resumed, it ended as {other:?}: {:?}", row.error)),
        },
        _ => Poll::Pending,
    }
}

/// A file that can run programs is downloaded: it is saved under its own
/// name - no empty file left at it, no "(1)" - or, when the engine holds it
/// for the user's decision (its check of the file's type, SmartScreen), the
/// browser does not hide the engine's downloads window where that decision
/// is made, and the download is shown as waiting for it rather than as
/// still downloading. The held download is then cancelled.
fn step_program_download(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if development_shell() {
        return Poll::Skip("downloads are not wired for the development shell".into());
    }
    let url = test.server.url("/tool.exe");
    let dir = test.download_dir.clone();
    let name = "velocity-selftest-tool.exe";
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
        test.extension_since = None;
        test.extension_phase = 0;
        win.navigate_input(core, id, &url, false);
        return Poll::Pending;
    }
    let rows = core
        .db
        .call(|conn| crate::downloads::list(conn, "velocity-selftest-tool", 5, 0, false))
        .unwrap_or_default();
    let open = win.view(id).and_then(|view| view.download_dialog_open());
    test.progress = Some(format!(
        "the tab shows {:?}; the engine's downloads window open: {open:?}; rows: {:?}",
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
    let leftovers = || -> Vec<String> {
        std::fs::read_dir(&dir)
            .map(|entries| {
                entries
                    .flatten()
                    .map(|entry| entry.file_name().to_string_lossy().into_owned())
                    .filter(|file| file.starts_with("velocity-selftest-tool"))
                    .collect()
            })
            .unwrap_or_default()
    };
    match row.state {
        crate::downloads::DownloadState::Completed => {
            let path = PathBuf::from(&row.path);
            if path != dir.join(name) {
                return Poll::Fail(format!("saved as {}, not under its own name", row.path));
            }
            match std::fs::read(&path) {
                Ok(bytes) if bytes == EXE_DOWNLOAD_BODY => {}
                other => {
                    return Poll::Fail(format!("the saved file is not the download: {other:?}"))
                }
            }
            let files = leftovers();
            if files != [name.to_string()] {
                return Poll::Fail(format!(
                    "the folder has {files:?} of it, not the file alone"
                ));
            }
            // The engine's window, left on for such files, is not left over
            // the page for the steps that follow.
            if let Some(view) = win.view(id) {
                view.close_download_dialog();
            }
            Poll::Pass(format!(
                "the engine let it end: saved as {name}, nothing else of it in the folder"
            ))
        }
        crate::downloads::DownloadState::InProgress
            if row.total_bytes > 0 && row.received_bytes >= row.total_bytes =>
        {
            // Held: every byte there, not ended. Looked at once it has been
            // so for a moment (a download that just ends passes through).
            let since = *test.extension_since.get_or_insert_with(Instant::now);
            if since.elapsed() < Duration::from_millis(1500) {
                return Poll::Pending;
            }
            let open = win.view(id).and_then(|view| view.download_dialog_open());
            // The engine's own window, where the user decides, is opened
            // for it by the browser once the moment has passed - not left
            // for the user to look for, and with the browser's own list
            // of downloads not open under it.
            if test.extension_phase == 0 {
                if open != Some(true) {
                    if since.elapsed() < Duration::from_secs(4) {
                        return Poll::Pending;
                    }
                    return Poll::Fail(format!(
                        "the engine holds the download for a decision, but its downloads window, where that is decided, was not opened ({open:?})"
                    ));
                }
                if win.overlay_kind() == Some("downloads") {
                    return Poll::Fail(
                        "the browser's list of downloads was left open under the engine's window"
                            .into(),
                    );
                }
                // The other way round: the browser's list opened (its
                // button pressed) closes the engine's window.
                win.open_overlay(
                    core,
                    "downloads",
                    crate::browser::layout::Rect::new(900.0, 40.0, 32.0, 32.0),
                    crate::browser::layout::PopupAlign::End,
                    json!({}),
                    None,
                );
                test.extension_phase = 1;
                test.extension_since = Some(Instant::now());
                return Poll::Pending;
            }
            if open == Some(true) {
                if since.elapsed() < Duration::from_secs(3) {
                    return Poll::Pending;
                }
                #[cfg(windows)]
                let trace = crate::webview::win::download_dialog_trace();
                #[cfg(not(windows))]
                let trace: Vec<String> = Vec::new();
                return Poll::Fail(format!(
                    "the browser's list of downloads opened over the engine's window, which stayed open (the browser's popup now: {:?}; that window lately: {trace:?})",
                    win.overlay_kind()
                ));
            }
            win.close_overlay(core, "the self-test has seen it");
            let files = leftovers();
            if files.iter().any(|file| file.contains("(1)")) {
                return Poll::Fail(format!("a second name was made for it: {files:?}"));
            }
            core.queue(super::state::AppAction::ControlDownload {
                row: row.id,
                action: crate::webview::host::DownloadAction::Cancel,
            });
            if let Some(view) = win.view(id) {
                view.close_download_dialog();
            }
            Poll::Pass(format!(
                "the engine held it for the user's decision with all {} bytes there; its downloads window, where that is decided, was opened for it with no list of the browser's under it, and closed when that list was opened; the files of it in the folder: {files:?}; cancelled",
                row.total_bytes
            ))
        }
        crate::downloads::DownloadState::InProgress | crate::downloads::DownloadState::Paused => {
            Poll::Pending
        }
        other => Poll::Fail(format!("the download ended as {other:?}: {:?}", row.error)),
    }
}

/// A page loads a resource from a listed third-party host: the request must
/// not be made, while an unlisted third party loads normally.
/// A blocked tag manager is answered with the browser's harmless stand-in
/// (`privacy::surrogate`), so a page waiting on its callback goes on - and
/// nothing reaches the tag manager's host (the answer is the browser's own).
fn step_surrogate(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if development_shell() {
        return Poll::Skip("request blocking is not wired for the development shell".into());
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

fn step_blocking(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if development_shell() {
        return Poll::Skip("request blocking is not wired for the development shell".into());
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
            mock,
            id,
            tab,
            hits_before_failure: 0,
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
    #[cfg(windows)]
    if webview2() {
        return step_names_in_net_log(test, app, first);
    }
    step_names_recorded(test, app, first)
}

/// The check of `step_names_through_proxy` where the engine keeps no record
/// of its own network activity (WebKitGTK): which names were looked up on
/// this computer, as a recording DNS server that the browser's resolver is
/// pointed at wrote them down (scripts/linux-selftest.sh sets one up and
/// names its file in `VELOCITY_SELFTEST_DNS_LOG`). An ordinary tab loads a
/// page with a picture of a name of its own as well: that name must be in
/// the file, or the recording sees nothing and the check proves nothing.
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
    let record =
        crate::webview::net_log::file_for(&test.net_log_dir, &format!("proxy:{}", fixture.id));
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
    /// When the page was last asked for the call's result.
    asked: Option<Instant>,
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
            asked: None,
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
    let seen = win
        .strip
        .get(tab)
        .map(|tab| (tab.loading, tab.title.clone()));
    // What a timeout reports.
    test.progress = Some(format!(
        "phase {}; the tab of the call: {seen:?}; its result asked for {}",
        check.phase,
        match check.asked {
            Some(at) => format!("{} ms ago", at.elapsed().as_millis()),
            None => "not yet".into(),
        }
    ));
    let done = seen.is_some_and(|(loading, title)| !loading && title == "Velocity WebRTC done");
    if !done {
        return Poll::Pending;
    }
    // The call has finished gathering: what did the page see?
    let answer = check.answer.lock().ok().and_then(|mut slot| slot.take());
    let Some(answer) = answer else {
        // Asked again when no answer came: an evaluation the engine
        // dropped (the document was still settling) is not waited for.
        if check
            .asked
            .is_none_or(|at| at.elapsed() >= Duration::from_secs(3))
        {
            let Some(view) = win.view(tab) else {
                return Poll::Fail("the tab of the call has no view".into());
            };
            let slot = check.answer.clone();
            view.eval_with_result("JSON.stringify(window.__webrtc)", move |answer| {
                if let Ok(mut slot) = slot.lock() {
                    *slot = Some(answer);
                }
            });
            check.asked = Some(Instant::now());
        }
        return Poll::Pending;
    };
    check.asked = None;
    // The engine answers with a JSON string holding the JSON of the result.
    let result = serde_json::from_str::<String>(&answer)
        .ok()
        .and_then(|text| serde_json::from_str::<Value>(&text).ok());
    let Some(result) = result else {
        return Poll::Fail(format!("the call's result could not be read: {answer:?}"));
    };
    if let Some(error) = result["error"].as_str() {
        return Poll::Fail(format!(
            "the page's call failed before it finished: {error}"
        ));
    }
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
    let requests = |test: &SelfTest, path: &str| {
        (
            test.server.requests_for(path),
            test.server.requests_for(&format!("{path}{WITH_COOKIE}")),
        )
    };
    let (main_plain, main_cookie) = requests(test, "/cookie-main");
    let (proxy_plain, proxy_cookie) = requests(test, "/cookie-proxy");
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

/// How long the idle measurement lasts.
const IDLE_WINDOW: Duration = Duration::from_secs(3);
/// How long the window is left to settle before it is measured idling.
const IDLE_SETTLE: Duration = Duration::from_secs(1);

/// How many tabs `step_many_tabs` opens.
const MANY_TABS: usize = 20;
/// How long memory is left to settle after each change before it is read.
const MANY_SETTLE: Duration = Duration::from_secs(3);

/// Whether the engine runs pages in processes of its own (WebView2), or in
/// the browser's process (Servo).
fn engine_has_own_processes() -> bool {
    crate::webview::engine::Engine::current()
        .capabilities()
        .own_processes
}

/// The engine's processes at one moment, summed; for an engine in the
/// browser's process, that process.
#[derive(Clone, Copy, Debug, Default)]
struct EngineSnapshot {
    working_set: u64,
    private_bytes: u64,
    processes: usize,
    renderers: usize,
}

impl EngineSnapshot {
    fn of(app: &App) -> EngineSnapshot {
        // An engine in the browser's own process (Servo) costs what that
        // process costs: it is read there, with no processes of its own.
        if !engine_has_own_processes() {
            let usage = crate::performance::current_process_usage();
            return EngineSnapshot {
                working_set: usage.as_ref().map_or(0, |usage| usage.working_set),
                private_bytes: usage.as_ref().map_or(0, |usage| usage.private_bytes),
                processes: 0,
                renderers: 0,
            };
        }
        let processes = app.core.engine_processes();
        EngineSnapshot {
            working_set: processes.iter().map(|p| p.usage.working_set).sum(),
            private_bytes: processes.iter().map(|p| p.usage.private_bytes).sum(),
            processes: processes.len(),
            renderers: processes.iter().filter(|p| p.kind == "renderer").count(),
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
            let measured = if engine_has_own_processes() {
                format!(
                    "engine processes {} -> {}, of them renderers {} -> {}",
                    many.base.processes,
                    many.loaded.processes,
                    many.base.renderers,
                    many.loaded.renderers,
                )
            } else {
                "the browser's process, where the engine runs".to_string()
            };
            let detail = format!(
                "{MANY_TABS} background tabs opened in {:.0} ms of the window's thread ({:.1} ms each); \
                 engine memory above the start (working set / private, MB): loaded {:.0} / {:.0} \
                 ({:.1} / {:.1} per tab; {measured}), \
                 asleep ({} of {MANY_TABS} asked to sleep; the engine suspended {}, refused {}) \
                 {:.0} / {:.0}, unloaded {:.0} / {:.0} (renderer processes {}); an unloaded tab \
                 was back with its page in {:.0} ms",
                many.open_ms,
                many.open_ms / tabs,
                loaded_ws,
                loaded_private,
                loaded_ws / tabs,
                loaded_private / tabs,
                many.slept,
                many.answers.0,
                many.answers.1,
                asleep_ws,
                asleep_private,
                unloaded_ws,
                unloaded_private,
                many.unloaded.renderers,
                restore_ms,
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
fn step_idle(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    let own = || crate::performance::current_process_usage().map(|usage| usage.cpu_ms);
    if first {
        test.idle_start = None;
        return Poll::Pending;
    }
    // The window settles first: what the step before left moving (a notice
    // going, the toolbar's height easing back) is not idling. An engine
    // drawing in software (Servo) spends a good part of a second on that.
    if test.step_started.elapsed() < IDLE_SETTLE {
        return Poll::Pending;
    }
    let Some((started, own_before, engine_before)) = test.idle_start else {
        let Some(own) = own() else {
            return Poll::Skip("processor time of the process is not available".into());
        };
        test.idle_threads = crate::performance::current_threads_cpu();
        test.idle_start = Some((Instant::now(), own, engine_cpu_ms(app)));
        return Poll::Pending;
    };
    let elapsed = started.elapsed();
    if elapsed < IDLE_WINDOW {
        return Poll::Pending;
    }
    let own_used = own().unwrap_or(own_before).saturating_sub(own_before);
    let engine_used = engine_cpu_ms(app).saturating_sub(engine_before);
    let wall_ms = elapsed.as_millis() as u64;
    let engine = if engine_has_own_processes() {
        format!(
            "the web engine {engine_used} ms ({:.1} %)",
            engine_used as f64 * 100.0 / wall_ms as f64
        )
    } else {
        "the web engine's share included (it runs in that process)".to_string()
    };
    // Which of the process's threads used the time: with the engine in the
    // process (Servo), which part of it.
    let busiest = crate::performance::busiest_threads(
        &test.idle_threads,
        &crate::performance::current_threads_cpu(),
        5,
    );
    let busiest = if busiest.is_empty() {
        String::new()
    } else {
        format!("; busiest threads: {}", busiest.join(", "))
    };
    let detail = format!(
        "over {:.1} s of idling the browser process used {own_used} ms of processor time ({:.1} % of one core), {engine}{busiest}",
        elapsed.as_secs_f64(),
        own_used as f64 * 100.0 / wall_ms as f64,
    );
    // A tenth of a core for an idle window is far more than the event loop
    // and the self-test's own polling can account for.
    if own_used * 10 > wall_ms {
        return Poll::Fail(format!("{detail} - the browser process is busy while idle"));
    }
    Poll::Pass(detail)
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
            check.phase = if crate::webview::can_suspend() { 1 } else { 2 };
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
            let slept = if crate::webview::can_suspend() {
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
            let kept_as = if crate::webview::can_suspend() {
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
    let hits = test.server.hits.load(Ordering::Relaxed);
    let Some(fixture) = &mut test.proxy else {
        return Poll::Fail("no proxy fixture".into());
    };
    let core = &mut app.core;
    let Some(win) =
        main_window_id(&app.windows, test.first_tab).and_then(|id| app.windows.get_mut(&id))
    else {
        return Poll::Fail("no window".into());
    };
    if first {
        fixture.mock.set_failing(true);
        fixture.hits_before_failure = hits;
        fixture.paths_before_failure = test.server.paths.lock().map(|p| p.len()).unwrap_or(0);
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
        let requested: Vec<String> = test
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
    // An address no ordinary tab of the self-test visits (the server reads
    // the path only): only the private window could have recorded it.
    let url = test.server.url("/page2?private-window");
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

/// The engine's browser process ends (here: is ended, as a crash or the
/// system would end it). The window must come back by itself - a new
/// toolbar, the tab on screen with its page loaded again, and a word to the
/// user - instead of staying black until the browser is restarted.
fn step_engine_exit(test: &mut SelfTest, app: &mut App, first: bool) -> Poll {
    if !webview2() {
        return Poll::Skip(
            "the engine's processes are WebView2's (Servo runs in the browser's own)".into(),
        );
    }
    if first {
        let pid = app
            .core
            .contexts
            .get(crate::tabs::DEFAULT_CONTEXT)
            .and_then(|context| {
                context
                    .process_kinds()
                    .into_iter()
                    .find(|(_, kind)| kind == "browser")
            })
            .map(|(pid, _)| pid);
        let Some(pid) = pid else {
            return Poll::Fail("the engine's browser process was not found".into());
        };
        let Some(win) = window(app) else {
            return Poll::Fail("no window".into());
        };
        let Some((tab, url, title, _)) = active_tab(win) else {
            return Poll::Fail("no active tab".into());
        };
        test.engine_exit = Some((win.chrome_view().id, tab, url, title));
        #[cfg(windows)]
        if !crate::webview::win::terminate_process(pid) {
            return Poll::Fail(format!(
                "the engine's browser process {pid} could not be ended"
            ));
        }
        #[cfg(not(windows))]
        let _ = pid;
        return Poll::Pending;
    }
    let Some((old_chrome, tab, url, _title)) = test.engine_exit.clone() else {
        return Poll::Fail("nothing was recorded before the engine was ended".into());
    };
    let Some(win) = window(app) else {
        return Poll::Fail("the window is gone".into());
    };
    let rebuilt = win.chrome_view().id != old_chrome;
    let ready = win.chrome_ready();
    let told = win.has_infobar(crate::browser::window::recovery::RESTARTED_TAG);
    let shown = win.strip.active().map(|t| {
        (
            t.id == tab,
            t.url == url,
            !t.title.is_empty(),
            t.loading,
            t.state,
        )
    });
    let view = win.active_view().is_some();
    test.progress = Some(format!(
        "toolbar rebuilt {rebuilt}, ready {ready}, notice {told}, tab view {view}, tab {shown:?}"
    ));
    match shown {
        Some((true, true, true, false, TabState::Live)) if rebuilt && ready && told && view => {
            Poll::Pass(format!(
                "after the engine's browser process ended: new toolbar, {url} shown again, user told"
            ))
        }
        _ => Poll::Pending,
    }
}

/// The window goes to the taskbar and comes back. While it is there its
/// views are hidden (as WebView2 asks of its hosts); when it is back, the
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

#[cfg(test)]
mod media_tests {
    use super::*;

    #[test]
    fn the_tone_is_a_second_of_wav() {
        let wav = tone_wav();
        assert_eq!(&wav[..4], b"RIFF");
        assert_eq!(&wav[8..16], b"WAVEfmt ");
        assert_eq!(wav.len(), 44 + 16000);
    }

    #[test]
    fn the_media_page_passes_only_with_a_second_decoded_and_heard() {
        assert!(matches!(
            media_verdict("decoded 1.00 s, peak 0.50, element 1.00 s"),
            Poll::Pass(_)
        ));
        assert!(matches!(
            media_verdict("decoded 1.00 s, peak 0.00, element 1.00 s"),
            Poll::Fail(_)
        ));
        assert!(matches!(
            media_verdict("error NotSupportedError"),
            Poll::Fail(_)
        ));
    }
}
