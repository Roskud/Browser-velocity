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
use std::net::TcpListener;
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use servo::{
    EventLoopWaker, JSValue, LoadStatus, Preferences, RenderingContext, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};

const PAGE_TITLE: &str = "Velocity Servo probe";
/// The page's background: looked for in the middle of the picture.
const PAGE_COLOUR: [u8; 3] = [0x6a, 0x4c, 0xff];
const PAGE: &str = "<!doctype html><html><head><meta charset=utf-8><title>pending</title>\
<style>html,body{margin:0;height:100%;background:#6a4cff}</style></head><body>\
<script>document.title = 'Velocity Servo ' + 'probe';</script></body></html>";

/// A stand-in proxy: answers every request it is sent with the page, and
/// counts them. A request for an `.invalid` site can only have come here.
fn start_proxy(asked: Arc<AtomicUsize>, first_line: Arc<std::sync::Mutex<String>>) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the proxy");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let mut reader = BufReader::new(stream.try_clone().expect("the connection"));
            let mut line = String::new();
            if reader.read_line(&mut line).is_err() {
                continue;
            }
            // The rest of the request's head.
            let mut header = String::new();
            while reader.read_line(&mut header).is_ok_and(|read| read > 2) {
                header.clear();
            }
            asked.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut first) = first_line.lock() {
                if first.is_empty() {
                    *first = line.trim().to_string();
                }
            }
            let mut stream = stream;
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{PAGE}",
                PAGE.len()
            );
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

    let asked = Arc::new(AtomicUsize::new(0));
    let first_line = Arc::new(std::sync::Mutex::new(String::new()));
    let proxy = start_proxy(asked.clone(), first_line.clone());

    let rendering = Rc::new(
        SoftwareRenderingContext::new(PhysicalSize { width: 800, height: 600 })
            .expect("a software rendering context"),
    );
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

    let spin_until = |done: &dyn Fn() -> bool, limit: Duration| -> bool {
        let start = Instant::now();
        while !done() {
            if start.elapsed() > limit {
                return false;
            }
            servo.spin_event_loop();
            std::thread::sleep(Duration::from_millis(2));
        }
        true
    };

    let loaded_at = Instant::now();
    let loaded = spin_until(&|| delegate.complete.get(), Duration::from_secs(90));
    report.check(
        "page_loads_through_the_proxy",
        loaded && asked.load(Ordering::SeqCst) > 0,
        format!(
            "loaded: {loaded} in {} ms; requests the proxy had: {}; the first: {:?}",
            loaded_at.elapsed().as_millis(),
            asked.load(Ordering::SeqCst),
            first_line.lock().map(|line| line.clone()).unwrap_or_default()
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
    spin_until(&|| answer.borrow().is_some(), Duration::from_secs(20));
    let answered = answer.borrow().clone().unwrap_or_default();
    report.check(
        "page_script_runs",
        answered == format!("{PAGE_TITLE}|42"),
        format!("the page answered {answered:?}; title told to the embedder: {:?}", delegate.title.borrow()),
    );

    let picture: Rc<RefCell<Option<Result<servo::RgbaImage, String>>>> = Rc::default();
    {
        let picture = picture.clone();
        webview.take_screenshot(None, move |result| {
            *picture.borrow_mut() = Some(result.map_err(|err| format!("{err:?}")));
        });
    }
    spin_until(&|| picture.borrow().is_some(), Duration::from_secs(30));
    match picture.borrow_mut().take() {
        Some(Ok(image)) => {
            let (width, height) = image.dimensions();
            let middle = image.get_pixel(width / 2, height / 2).0;
            let close = |a: u8, b: u8| a.abs_diff(b) <= 6;
            let drawn = close(middle[0], PAGE_COLOUR[0])
                && close(middle[1], PAGE_COLOUR[1])
                && close(middle[2], PAGE_COLOUR[2]);
            if let Some(path) = &picture_path {
                let _ = image.save(path);
            }
            report.check(
                "page_is_drawn",
                drawn,
                format!("{width}x{height}, the middle is {middle:?}, the page's colour {PAGE_COLOUR:?}"),
            );
        }
        Some(Err(err)) => report.check("page_is_drawn", false, format!("no picture: {err}")),
        None => report.check("page_is_drawn", false, "no picture in time"),
    }

    drop(webview);
    let failed = report.checks.iter().filter(|(_, passed, _)| !passed).count();
    println!(
        "== {} checks, {failed} failed, {} ms in all ==",
        report.checks.len(),
        started.elapsed().as_millis()
    );
    std::process::exit(if failed == 0 { 0 } else { 1 });
}
