//! Velocity on Servo, stage 0: the engine, embedded with no screen, loads a
//! page of a site that does not exist (`.invalid`) - which only the proxy
//! it is given can answer -, runs the page's script, and draws it. Each
//! check is reported; the exit code says whether all of them passed.
//!
//! What it shows: that Servo builds on the machine, renders, and sends its
//! requests to the proxy set in its preferences - the ground the browser's
//! proxies and kill switch would stand on.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, TcpStream};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use servo::{
    EventLoopWaker, JSValue, LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};

const PAGE_TITLE: &str = "Velocity Servo probe";
/// The page's background: looked for in the middle of the picture.
const PAGE_COLOUR: [u8; 3] = [0x6a, 0x4c, 0xff];
/// The page: its background, a white square at 40,40 (120 px) and a line of
/// black text in the band from y = 400 to y = 480. Where each lands is
/// checked on the picture: layout, painting and fonts.
const PAGE: &str = "<!doctype html><html><head><meta charset=utf-8><title>pending</title>\
<style>html,body{margin:0;height:100%;background:#6a4cff}\
#square{position:absolute;left:40px;top:40px;width:120px;height:120px;background:#fff}\
#text{position:absolute;left:40px;top:400px;height:80px;font:64px sans-serif;color:#000;\
white-space:nowrap;overflow:hidden}</style></head><body>\
<div id=square></div><div id=text>Velocity Servo</div>\
<script>document.title = 'Velocity Servo ' + 'probe';</script></body></html>";

/// What the picture of the page shows, and whether it is what was asked.
fn picture_matches(image: &servo::RgbaImage) -> (bool, String) {
    let (width, height) = image.dimensions();
    if width < 600 || height < 500 {
        return (false, format!("{width}x{height}: smaller than the page"));
    }
    let pixel = |x: u32, y: u32| {
        let [r, g, b, _] = image.get_pixel(x, y).0;
        [r, g, b]
    };
    let close = |a: [u8; 3], b: [u8; 3]| a.iter().zip(b).all(|(a, b)| a.abs_diff(b) <= 6);
    let middle = pixel(width / 2, height / 2);
    let square = pixel(100, 100);
    let beside = pixel(200, 100);
    // Glyphs: dark pixels in the text's band, none in the same band above it.
    let dark = |y0: u32, y1: u32| {
        (y0..y1)
            .flat_map(|y| (40..width - 40).map(move |x| (x, y)))
            .filter(|&(x, y)| pixel(x, y).iter().all(|&c| c < 60))
            .count()
    };
    let text = dark(400, 480);
    let above = dark(300, 380);
    let passed = close(middle, PAGE_COLOUR)
        && close(square, [255, 255, 255])
        && close(beside, PAGE_COLOUR)
        && text > 500
        && above == 0;
    (
        passed,
        format!(
            "{width}x{height}; background {middle:?} (asked {PAGE_COLOUR:?}), square {square:?}, \
             beside it {beside:?}, dark pixels of the text {text} (above it {above})"
        ),
    )
}

/// What the stand-in proxy was asked, in order: each connection's first
/// line and, inside a CONNECT tunnel, the first line of what came through it.
type Asked = Arc<Mutex<Vec<String>>>;

/// Reads a request's head: its first line, the rest skipped. `None` when
/// the connection closed or sent something that is not a line of text.
fn read_head(reader: &mut BufReader<TcpStream>) -> Option<String> {
    let mut first = Vec::new();
    reader.read_until(b'\n', &mut first).ok()?;
    let first = String::from_utf8(first).ok()?;
    if first.is_empty() {
        return None;
    }
    let mut header = String::new();
    while reader.read_line(&mut header).is_ok_and(|read| read > 2) {
        header.clear();
    }
    Some(first.trim().to_string())
}

/// A stand-in proxy: answers every request it is sent with the page, and
/// notes them. A request for an `.invalid` site can only have come here.
/// Servo reaches its proxy through a CONNECT tunnel, for `http:` too: the
/// tunnel is opened, and the request that comes through it - plain HTTP
/// for an `http:` page - is answered with the page.
fn start_proxy(asked: Asked) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the proxy");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let asked = asked.clone();
            std::thread::spawn(move || {
                let _ = stream.set_read_timeout(Some(Duration::from_secs(20)));
                let Ok(clone) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(clone);
                let mut stream = stream;
                let note = |line: String| {
                    if let Ok(mut asked) = asked.lock() {
                        asked.push(line);
                    }
                };
                let Some(first) = read_head(&mut reader) else {
                    return;
                };
                note(first.clone());
                if first.starts_with("CONNECT ") {
                    if stream
                        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")
                        .is_err()
                    {
                        return;
                    }
                    // TLS inside the tunnel starts with a handshake record
                    // (0x16), which is not a line of text.
                    match reader.fill_buf() {
                        Ok(bytes) if bytes.first() == Some(&0x16) => {
                            note("(TLS inside the tunnel)".to_string());
                            return;
                        }
                        Ok(_) => {}
                        Err(_) => return,
                    }
                    let Some(inner) = read_head(&mut reader) else {
                        return;
                    };
                    note(format!("tunnel: {inner}"));
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                    PAGE.len()
                );
            });
        }
    });
    port
}

#[derive(Clone)]
struct Waker(Arc<AtomicBool>);

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }
    fn wake(&self) {
        self.0.store(true, Ordering::Relaxed);
    }
}

#[derive(Default)]
struct Delegate {
    complete: Cell<bool>,
    title: RefCell<Option<String>>,
    frames: Cell<usize>,
}

impl WebViewDelegate for Delegate {
    fn notify_load_status_changed(&self, _webview: WebView, status: LoadStatus) {
        if status == LoadStatus::Complete {
            self.complete.set(true);
        }
    }
    fn notify_page_title_changed(&self, _webview: WebView, title: Option<String>) {
        *self.title.borrow_mut() = title;
    }
    /// A frame is ready: the embedder paints it into the rendering context.
    /// Without this nothing is drawn and a screenshot never comes.
    fn notify_new_frame_ready(&self, webview: WebView) {
        self.frames.set(self.frames.get() + 1);
        webview.paint();
    }
}

/// Spins Servo's event loop until `done`, or until `limit` has passed.
fn spin_until(servo: &Servo, done: &dyn Fn() -> bool, limit: Duration) -> bool {
    let start = Instant::now();
    while !done() {
        if start.elapsed() > limit {
            return false;
        }
        servo.spin_event_loop();
        std::thread::sleep(Duration::from_millis(2));
    }
    true
}

struct Report {
    checks: Vec<(String, bool, String)>,
}

impl Report {
    fn check(&mut self, name: &str, passed: bool, detail: impl Into<String>) {
        let detail = detail.into();
        println!("{} {name}: {detail}", if passed { "pass" } else { "FAIL" });
        self.checks.push((name.to_string(), passed, detail));
    }
}

fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let started = Instant::now();
    let mut report = Report { checks: Vec::new() };
    let picture_path = std::env::args().nth(1);

    let asked: Asked = Arc::default();
    let proxy = start_proxy(asked.clone());
    let asked_so_far = || asked.lock().map(|asked| asked.clone()).unwrap_or_default();

    let rendering = match SoftwareRenderingContext::new(PhysicalSize {
        width: 800,
        height: 600,
    }) {
        Ok(rendering) => Rc::new(rendering),
        Err(err) => {
            report.check(
                "rendering_context",
                false,
                format!("no software rendering context: {err:?}"),
            );
            finish(&report, started);
        }
    };
    report.check(
        "rendering_context",
        rendering.make_current().is_ok(),
        "software rendering, no screen",
    );

    let mut preferences = Preferences::default();
    preferences.network_http_proxy_uri = format!("http://127.0.0.1:{proxy}");
    preferences.network_https_proxy_uri = format!("http://127.0.0.1:{proxy}");
    let servo = ServoBuilder::default()
        .preferences(preferences)
        .event_loop_waker(Box::new(Waker(Arc::new(AtomicBool::new(false)))))
        .build();
    report.check(
        "engine_starts",
        true,
        format!("Servo started in {} ms", started.elapsed().as_millis()),
    );

    let delegate = Rc::new(Delegate::default());
    let address = url::Url::parse("http://probe.velocity.invalid/").expect("an address");
    let webview = WebViewBuilder::new(&servo, rendering.clone())
        .delegate(delegate.clone())
        .url(address)
        .build();

    let loaded_at = Instant::now();
    let loaded = spin_until(&servo, &|| delegate.complete.get(), Duration::from_secs(90));
    let lines = asked_so_far();
    // The page's own request: plain HTTP for `/` of the `.invalid` site,
    // through the tunnel or straight to the proxy.
    let page_request = lines.iter().any(|line| {
        let line = line.strip_prefix("tunnel: ").unwrap_or(line);
        line == "GET / HTTP/1.1" || line == "GET http://probe.velocity.invalid/ HTTP/1.1"
    });
    report.check(
        "page_loads_through_the_proxy",
        loaded && page_request,
        format!(
            "loaded: {loaded} in {} ms; the proxy was asked: {lines:?}",
            loaded_at.elapsed().as_millis()
        ),
    );

    let answer: Rc<RefCell<Option<String>>> = Rc::default();
    {
        let answer = answer.clone();
        webview.evaluate_javascript("document.title + '|' + (6 * 7)", move |result| {
            *answer.borrow_mut() = Some(match result {
                Ok(JSValue::String(text)) => text,
                Ok(other) => format!("{other:?}"),
                Err(err) => format!("error: {err:?}"),
            });
        });
    }
    spin_until(
        &servo,
        &|| answer.borrow().is_some(),
        Duration::from_secs(20),
    );
    let answered = answer.borrow().clone().unwrap_or_default();
    report.check(
        "page_script_runs",
        answered == format!("{PAGE_TITLE}|42"),
        format!(
            "the page answered {answered:?}; title told to the embedder: {:?}",
            delegate.title.borrow()
        ),
    );

    let picture: Rc<RefCell<Option<Result<servo::RgbaImage, String>>>> = Rc::default();
    {
        let picture = picture.clone();
        webview.take_screenshot(None, move |result| {
            *picture.borrow_mut() = Some(result.map_err(|err| format!("{err:?}")));
        });
    }
    spin_until(
        &servo,
        &|| picture.borrow().is_some(),
        Duration::from_secs(30),
    );
    let frames = delegate.frames.get();
    match picture.borrow_mut().take() {
        Some(Ok(image)) => {
            let (drawn, detail) = picture_matches(&image);
            if let Some(path) = &picture_path {
                let _ = image.save(path);
            }
            report.check(
                "page_is_drawn",
                drawn,
                format!("{detail}; frames painted: {frames}"),
            );
        }
        Some(Err(err)) => report.check(
            "page_is_drawn",
            false,
            format!("no picture: {err}; frames painted: {frames}"),
        ),
        None => report.check(
            "page_is_drawn",
            false,
            format!("no picture in time; frames painted: {frames}"),
        ),
    }

    // Servo shuts down when the last handle to it goes: dropping it spins
    // its event loop until the engine's threads have finished.
    let stopping = Instant::now();
    drop(webview);
    drop(servo);
    report.check(
        "engine_shuts_down",
        true,
        format!("in {} ms", stopping.elapsed().as_millis()),
    );
    drop(rendering);
    finish(&report, started);
}

fn finish(report: &Report, started: Instant) -> ! {
    let failed = report
        .checks
        .iter()
        .filter(|(_, passed, _)| !passed)
        .count();
    println!(
        "== {} checks, {failed} failed, {} ms in all ==",
        report.checks.len(),
        started.elapsed().as_millis()
    );
    let _ = std::io::stdout().flush();
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
