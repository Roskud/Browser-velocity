//! Velocity on Servo: the network (docs/SERVO-NETWORK.md).
//!
//! Servo, embedded with no screen and given a proxy in its preferences, is
//! made to reach out every way a page can, and what reaches the proxy - and
//! what reaches a listener *beside* it, on this machine's own address - is
//! counted. Two runs, a process each (Servo reads its preferences once):
//!
//! - `online`: the proxy works. An `http:` page arrives through a tunnel to
//!   port 80 (not 443); `fetch`, `WebSocket` and an `https:` address go to
//!   the proxy as well; nothing reaches the listener beside it; there is no
//!   WebRTC to go around it. A file the page goes to (an attachment) comes
//!   whole to the browser's download handler, and the page stays; so does
//!   a plain page the browser says is a download (a link's `download`). A page of
//!   an extension (`chrome-extension://`) has its own origin: its module
//!   scripts, its `fetch` of its files and its `localStorage` work.
//! - `killswitch`: the proxy cannot be reached. A page and its requests do
//!   not load, and still nothing reaches the listener beside it.
//! - `routes`: each view's own route (`velocity_routes`).
//! - `partitions`: views in different network partitions
//!   (`WebViewBuilder::network_partition`) do not see each other's cookies
//!   or `localStorage`, nor those of the shared and the private views; views
//!   of one partition share them; a partition id that is not a plain folder
//!   name makes the pages private, never shared; each partition's cookies
//!   are written to its own folder when Servo stops. Private browsing,
//!   forgotten once its last view is closed, leaves a new private view no
//!   cookie nor web storage of the earlier one.
//!
//! Each check is printed as "pass/FAIL name: detail"; the exit code says
//! whether all passed.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::{IpAddr, TcpListener, TcpStream, UdpSocket};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use servo::{
    EventLoopWaker, JSValue, LoadStatus, Preferences, RenderingContext, Servo, ServoBuilder,
    SoftwareRenderingContext, WebView, WebViewBuilder, WebViewDelegate,
};

/// The site only the proxy answers (it does not exist).
const PLAIN_HOST: &str = "plain.velocity.invalid";
const PAGE_TITLE: &str = "Velocity netcheck page";

/// The file the proxy gives as an attachment: what a download must bring.
const DOWNLOAD_PATH: &str = "/files/report.bin";
/// A page the proxy gives as a page (HTML, no attachment): saved only when
/// the browser says the navigation is a download (a link's `download`).
const LINKED_PATH: &str = "/files/linked.html";
const LINKED_BODY: &str = "<!doctype html><title>linked</title><p>saved, not shown</p>";

fn download_body() -> Vec<u8> {
    (0..300_000u32)
        .map(|i| (i.wrapping_mul(31) % 251) as u8)
        .collect()
}

/// An extension's address, as the browser numbers them (32 letters a-p).
const EXTENSION_ID: &str = "abcdefghijklmnopabcdefghijklmnop";

/// A stand-in of the browser's `chrome-extension://` handler: a page whose
/// module script (fetched with CORS, as built extensions do) reports its
/// origin, whether it is a secure context, `localStorage` and a `fetch` of
/// a file of its own.
struct ExtensionFiles;

impl servo::protocol_handler::ProtocolHandler for ExtensionFiles {
    fn load<'a>(
        &'a self,
        request: &'a mut servo::protocol_handler::Request,
        _done_chan: &mut servo::protocol_handler::DoneChannel,
        _context: &servo::protocol_handler::FetchContext,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = servo::protocol_handler::Response> + Send + 'a>,
    > {
        use servo::protocol_handler::{
            HttpStatus, NetworkError, ResourceFetchTiming, Response, ResponseBody,
        };
        let url = request.current_url();
        let (body, kind) = match url.path() {
            "/page.html" => (
                "<!doctype html><meta charset=utf-8><title>waiting</title>\
<script type=module crossorigin src=\"/main.js\"></script>"
                    .to_string(),
                "text/html; charset=utf-8",
            ),
            "/main.js" => (
                "let storage = 'none';\
try { localStorage.setItem('k', 'kept'); storage = localStorage.getItem('k'); } catch (e) { storage = 'error ' + e.name; }\
let own = 'none';\
try { own = await (await fetch('/data.txt')).text(); } catch (e) { own = 'error ' + e; }\
document.title = JSON.stringify({ origin: self.origin, secure: isSecureContext, storage, own, location: location.origin });"
                    .to_string(),
                "text/javascript; charset=utf-8",
            ),
            "/data.txt" => ("own file".to_string(), "text/plain; charset=utf-8"),
            _ => {
                return Box::pin(std::future::ready(Response::network_error(
                    NetworkError::ResourceLoadError("no such file".into()),
                )));
            }
        };
        let mut response = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
        *response.body.lock() = ResponseBody::Done(body.into_bytes());
        response.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static(kind),
        );
        response.status = HttpStatus::default();
        Box::pin(std::future::ready(response))
    }

    fn is_fetchable(&self) -> bool {
        true
    }

    fn is_secure(&self) -> bool {
        true
    }
}

/// What reached the browser's download handler.
#[derive(Default)]
struct Downloaded {
    url: String,
    status: u16,
    disposition: String,
    suggested_name: Option<String>,
    bytes: Vec<u8>,
    finished: Option<Result<(), String>>,
}

struct Sink(Arc<Mutex<Downloaded>>);

impl net::velocity_downloads::DownloadSink for Sink {
    fn chunk(&mut self, bytes: &[u8]) -> bool {
        if let Ok(mut downloaded) = self.0.lock() {
            downloaded.bytes.extend_from_slice(bytes);
        }
        true
    }

    fn finished(self: Box<Self>, result: Result<(), String>) {
        if let Ok(mut downloaded) = self.0.lock() {
            downloaded.finished = Some(result);
        }
    }
}

/// What the stand-in proxy was asked: the first line of each connection.
type Seen = Arc<Mutex<Vec<String>>>;

/// The page the proxy gives for `PLAIN_HOST`: once loaded, it reaches out
/// every other way (`targets` is a JSON object of addresses).
fn page(targets: &str) -> String {
    format!(
        "<!doctype html><html><head><meta charset=utf-8><title>{PAGE_TITLE}</title></head><body>\
<script>\
const t = {targets};\
window.__results = {{ rtc: typeof RTCPeerConnection, ws: [], fetch: [] }};\
for (const address of t.ws) {{ try {{ const s = new WebSocket(address); s.onerror = () => window.__results.ws.push(address + ' error'); }} catch (e) {{ window.__results.ws.push(address + ' threw ' + e); }} }}\
for (const address of t.fetch) {{ fetch(address).then(r => window.__results.fetch.push(address + ' ' + r.status), e => window.__results.fetch.push(address + ' failed')); }}\
</script></body></html>"
    )
}

/// A stand-in HTTP proxy. A tunnel to `PLAIN_HOST:80` is opened and the page
/// is given through it; any other tunnel or request is refused (403), after
/// its first line is noted.
fn start_proxy(seen: Seen, page: String) -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the proxy");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let seen = seen.clone();
            let page = page.clone();
            std::thread::spawn(move || serve_proxy(stream, &seen, &page));
        }
    });
    port
}

fn read_head(reader: &mut BufReader<TcpStream>) -> Option<String> {
    let mut first = String::new();
    if reader.read_line(&mut first).ok()? == 0 {
        return None;
    }
    let mut line = String::new();
    while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
        line.clear();
    }
    Some(first.trim().to_string())
}

fn serve_proxy(stream: TcpStream, seen: &Seen, page: &str) {
    let Ok(clone) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(clone);
    let Some(first) = read_head(&mut reader) else {
        return;
    };
    if let Ok(mut seen) = seen.lock() {
        seen.push(first.clone());
    }
    let mut stream = stream;
    if first.starts_with(&format!("CONNECT {PLAIN_HOST}:80 ")) {
        let _ = stream.write_all(b"HTTP/1.1 200 Connection established\r\n\r\n");
        // The request through the tunnel: plain HTTP for an http: page.
        while let Some(inner) = read_head(&mut reader) {
            if let Ok(mut seen) = seen.lock() {
                seen.push(format!("tunnel: {inner}"));
            }
            if inner.starts_with(&format!("GET {LINKED_PATH} ")) {
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{LINKED_BODY}",
                    LINKED_BODY.len()
                );
                continue;
            }
            if inner.starts_with(&format!("GET {DOWNLOAD_PATH} ")) {
                let body = download_body();
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Disposition: attachment; filename=\"report.bin\"\r\nContent-Length: {}\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(&body);
                continue;
            }
            let _ = write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\n\r\n{page}",
                page.len()
            );
        }
    } else {
        let _ = stream
            .write_all(b"HTTP/1.1 403 Forbidden\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    }
}

/// This machine's own address on its network (not loopback): where a
/// connection around the proxy would be seen. None if it has none.
fn own_address() -> Option<IpAddr> {
    let socket = UdpSocket::bind("0.0.0.0:0").ok()?;
    // Connecting a UDP socket sends nothing; it only picks the route.
    socket.connect("192.0.2.1:9").ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_loopback() && !ip.is_unspecified()).then_some(ip)
}

/// A listener on this machine's own address that counts every connection
/// that reaches it: none should, all going through the proxy.
fn start_beside(ip: IpAddr) -> Option<(u16, Arc<AtomicUsize>)> {
    let listener = TcpListener::bind((ip, 0)).ok()?;
    let port = listener.local_addr().ok()?.port();
    let reached = Arc::new(AtomicUsize::new(0));
    let counter = reached.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            counter.fetch_add(1, Ordering::SeqCst);
            drop(stream);
        }
    });
    Some((port, reached))
}

/// An address as the network layer has it.
fn net_url(address: &str) -> servo_url::ServoUrl {
    servo_url::ServoUrl::parse(address).expect("an address")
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
    fn notify_new_frame_ready(&self, webview: WebView) {
        webview.paint();
    }
    fn notify_load_status_changed(&self, _webview: WebView, status: LoadStatus) {
        if status == LoadStatus::Complete {
            self.complete.set(true);
        }
    }
    fn notify_page_title_changed(&self, _webview: WebView, title: Option<String>) {
        *self.title.borrow_mut() = title;
    }
}

#[derive(Default)]
struct Report {
    failed: usize,
    count: usize,
}

impl Report {
    fn check(&mut self, name: &str, passed: bool, detail: impl AsRef<str>) {
        self.count += 1;
        if !passed {
            self.failed += 1;
        }
        println!(
            "{} {name}: {}",
            if passed { "pass" } else { "FAIL" },
            detail.as_ref()
        );
    }
}

fn spin(servo: &Servo, done: &dyn Fn() -> bool, limit: Duration) -> bool {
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

/// Spins for `time`, whatever happens.
fn spin_for(servo: &Servo, time: Duration) {
    let _ = spin(servo, &|| false, time);
}

fn evaluate(servo: &Servo, webview: &WebView, script: &str) -> String {
    let answer: Rc<RefCell<Option<String>>> = Rc::default();
    let slot = answer.clone();
    webview.evaluate_javascript(script, move |result| {
        *slot.borrow_mut() = Some(match result {
            Ok(JSValue::String(text)) => text,
            Ok(other) => format!("{other:?}"),
            Err(err) => format!("error: {err:?}"),
        });
    });
    spin(
        servo,
        &|| answer.borrow().is_some(),
        Duration::from_secs(20),
    );
    answer
        .borrow()
        .clone()
        .unwrap_or_else(|| "no answer".into())
}

fn start_servo(proxy_port: u16) -> (Servo, Rc<dyn RenderingContext>) {
    start_servo_with(Some(proxy_port))
}

/// Servo with the preferences' proxy at `proxy_port`, or none (direct).
fn start_servo_with(proxy_port: Option<u16>) -> (Servo, Rc<dyn RenderingContext>) {
    let rendering: Rc<dyn RenderingContext> = Rc::new(
        SoftwareRenderingContext::new(PhysicalSize {
            width: 640,
            height: 480,
        })
        .expect("a software rendering context"),
    );
    rendering
        .make_current()
        .expect("the rendering context made current");
    let mut preferences = Preferences::default();
    if let Some(proxy_port) = proxy_port {
        preferences.network_http_proxy_uri = format!("http://127.0.0.1:{proxy_port}");
        preferences.network_https_proxy_uri = format!("http://127.0.0.1:{proxy_port}");
    }
    let mut protocols = servo::protocol_handler::ProtocolRegistry::default();
    protocols
        .register("chrome-extension", ExtensionFiles)
        .expect("chrome-extension is not a scheme Servo keeps");
    let servo = ServoBuilder::default()
        .protocol_registry(protocols)
        .preferences(preferences)
        .event_loop_waker(Box::new(Waker(Arc::new(AtomicBool::new(false)))))
        .build();
    (servo, rendering)
}

fn online(report: &mut Report) {
    let beside =
        own_address().and_then(|ip| start_beside(ip).map(|(port, reached)| (ip, port, reached)));
    let around = beside.as_ref().map(|(ip, port, _)| {
        let host = match ip {
            IpAddr::V6(v6) => format!("[{v6}]"),
            IpAddr::V4(v4) => v4.to_string(),
        };
        format!("{host}:{port}")
    });
    let mut ws = vec!["ws://ws.velocity.invalid/socket".to_string()];
    let mut fetch = vec!["https://secure.velocity.invalid/data".to_string()];
    if let Some(around) = &around {
        ws.push(format!("ws://{around}/socket"));
        fetch.push(format!("http://{around}/data"));
    }
    let targets = format!(
        "{{\"ws\":[{}],\"fetch\":[{}]}}",
        ws.iter()
            .map(|a| format!("{a:?}"))
            .collect::<Vec<_>>()
            .join(","),
        fetch
            .iter()
            .map(|a| format!("{a:?}"))
            .collect::<Vec<_>>()
            .join(",")
    );
    let seen: Seen = Seen::default();
    let proxy = start_proxy(seen.clone(), page(&targets));
    let downloaded = Arc::new(Mutex::new(Downloaded::default()));
    let record = downloaded.clone();
    net::velocity_downloads::set_handler(move |start| {
        if let Ok(mut downloaded) = record.lock() {
            // Each download is recorded afresh.
            *downloaded = Downloaded {
                url: start.url.to_string(),
                status: start.status,
                disposition: start
                    .headers
                    .get("content-disposition")
                    .and_then(|value| value.to_str().ok())
                    .unwrap_or_default()
                    .to_string(),
                suggested_name: start.suggested_name.clone(),
                ..Downloaded::default()
            };
        }
        Some(Box::new(Sink(record.clone())) as Box<dyn net::velocity_downloads::DownloadSink>)
    });
    let (servo, rendering) = start_servo(proxy);
    let delegate = Rc::new(Delegate::default());
    let webview = WebViewBuilder::new(&servo, rendering.clone())
        .delegate(delegate.clone())
        .url(url::Url::parse(&format!("http://{PLAIN_HOST}/")).expect("an address"))
        .build();

    let loaded = spin(&servo, &|| delegate.complete.get(), Duration::from_secs(90));
    let lines = || seen.lock().map(|seen| seen.clone()).unwrap_or_default();
    let first = lines().first().cloned().unwrap_or_default();
    report.check(
        "http_page_through_a_tunnel_to_port_80",
        loaded && first == format!("CONNECT {PLAIN_HOST}:80 HTTP/1.1"),
        format!(
            "loaded: {loaded}; the proxy was first asked {first:?}; title {:?}",
            delegate.title.borrow()
        ),
    );

    // What the page started: given time to reach out.
    spin_for(&servo, Duration::from_secs(8));
    let results = evaluate(&servo, &webview, "JSON.stringify(window.__results || null)");
    let asked = lines();
    let asked_for = |authority: &str| {
        asked
            .iter()
            .any(|line| line.starts_with(&format!("CONNECT {authority} ")))
    };
    report.check(
        "websocket_through_the_proxy",
        asked_for("ws.velocity.invalid:80"),
        format!("the proxy was asked: {asked:?}; the page: {results}"),
    );
    report.check(
        "https_through_a_tunnel_to_port_443",
        asked_for("secure.velocity.invalid:443"),
        format!("the proxy was asked: {asked:?}"),
    );
    match (&around, &beside) {
        (Some(around), Some((_, _, reached))) => {
            let around_ws = asked_for(around);
            report.check(
                "nothing_around_the_proxy",
                reached.load(Ordering::SeqCst) == 0 && around_ws,
                format!(
                    "connections that reached this machine's own address {around} directly: {}; the proxy was asked for it: {around_ws}",
                    reached.load(Ordering::SeqCst)
                ),
            );
        }
        _ => report.check(
            "nothing_around_the_proxy",
            false,
            "this machine has no address but loopback: a connection around the proxy could not be told apart",
        ),
    }
    let rtc = evaluate(&servo, &webview, "typeof RTCPeerConnection");
    report.check(
        "no_webrtc_to_go_around_the_proxy",
        rtc == "undefined",
        format!("typeof RTCPeerConnection is {rtc:?} (dom_webrtc_enabled is off by default)"),
    );

    // A file the page goes to: an attachment (even one that says it is
    // HTML) is the browser's to save, whole, and the page stays.
    evaluate(
        &servo,
        &webview,
        &format!("location.href = 'http://{PLAIN_HOST}{DOWNLOAD_PATH}'; 'went'"),
    );
    let finished = spin(
        &servo,
        &|| downloaded.lock().is_ok_and(|d| d.finished.is_some()),
        Duration::from_secs(60),
    );
    spin_for(&servo, Duration::from_secs(2));
    let here = evaluate(&servo, &webview, "location.href + ' | ' + document.title");
    let (whole, detail) = match downloaded.lock() {
        Ok(d) => (
            d.finished == Some(Ok(())) && d.bytes == download_body(),
            format!(
                "finished: {finished} {:?}; from {} ({}, {:?}); {} of {} bytes, the same: {}; the page now: {here}",
                d.finished,
                d.url,
                d.status,
                d.disposition,
                d.bytes.len(),
                download_body().len(),
                d.bytes == download_body()
            ),
        ),
        Err(_) => (false, "the record of the download is poisoned".into()),
    };
    report.check(
        "a_file_goes_to_the_browser_s_downloads",
        whole && here == format!("http://{PLAIN_HOST}/ | {PAGE_TITLE}"),
        detail,
    );

    // A link with `download` to a plain page: the browser says so before
    // the navigation, and the page is saved under the link's name.
    net::velocity_downloads::expect_download(
        net_url(&format!("http://{PLAIN_HOST}{LINKED_PATH}")),
        webview.id(),
        Some("saved.html".into()),
    );
    evaluate(
        &servo,
        &webview,
        &format!("location.href = 'http://{PLAIN_HOST}{LINKED_PATH}'; 'went'"),
    );
    let finished = spin(
        &servo,
        &|| {
            downloaded
                .lock()
                .is_ok_and(|d| d.url.ends_with(LINKED_PATH) && d.finished.is_some())
        },
        Duration::from_secs(60),
    );
    spin_for(&servo, Duration::from_secs(2));
    let here = evaluate(&servo, &webview, "location.href + ' | ' + document.title");
    let (saved, detail) = match downloaded.lock() {
        Ok(d) => (
            d.finished == Some(Ok(()))
                && d.bytes == LINKED_BODY.as_bytes()
                && d.suggested_name.as_deref() == Some("saved.html"),
            format!(
                "finished: {finished} {:?}; from {} named {:?}; {} bytes, the page's: {}; the page now: {here}",
                d.finished,
                d.url,
                d.suggested_name,
                d.bytes.len(),
                d.bytes == LINKED_BODY.as_bytes()
            ),
        ),
        Err(_) => (false, "the record of the download is poisoned".into()),
    };
    report.check(
        "a_link_marked_download_saves_even_a_page",
        saved && here == format!("http://{PLAIN_HOST}/ | {PAGE_TITLE}"),
        detail,
    );

    // An extension's page: its own origin, like Chrome's.
    let extension = Rc::new(Delegate::default());
    let extension_view = WebViewBuilder::new(&servo, rendering.clone())
        .delegate(extension.clone())
        .url(
            url::Url::parse(&format!("chrome-extension://{EXTENSION_ID}/page.html"))
                .expect("an address"),
        )
        .build();
    spin(
        &servo,
        &|| {
            extension
                .title
                .borrow()
                .as_deref()
                .is_some_and(|title| title.starts_with('{'))
        },
        Duration::from_secs(30),
    );
    // The document's origin is `self.origin`. `location.origin` follows the
    // URL standard, which gives a scheme it does not know "null" (Chrome
    // departs from it there; docs/SERVO-EXTENSIONS.md): reported, not
    // required.
    let title = extension.title.borrow().clone().unwrap_or_default();
    let expected = format!(
        "{{\"origin\":\"chrome-extension://{EXTENSION_ID}\",\"secure\":true,\"storage\":\"kept\",\"own\":\"own file\","
    );
    report.check(
        "extension_pages_have_their_own_origin",
        title.starts_with(&expected),
        format!("the page reported {title:?}; expected it to begin {expected:?}"),
    );
    drop(extension_view);
    drop(webview);
    drop(servo);
}

/// The page the routed view's proxy gives: it fetches, and starts a worker
/// that fetches, so that both are seen at the proxy.
const ROUTED_PAGE: &str = "<!doctype html><meta charset=utf-8><title>routed</title><script>\
window.__r = {};\
fetch('/data').then(r => window.__r.fetch = r.status, e => window.__r.fetch = 'failed');\
const w = new Worker(URL.createObjectURL(new Blob([\"fetch('http://plain.velocity.invalid/worker').then(r => postMessage(r.status), e => postMessage('failed'))\"])));\
w.onmessage = e => window.__r.worker = e.data;\
</script>";

/// Each view's own route (velocity_routes.rs), with Servo's own default
/// direct - the case where a mistake would go around a proxy.
fn routes(report: &mut Report) {
    let Some((ip, beside, reached)) =
        own_address().and_then(|ip| start_beside(ip).map(|(port, reached)| (ip, port, reached)))
    else {
        report.check(
            "routes_nothing_around_the_proxies",
            false,
            "this machine has no address but loopback: a connection around a proxy could not be told apart",
        );
        return;
    };
    let host = match ip {
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    };
    let around = format!("{host}:{beside}");
    let seen: Seen = Seen::default();
    let working = start_proxy(seen.clone(), ROUTED_PAGE.to_string());
    let dead = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.local_addr().expect("its address").port()
    };
    let (servo, rendering) = start_servo_with(None);
    // The route is set as the view is made, before its first request can
    // reach the network layer; one that came first would be refused, never
    // sent around the proxy.
    let view = |route: Option<Option<u16>>, address: &str| {
        let delegate = Rc::new(Delegate::default());
        let webview = WebViewBuilder::new(&servo, rendering.clone())
            .delegate(delegate.clone())
            .url(url::Url::parse(address).expect("an address"))
            .build();
        if let Some(port) = route {
            net::velocity_routes::set_route(
                webview.id(),
                port.map(|port| format!("http://127.0.0.1:{port}")),
            );
        }
        (webview, delegate)
    };
    // A: its own working proxy. B: its proxy is gone. C: no route at all.
    let (a, a_events) = view(Some(Some(working)), &format!("http://{PLAIN_HOST}/"));
    let (b, b_events) = view(Some(Some(dead)), &format!("http://{PLAIN_HOST}/"));
    let (c, c_events) = view(None, &format!("http://{around}/page"));
    spin(&servo, &|| a_events.complete.get(), Duration::from_secs(60));
    spin_for(&servo, Duration::from_secs(8));
    let lines = || seen.lock().map(|seen| seen.clone()).unwrap_or_default();
    let results = evaluate(&servo, &a, "JSON.stringify(window.__r || null)");
    report.check(
        "a_routed_view_goes_through_its_own_proxy",
        a_events.title.borrow().as_deref() == Some("routed")
            && lines().first().map(String::as_str)
                == Some(&format!("CONNECT {PLAIN_HOST}:80 HTTP/1.1")),
        format!(
            "the page: {:?} {results}; its proxy was asked: {:?}",
            a_events.title.borrow(),
            lines()
        ),
    );
    report.check(
        "a_worker_takes_its_view_s_route",
        lines()
            .iter()
            .any(|line| line == "tunnel: GET /worker HTTP/1.1"),
        format!("the page: {results}; its proxy was asked: {:?}", lines()),
    );
    // B and C reach out every way they can.
    let reach = format!(
        "try {{ new WebSocket('ws://{around}/socket'); }} catch (e) {{}} \
         fetch('http://{around}/data').catch(() => {{}}); 'tried'"
    );
    let tried_b = evaluate(&servo, &b, &reach);
    let tried_c = evaluate(&servo, &c, &reach);
    spin_for(&servo, Duration::from_secs(8));
    let direct = reached.load(Ordering::SeqCst);
    let to_working = lines().iter().filter(|line| line.contains(&around)).count();
    report.check(
        "a_view_whose_proxy_is_gone_reaches_nothing",
        direct == 0 && to_working == 0 && b_events.title.borrow().as_deref() != Some("routed"),
        format!(
            "connections that reached {around} directly: {direct}; the other view's proxy was asked for it {to_working} times; the view's title {:?}; it tried: {tried_b}",
            b_events.title.borrow()
        ),
    );
    report.check(
        "a_view_without_a_route_is_refused",
        // Its page is at this machine's own address: refused, nothing
        // reaches it.
        direct == 0,
        format!(
            "connections that reached {around} directly: {direct}; the view's title {:?}; it tried: {tried_c}",
            c_events.title.borrow()
        ),
    );
    net::velocity_routes::clear_route(a.id());
    net::velocity_routes::clear_route(b.id());
    drop((a, b, c));
    drop(servo);
}

fn killswitch(report: &mut Report) {
    // A port nothing listens on: the proxy is gone.
    let dead = {
        let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
        listener.local_addr().expect("its address").port()
    };
    let Some((ip, port, reached)) =
        own_address().and_then(|ip| start_beside(ip).map(|(port, reached)| (ip, port, reached)))
    else {
        report.check(
            "killswitch_nothing_around_the_proxy",
            false,
            "this machine has no address but loopback: a connection around the proxy could not be told apart",
        );
        return;
    };
    let host = match ip {
        IpAddr::V6(v6) => format!("[{v6}]"),
        IpAddr::V4(v4) => v4.to_string(),
    };
    let (servo, rendering) = start_servo(dead);
    let delegate = Rc::new(Delegate::default());
    let webview = WebViewBuilder::new(&servo, rendering)
        .delegate(delegate.clone())
        .url(url::Url::parse(&format!("http://{host}:{port}/")).expect("an address"))
        .build();
    let _ = spin(&servo, &|| delegate.complete.get(), Duration::from_secs(30));
    // A WebSocket and a fetch to the same address, from whatever is shown.
    let tried = evaluate(
        &servo,
        &webview,
        &format!(
            "try {{ new WebSocket('ws://{host}:{port}/socket'); fetch('http://{host}:{port}/data').catch(() => {{}}); 'asked' }} catch (e) {{ 'threw ' + e }}"
        ),
    );
    spin_for(&servo, Duration::from_secs(8));
    let direct = reached.load(Ordering::SeqCst);
    report.check(
        "killswitch_nothing_around_the_proxy",
        direct == 0,
        format!(
            "with the proxy unreachable, connections that reached {host}:{port} directly: {direct}; the page's title {:?}; WebSocket and fetch: {tried}",
            delegate.title.borrow()
        ),
    );
    drop(webview);
    drop(servo);
}

/// A site for the partitions check, on this machine: `/set?v=X` sets the
/// cookie `who=X`; any other page has the cookies it was sent as its title.
fn start_cookie_site() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let Ok(writer) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(stream);
                let mut head = String::new();
                loop {
                    let mut line = String::new();
                    match reader.read_line(&mut line) {
                        Ok(read) if read > 2 => head.push_str(&line),
                        _ => break,
                    }
                }
                let target = head
                    .lines()
                    .next()
                    .and_then(|line| line.split(' ').nth(1))
                    .unwrap_or("/")
                    .to_string();
                let cookies = head
                    .lines()
                    .find_map(|line| {
                        let (name, value) = line.split_once(':')?;
                        name.eq_ignore_ascii_case("cookie")
                            .then(|| value.trim().to_string())
                    })
                    .unwrap_or_else(|| "none".into());
                let (set, title) = match target.strip_prefix("/set?v=") {
                    Some(value) => (
                        format!("Set-Cookie: who={value}; Path=/; Max-Age=3600\r\n"),
                        format!("set {value}"),
                    ),
                    None => (String::new(), cookies),
                };
                let body = format!("<!doctype html><title>{title}</title><p>{title}</p>");
                let mut writer = writer;
                let _ = write!(
                    writer,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nCache-Control: no-store\r\n{set}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    port
}

fn partitions(report: &mut Report) {
    let profile = std::env::temp_dir().join(format!(
        "velocity-netcheck-partitions-{}",
        std::process::id()
    ));
    let _ = std::fs::remove_dir_all(&profile);
    std::fs::create_dir_all(&profile).expect("a profile folder");
    let site = start_cookie_site();
    let rendering: Rc<dyn RenderingContext> = Rc::new(
        SoftwareRenderingContext::new(PhysicalSize {
            width: 640,
            height: 480,
        })
        .expect("a software rendering context"),
    );
    rendering
        .make_current()
        .expect("the rendering context made current");
    let servo = ServoBuilder::default()
        .opts(servo::Opts {
            config_dir: Some(profile.clone()),
            ..Default::default()
        })
        .event_loop_waker(Box::new(Waker(Arc::new(AtomicBool::new(false)))))
        .build();
    // A view of the site, in `partition` (`Some("")`: none), or private.
    let view = |partition: Option<&str>, private: bool, path: &str| {
        let delegate = Rc::new(Delegate::default());
        let webview = WebViewBuilder::new(&servo, rendering.clone())
            .delegate(delegate.clone())
            .private(private)
            .network_partition(partition.map(str::to_string))
            .url(url::Url::parse(&format!("http://127.0.0.1:{site}{path}")).expect("an address"))
            .build();
        spin(&servo, &|| delegate.complete.get(), Duration::from_secs(30));
        let title = delegate.title.borrow().clone().unwrap_or_default();
        (webview, title)
    };
    // Each sets its cookie...
    let setters: Vec<_> = [
        (Some("alpha"), false, "alpha"),
        (Some("beta"), false, "beta"),
        (None, false, "shared"),
        (None, true, "private"),
    ]
    .into_iter()
    .map(|(partition, private, value)| view(partition, private, &format!("/set?v={value}")))
    .collect();
    let set: Vec<_> = setters.iter().map(|(_, title)| title.clone()).collect();
    // ...and a new view of each kind is sent only its own.
    let (alpha, alpha_sent) = view(Some("alpha"), false, "/echo");
    let (beta, beta_sent) = view(Some("beta"), false, "/echo");
    let (shared, shared_sent) = view(None, false, "/echo");
    let (private, private_sent) = view(None, true, "/echo");
    report.check(
        "partitions_keep_their_cookies_apart",
        alpha_sent == "who=alpha"
            && beta_sent == "who=beta"
            && shared_sent == "who=shared"
            && private_sent == "who=private",
        format!(
            "set: {set:?}; then sent - alpha: {alpha_sent:?}, beta: {beta_sent:?}, shared: {shared_sent:?}, private: {private_sent:?}"
        ),
    );
    let (bad, bad_sent) = view(Some("../escape"), false, "/echo");
    report.check(
        "a_bad_partition_id_is_private_not_shared",
        bad_sent == "who=private" && !profile.join("escape").exists(),
        format!(
            "a view in partition \"../escape\" was sent {bad_sent:?}; a folder beside the partitions: {}",
            profile.join("escape").exists()
        ),
    );
    let stored = evaluate(
        &servo,
        &alpha,
        "localStorage.setItem('who', 'alpha'); localStorage.getItem('who')",
    );
    let (alpha_again, _) = view(Some("alpha"), false, "/echo");
    let read = |webview: &WebView| evaluate(&servo, webview, "String(localStorage.getItem('who'))");
    let (in_alpha, in_beta, in_shared) = (read(&alpha_again), read(&beta), read(&shared));
    report.check(
        "partitions_keep_their_local_storage_apart",
        stored == "alpha" && in_alpha == "alpha" && in_beta == "null" && in_shared == "null",
        format!(
            "stored in alpha: {stored:?}; read in another alpha view: {in_alpha:?}, in beta: {in_beta:?}, shared: {in_shared:?}"
        ),
    );
    // Private browsing forgotten (the last private window closed): a new
    // private view starts from nothing; the others keep theirs.
    let private_stored = evaluate(
        &servo,
        &private,
        "localStorage.setItem('who', 'private'); sessionStorage.setItem('who', 'private'); localStorage.getItem('who')",
    );
    let mut setters = setters;
    let private_setter = setters.pop();
    drop((private_setter, private, bad));
    spin_for(&servo, Duration::from_millis(500));
    servo.site_data_manager().velocity_forget_private();
    let (private_again, private_again_sent) = view(None, true, "/echo");
    let private_storage = evaluate(
        &servo,
        &private_again,
        "String(localStorage.getItem('who')) + ',' + String(sessionStorage.getItem('who'))",
    );
    let (shared_again, shared_again_sent) = view(None, false, "/echo");
    report.check(
        "private_browsing_is_forgotten_after_its_last_view",
        private_stored == "private"
            && private_again_sent == "none"
            && private_storage == "null,null"
            && shared_again_sent == "who=shared",
        format!(
            "stored in private: {private_stored:?}; after forgetting, a new private view was sent {private_again_sent:?} and reads storage {private_storage:?}; a shared view was sent {shared_again_sent:?}"
        ),
    );
    drop((
        setters,
        alpha,
        beta,
        shared,
        alpha_again,
        private_again,
        shared_again,
    ));
    // Servo stops when dropped, after its threads have written the profile.
    drop(servo);
    let jar = |folder: &std::path::Path| {
        std::fs::read_to_string(folder.join("cookie_jar.json")).unwrap_or_default()
    };
    let alpha_jar = jar(&profile.join("partitions").join("alpha"));
    let beta_jar = jar(&profile.join("partitions").join("beta"));
    let shared_jar = jar(&profile);
    // The jar keeps each cookie as its `name=value; ...` line.
    let has = |jar: &str, value: &str| jar.contains(&format!("who={value};"));
    report.check(
        "each_partition_keeps_its_cookies_in_its_folder",
        has(&alpha_jar, "alpha")
            && !has(&alpha_jar, "beta")
            && has(&beta_jar, "beta")
            && !has(&beta_jar, "alpha")
            && has(&shared_jar, "shared")
            && ["alpha", "beta", "private"]
                .iter()
                .all(|value| !has(&shared_jar, value)),
        format!(
            "cookie_jar.json - alpha: {} bytes, beta: {} bytes, shared: {} bytes; alpha's: {alpha_jar}",
            alpha_jar.len(),
            beta_jar.len(),
            shared_jar.len(),
        ),
    );
    let _ = std::fs::remove_dir_all(&profile);
}

fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    let mode = std::env::args().nth(1).unwrap_or_default();
    let started = Instant::now();
    let mut report = Report::default();
    match mode.as_str() {
        "online" => online(&mut report),
        "killswitch" => killswitch(&mut report),
        "routes" => routes(&mut report),
        "partitions" => partitions(&mut report),
        other => {
            eprintln!(
                "usage: velocity-servo-netcheck online|killswitch|routes|partitions (not {other:?})"
            );
            std::process::exit(2);
        }
    }
    println!(
        "== {mode}: {} checks, {} failed, {} ms ==",
        report.count,
        report.failed,
        started.elapsed().as_millis()
    );
    std::process::exit(if report.failed == 0 { 0 } else { 1 });
}
