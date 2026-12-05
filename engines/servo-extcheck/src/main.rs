//! Velocity on Servo: the browser's own extension runtime, end to end
//! (docs/SERVO-EXTENSIONS.md).
//!
//! A small extension (written to a folder here, Manifest V3, a background
//! service worker and a content script) is run the way the browser on Servo
//! is to run extensions:
//!
//! - its background in a view of its own, at the page the browser makes
//!   (`chrome-extension://<id>/_velocity/background.html`), served by the
//!   runtime's `resources::serve` through a `chrome-extension` handler;
//! - the `chrome` object (`api.js`) put into its page and into a site's
//!   page with Servo's `UserContentManager`, before the pages' own scripts;
//! - the bridge: a part's message is a `prompt()` the embedder answers at
//!   once, and the browser's messages to a part are run in its page;
//! - the runtime (`extensions::runtime::calls`) answering every message.
//!
//! The content script asks its background, which keeps what it was sent in
//! `chrome.storage.local` and answers; the content script reads that
//! storage too, as in Chrome (on Servo it runs in the page's world: the
//! user's choice, docs/SERVO-EXTENSIONS.md). Each check is printed as "pass/FAIL
//! name: detail"; the exit code says whether all passed.

use std::cell::{Cell, RefCell};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use dpi::PhysicalSize;
use serde_json::{Value, json};
use servo::{
    EmbedderControl, EventLoopWaker, JSValue, LoadStatus, RenderingContext, Servo, ServoBuilder,
    SimpleDialog, SoftwareRenderingContext, UserContentManager, UserScript, WebView,
    WebViewBuilder, WebViewDelegate, WebViewId,
};
use velocity_browser::extensions::manifest::Manifest;
use velocity_browser::extensions::runtime::access::Access;
use velocity_browser::extensions::runtime::calls::NetAction;
use velocity_browser::extensions::runtime::calls::{Caller, Extension, Runtime};
use velocity_browser::extensions::runtime::content_scripts::Injection;
use velocity_browser::extensions::runtime::dnr::{RequestInfo, ResourceType};
use velocity_browser::extensions::runtime::host::{ForBrowser, Host, PartIo};
use velocity_browser::extensions::runtime::messaging::{Endpoint, Place};
use velocity_browser::extensions::runtime::resources::{Body, Initiator, serve_as};
use velocity_browser::extensions::runtime::tabs::{TabInfo, WindowsOfCaller};
use velocity_browser::extensions::store::Wanted;

mod real;

const ID: &str = "abcdefghijklmnopabcdefghijklmnop";
/// What a bridge prompt of the extension's parts starts with.
const MARK: &str = "\u{1}velocity-ext\n";
const API: &str = include_str!("../../../src/extensions/runtime/api.js");

const MANIFEST: &str = r#"{
  "manifest_version": 3,
  "name": "Velocity check",
  "version": "1.0",
  "permissions": ["storage", "declarativeNetRequest"],
  "host_permissions": ["http://127.0.0.1/*"],
  "background": { "service_worker": "bg.js" },
  "content_scripts": [{ "matches": ["http://127.0.0.1/*"], "js": ["content.js"] }],
  "declarative_net_request": { "rule_resources": [{ "id": "rules", "enabled": true, "path": "rules.json" }] },
  "web_accessible_resources": [{ "resources": ["surrogate.js"], "matches": ["<all_urls>"] }]
}"#;

/// The extension's network rules: a script blocked, one replaced by the
/// extension's own, and a tracking parameter taken out of an address.
const RULES: &str = r#"[
  { "id": 1, "action": { "type": "block" }, "condition": { "urlFilter": "/blocked.js" } },
  { "id": 2, "action": { "type": "redirect", "redirect": { "extensionPath": "/surrogate.js" } },
    "condition": { "urlFilter": "/redirect-me.js" } },
  { "id": 3, "action": { "type": "redirect",
      "redirect": { "transform": { "queryTransform": { "removeParams": ["utm_source"] } } } },
    "condition": { "urlFilter": "/echo?*utm_source=" } }
]"#;

const BACKGROUND: &str = r#"
chrome.runtime.onMessage.addListener((message, sender, sendResponse) => {
  chrome.storage.local
    .set({ got: message })
    .then(() => chrome.storage.local.get("got"))
    .then((items) => sendResponse({ ok: true, stored: items.got, tab: sender.tab ? sender.tab.id : null }))
    .catch((error) => sendResponse({ ok: false, error: String(error) }));
  return true;
});
document.title = "background ready " + typeof self.skipWaiting;
"#;

const CONTENT: &str = r#"
chrome.runtime.sendMessage({ hello: 1 }).then(
  (answer) => { document.title = "answered " + JSON.stringify(answer); },
  (error) => { document.title = "error " + error.message; }
);
chrome.storage.local.get("got").then(
  () => { window.__storage = "had it"; },
  (error) => { window.__storage = "refused: " + error.message; }
);
"#;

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

/// What the extensions' network rules do with a request.
type NetRules = Rc<dyn Fn(&RequestInfo) -> Option<NetAction>>;

/// A web of the check's own: the answer (status, type, body) for an
/// address, so that no request leaves the machine.
type Web = Rc<dyn Fn(&url::Url) -> Option<(u16, &'static str, String)>>;

/// A view's events, and the bridge messages of its parts.
#[derive(Default)]
struct Delegate {
    complete: Cell<bool>,
    title: RefCell<Option<String>>,
    messages: Rc<RefCell<Vec<(WebViewId, String)>>>,
    /// The tab the view is, and the extensions' rules for its requests.
    net_rules: Option<(u64, NetRules)>,
    /// What answers the requests the rules let through, if not the network.
    web: Option<Web>,
}

/// Is `url` on another site than `page`: their hosts' last two labels
/// differ (enough for the check's own addresses).
fn third_party(url: &url::Url, page: Option<&str>) -> bool {
    let site = |host: &str| {
        let labels: Vec<&str> = host.rsplit('.').take(2).collect();
        labels.join(".")
    };
    match (url.host_str(), page) {
        (Some(host), Some(page)) => site(host) != site(page),
        _ => false,
    }
}

/// The rules' type of a request, from what Servo says of it.
fn resource_type(request: &servo::WebResourceRequest) -> ResourceType {
    if request.is_for_main_frame {
        return ResourceType::MainFrame;
    }
    match format!("{:?}", request.destination)
        .to_ascii_lowercase()
        .as_str()
    {
        "document" | "iframe" | "frame" => ResourceType::SubFrame,
        "script" | "worker" | "sharedworker" | "serviceworker" | "audioworklet"
        | "paintworklet" => ResourceType::Script,
        "style" | "xslt" => ResourceType::Stylesheet,
        "image" => ResourceType::Image,
        "font" => ResourceType::Font,
        "audio" | "video" | "track" => ResourceType::Media,
        "object" | "embed" => ResourceType::Object,
        "report" => ResourceType::CspReport,
        "none" | "" => match request.url.scheme() {
            "ws" | "wss" => ResourceType::WebSocket,
            _ => ResourceType::XmlHttpRequest,
        },
        _ => ResourceType::Other,
    }
}

impl WebViewDelegate for Delegate {
    fn load_web_resource(&self, _webview: WebView, load: servo::WebResourceLoad) {
        let request = &load.request;
        let url = request.url.clone().into_url();
        let answer_from_web = |load: servo::WebResourceLoad| {
            let Some((status, kind, body)) = self.web.as_ref().and_then(|web| web(&url)) else {
                return;
            };
            let mut headers = http::HeaderMap::new();
            headers.insert(
                http::header::CONTENT_TYPE,
                http::HeaderValue::from_static(kind),
            );
            let mut response = load.intercept(
                servo::WebResourceResponse::new(url.clone())
                    .status_code(http::StatusCode::from_u16(status).unwrap_or_default())
                    .headers(headers),
            );
            response.send_body_data(body.into_bytes());
            response.finish();
        };
        let Some((tab, rules)) = &self.net_rules else {
            answer_from_web(load);
            return;
        };
        let initiator = request
            .referrer_url
            .as_ref()
            .and_then(|referrer| referrer.host_str().map(str::to_string));
        let info = RequestInfo {
            url: &url,
            method: request.method.as_str(),
            resource_type: resource_type(request),
            initiator: initiator.as_deref(),
            third_party: !request.is_for_main_frame && third_party(&url, initiator.as_deref()),
            tab: Some(*tab),
        };
        let action = rules(&info);
        let (status, headers) = match action {
            None => {
                answer_from_web(load);
                return;
            }
            Some(NetAction::Block) => (http::StatusCode::FORBIDDEN, http::HeaderMap::new()),
            Some(NetAction::Redirect(to)) => {
                let mut headers = http::HeaderMap::new();
                let Ok(location) = http::HeaderValue::from_str(&to) else {
                    return;
                };
                headers.insert(http::header::LOCATION, location);
                headers.insert(
                    "x-velocity-internal-redirect",
                    http::HeaderValue::from_static("1"),
                );
                (http::StatusCode::TEMPORARY_REDIRECT, headers)
            }
        };
        let response = load.intercept(
            servo::WebResourceResponse::new(url)
                .status_code(status)
                .headers(headers),
        );
        response.finish();
    }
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
    fn show_console_message(
        &self,
        webview: WebView,
        level: servo::ConsoleLogLevel,
        message: String,
    ) {
        let url = webview.url().map(String::from).unwrap_or_default();
        eprintln!("console {level:?} {url}: {message}");
    }
    fn show_embedder_control(&self, webview: WebView, control: EmbedderControl) {
        if let EmbedderControl::SimpleDialog(SimpleDialog::Prompt(prompt)) = control {
            if let Some(message) = prompt.message().strip_prefix(MARK) {
                self.messages
                    .borrow_mut()
                    .push((webview.id(), message.to_string()));
            }
            // Answered at once: nobody is to see it.
            prompt.dismiss();
        }
    }
}

/// `chrome-extension://`: the runtime's answer for the extension's files.
struct ExtensionFiles {
    id: String,
    manifest: serde_json::Map<String, Value>,
    files: PathBuf,
}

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
        let path = url.path().trim_start_matches('/').to_string();
        // Only the extension itself loads its files in this check.
        let answer = match serve_as(
            &self.id,
            &self.manifest,
            &self.files,
            &path,
            &Initiator::Itself,
        ) {
            Ok(served) => served,
            Err(refused) => {
                return Box::pin(std::future::ready(Response::network_error(
                    NetworkError::ResourceLoadError(format!("{refused:?}")),
                )));
            }
        };
        let bytes = match answer.body {
            Body::Generated(text) => text.into_bytes(),
            Body::File(path) => std::fs::read(path).unwrap_or_default(),
        };
        let mut response = Response::new(url, ResourceFetchTiming::new(request.timing_type()));
        *response.body.lock() = ResponseBody::Done(bytes);
        response.headers.insert(
            http::header::CONTENT_TYPE,
            http::HeaderValue::from_static(answer.mime),
        );
        for (name, value) in answer.headers {
            if let Ok(value) = http::HeaderValue::from_str(&value) {
                response.headers.insert(name, value);
            }
        }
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

/// The script put into a part's page before its own: the bridge, the
/// extension's facts, then `api.js` (and, for a content script, the
/// content script once the page's document is parsed).
fn part_script(manifest: &str, content: Option<&str>) -> String {
    let mark = serde_json::to_string(MARK).expect("a string");
    let mut script = format!(
        r#"(() => {{
  const send = window.prompt.bind(window);
  let deliver = null;
  window.__velocityExtensionTransport = {{
    send(message) {{ send({mark} + JSON.stringify(message)); }},
    onMessage(fn) {{ deliver = fn; }},
  }};
  Object.defineProperty(window, "__velocityExtDeliver", {{ value: (message) => deliver && deliver(message) }});
  window.__velocityExtensionId = {id};
  window.__velocityExtensionManifest = {manifest};
}})();
"#,
        id = serde_json::to_string(ID).expect("a string"),
    );
    script.push_str(API);
    if let Some(content) = content {
        script.push_str(&format!(
            "\nif (document.readyState === 'loading') document.addEventListener('DOMContentLoaded', () => {{ {content} }}); else {{ {content} }}\n"
        ));
    }
    script
}

/// A site: any request gets a small page.
fn start_site() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the site");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let Ok(clone) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(clone);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                    line.clear();
                }
                let page = "<!doctype html><meta charset=utf-8><title>site</title><p>site</p>";
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{page}",
                    page.len()
                );
            });
        }
    });
    port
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
    let start = Instant::now();
    while answer.borrow().is_none() && start.elapsed() < Duration::from_secs(20) {
        servo.spin_event_loop();
        std::thread::sleep(Duration::from_millis(2));
    }
    answer
        .borrow()
        .clone()
        .unwrap_or_else(|| "no answer".into())
}

fn write_extension(dir: &Path) {
    std::fs::create_dir_all(dir).expect("the extension's folder");
    for (name, text) in [
        ("manifest.json", MANIFEST),
        ("bg.js", BACKGROUND),
        ("content.js", CONTENT),
        ("rules.json", RULES),
        ("surrogate.js", "window.__surrogate = 1;"),
    ] {
        std::fs::write(dir.join(name), text).expect("an extension file");
    }
}

/// `velocity-servo-extcheck <folder>`: not a check - the background of the
/// extension in `<folder>` (an unpacked package), then its popup, are run on
/// Servo for a while, and what they ask of the browser, and what they get
/// refused, is printed. For trying real extensions out.
fn explore(folder: &Path) {
    let manifest_text =
        std::fs::read_to_string(folder.join("manifest.json")).expect("its manifest.json");
    let manifest = Manifest::parse(manifest_text.as_bytes()).expect("a manifest");
    let mut document = manifest.document().clone();
    document.remove("key");
    let manifest_json = Value::Object(document.clone()).to_string();
    let data = std::env::temp_dir().join(format!("velocity-extexplore-{}", std::process::id()));
    let access = Access::of(&manifest, None, false);
    let mut runtime = Runtime::default();
    runtime.add(Extension::new(
        ID.into(),
        folder.to_path_buf(),
        data.clone(),
        manifest,
        access,
    ));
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
    let mut protocols = servo::protocol_handler::ProtocolRegistry::default();
    protocols
        .register(
            "chrome-extension",
            ExtensionFiles {
                id: ID.into(),
                manifest: document.clone(),
                files: folder.to_path_buf(),
            },
        )
        .expect("chrome-extension is not a scheme Servo keeps");
    let servo = ServoBuilder::default()
        .protocol_registry(protocols)
        .event_loop_waker(Box::new(Waker(Arc::new(AtomicBool::new(false)))))
        .build();
    let messages: Rc<RefCell<Vec<(WebViewId, String)>>> = Rc::default();
    let open = |path: &str| {
        let address = format!("chrome-extension://{ID}/{path}");
        let scripts = Rc::new(UserContentManager::new(&servo));
        scripts.add_script(Rc::new(UserScript::new(
            part_script(&manifest_json, None),
            None,
        )));
        let events = Rc::new(Delegate {
            messages: messages.clone(),
            ..Delegate::default()
        });
        let view = WebViewBuilder::new(&servo, rendering.clone())
            .delegate(events.clone())
            .user_content_manager(scripts)
            .url(url::Url::parse(&address).expect("an address"))
            .build();
        (view, events, address)
    };
    let windows = WindowsOfCaller {
        current: Some(1),
        last_focused: Some(1),
    };
    // Each part: its view, its events, who it is to the runtime, its name.
    let mut parts: Vec<(WebView, Rc<Delegate>, Caller, &str)> = Vec::new();
    if let Some(path) = velocity_browser::extensions::runtime::resources::background_path(&document)
    {
        let (view, events, address) = open(&path);
        let endpoint = Endpoint {
            extension: ID.into(),
            place: Place::Background,
        };
        runtime.part_started(endpoint.clone());
        parts.push((
            view,
            events,
            Caller {
                endpoint,
                url: address,
                windows,
            },
            "background",
        ));
    }
    // Its popup, once the background had a moment, as a click on its
    // button would open it.
    let popup_path = document
        .get("action")
        .or_else(|| document.get("browser_action"))
        .and_then(|action| action.get("default_popup"))
        .and_then(Value::as_str)
        .map(|path| path.trim_start_matches('/').to_string());
    let tabs = vec![TabInfo {
        id: 1,
        window_id: 1,
        url: "https://www.youtube.com/watch?v=1".into(),
        title: "YouTube".into(),
        active: true,
        ..TabInfo::default()
    }];
    let mut asked: std::collections::BTreeMap<String, (usize, Vec<String>)> = Default::default();
    let start = Instant::now();
    let mut popup_opened = false;
    let mut popup_scripted = false;
    while start.elapsed() < Duration::from_secs(20) {
        servo.spin_event_loop();
        if !popup_opened && start.elapsed() > Duration::from_secs(5) {
            popup_opened = true;
            if let Some(path) = &popup_path {
                let (view, events, address) = open(path);
                let endpoint = Endpoint {
                    extension: ID.into(),
                    place: Place::Page(2),
                };
                runtime.part_started(endpoint.clone());
                parts.push((
                    view,
                    events,
                    Caller {
                        endpoint,
                        url: address,
                        windows,
                    },
                    "popup",
                ));
            }
        }
        // A script for the popup (EXPLORE_POPUP_SCRIPT), run once it had a
        // moment: a click on one of its switches, say.
        if !popup_scripted && start.elapsed() > Duration::from_secs(9) {
            popup_scripted = true;
            if let (Ok(script), Some((view, ..))) = (
                std::env::var("EXPLORE_POPUP_SCRIPT"),
                parts.iter().find(|(_, _, _, name)| *name == "popup"),
            ) {
                view.evaluate_javascript(script, |result| {
                    println!("the popup's script: {result:?}");
                });
            }
        }
        let pending: Vec<_> = messages.borrow_mut().drain(..).collect();
        for (from, text) in pending {
            let Ok(message) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let Some((_, _, caller, name)) = parts.iter().find(|(view, ..)| view.id() == from)
            else {
                continue;
            };
            let method = message["method"]
                .as_str()
                .or_else(|| message["type"].as_str())
                .unwrap_or("?");
            let entry = asked.entry(format!("{name} {method}")).or_default();
            entry.0 += 1;
            let effects = runtime.from_part(caller, &message, &tabs);
            for (to, out) in &effects.send {
                if out["type"] == "error" {
                    entry
                        .1
                        .push(out["message"].as_str().unwrap_or_default().to_string());
                }
                if let Some((view, ..)) = parts
                    .iter()
                    .find(|(_, _, caller, _)| caller.endpoint == *to)
                {
                    view.evaluate_javascript(format!("window.__velocityExtDeliver({out})"), |_| {});
                }
            }
            for request in effects.requests {
                println!("the browser would be asked to: {:?}", request.request);
                // The user says yes to what an extension asks.
                if matches!(
                    request.request,
                    velocity_browser::extensions::runtime::calls::Request::AskPermissions(_)
                ) {
                    let answered = runtime.permission_decision(&request, true);
                    for (to, out) in &answered.send {
                        if let Some((view, ..)) = parts
                            .iter()
                            .find(|(_, _, caller, _)| caller.endpoint == *to)
                        {
                            view.evaluate_javascript(
                                format!("window.__velocityExtDeliver({out})"),
                                |_| {},
                            );
                        }
                    }
                }
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    for (view, events, caller, name) in &parts {
        let shown = evaluate(
            &servo,
            view,
            "(document.body ? document.body.innerText : '').replace(/\\s+/g, ' ').slice(0, 300)",
        );
        println!(
            "{name} {}: title {:?}; it shows: {shown}",
            caller.url,
            events.title.borrow()
        );
    }
    if let Some(extension) = runtime.extensions.get(ID) {
        println!(
            "registered content scripts: {}",
            extension.scripts.get(&Value::Null)
        );
    }
    for (method, (count, errors)) in &asked {
        let refused = if errors.is_empty() {
            String::new()
        } else {
            format!(" - refused: {errors:?}")
        };
        println!("asked {method} x{count}{refused}");
    }
    drop(parts);
    drop(servo);
    let _ = std::fs::remove_dir_all(&data);
}

/// What the host asks of the engine, kept until the check's loop does it
/// (as the engine's layer does it from its own event loop).
#[derive(Default)]
struct Asked {
    deliver: Vec<(Endpoint, Value)>,
    start: Vec<(String, String)>,
    stop: Vec<String>,
    inject: Vec<(u64, u64, Vec<(String, Injection)>)>,
}

struct Parts(Rc<RefCell<Asked>>);

impl PartIo for Parts {
    fn deliver(&self, to: &Endpoint, message: &Value) {
        self.0
            .borrow_mut()
            .deliver
            .push((to.clone(), message.clone()));
    }
    fn start_background(&self, extension: &str, url: &str) {
        self.0
            .borrow_mut()
            .start
            .push((extension.to_string(), url.to_string()));
    }
    fn stop_background(&self, extension: &str) {
        self.0.borrow_mut().stop.push(extension.to_string());
    }
    fn inject(&self, tab: u64, frame: u64, _address: &str, injections: &[(String, Injection)]) {
        self.0
            .borrow_mut()
            .inject
            .push((tab, frame, injections.to_vec()));
    }
}

/// `velocity-servo-extcheck --host`: the same extension, run by the
/// browser's host of the runtime (`runtime::host`) through an engine layer
/// as small as the browser's is to be: the host starts the background,
/// puts the content script into the site's page, carries the messages, and
/// stops the background when the extension is turned off.
fn host_check(report: &mut Report) {
    let root = std::env::temp_dir().join(format!("velocity-exthost-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let files = root.join("files");
    write_extension(&files);
    let manifest = Manifest::parse(MANIFEST.as_bytes()).expect("the manifest");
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
    let mut protocols = servo::protocol_handler::ProtocolRegistry::default();
    protocols
        .register(
            "chrome-extension",
            ExtensionFiles {
                id: ID.into(),
                manifest: manifest.document().clone(),
                files: files.clone(),
            },
        )
        .expect("chrome-extension is not a scheme Servo keeps");
    let servo = ServoBuilder::default()
        .protocol_registry(protocols)
        .event_loop_waker(Box::new(Waker(Arc::new(AtomicBool::new(false)))))
        .build();
    let messages: Rc<RefCell<Vec<(WebViewId, String)>>> = Rc::default();
    let manifest_json = MANIFEST.replace('\n', " ");
    let view = |address: &str| {
        let scripts = Rc::new(UserContentManager::new(&servo));
        scripts.add_script(Rc::new(UserScript::new(
            part_script(&manifest_json, None),
            None,
        )));
        let delegate = Rc::new(Delegate {
            messages: messages.clone(),
            ..Delegate::default()
        });
        let webview = WebViewBuilder::new(&servo, rendering.clone())
            .delegate(delegate.clone())
            .user_content_manager(scripts)
            .url(url::Url::parse(address).expect("an address"))
            .build();
        (webview, delegate)
    };

    let asked: Rc<RefCell<Asked>> = Rc::default();
    let host = Rc::new(RefCell::new(Host::new(
        Box::new(Parts(asked.clone())),
        root.join("data"),
    )));
    let mut wanted = Wanted {
        id: ID.into(),
        directory: "1.0_0".into(),
        path: files.clone(),
        enabled: true,
        options_page: None,
        popup_page: None,
    };
    let not_loaded = host
        .borrow_mut()
        .sync(std::slice::from_ref(&wanted), &|_| false);
    // The views of the parts, by who they are to the runtime.
    let mut views: Vec<(Endpoint, WebView, Rc<Delegate>, String)> = Vec::new();
    let site = start_site();
    let page_url = format!("http://127.0.0.1:{site}/page");
    let content_part = Endpoint {
        extension: ID.into(),
        place: Place::ContentScript { tab: 1, frame: 0 },
    };
    let mut tab_opened = false;
    let mut injected: Vec<String> = Vec::new();
    let mut stopped = Vec::new();
    let started = Instant::now();
    let answered = |views: &[(Endpoint, WebView, Rc<Delegate>, String)]| {
        views
            .iter()
            .find(|(part, ..)| *part == content_part)
            .and_then(|(_, _, events, _)| events.title.borrow().clone())
            .filter(|title| title.starts_with("answered") || title.starts_with("error"))
    };
    let mut settle: Option<Instant> = None;
    while settle.is_none_or(|since| since.elapsed() < Duration::from_secs(2))
        && started.elapsed() < Duration::from_secs(60)
    {
        if settle.is_none() && answered(&views).is_some() {
            settle = Some(Instant::now());
        }
        servo.spin_event_loop();
        // What the host asked of the engine.
        let mut work = std::mem::take(&mut *asked.borrow_mut());
        for (extension, url) in work.start.drain(..) {
            let (webview, events) = view(&url);
            let part = Endpoint {
                extension,
                place: Place::Background,
            };
            host.borrow_mut().part_started(part.clone());
            views.push((part, webview, events, url));
        }
        for (tab, frame, injections) in work.inject.drain(..) {
            let Some((_, webview, ..)) = views.iter().find(|(part, ..)| {
                matches!(part.place, Place::ContentScript { tab: t, frame: f } if t == tab && f == frame)
            }) else {
                continue;
            };
            for (extension, injection) in injections {
                host.borrow_mut().part_started(Endpoint {
                    extension,
                    place: Place::ContentScript { tab, frame },
                });
                for path in &injection.js {
                    injected.push(path.clone());
                    let text = std::fs::read_to_string(files.join(path)).unwrap_or_default();
                    webview.evaluate_javascript(text, |_| {});
                }
            }
        }
        for (to, message) in work.deliver.drain(..) {
            if let Some((_, webview, ..)) = views.iter().find(|(part, ..)| *part == to) {
                webview
                    .evaluate_javascript(format!("window.__velocityExtDeliver({message})"), |_| {});
            }
        }
        for extension in work.stop.drain(..) {
            views.retain(|(part, ..)| {
                !(part.extension == extension && part.place == Place::Background)
            });
            stopped.push(extension);
        }
        // The site's tab, once the background is up.
        let background_ready = views.iter().any(|(part, _, events, _)| {
            part.place == Place::Background
                && events
                    .title
                    .borrow()
                    .as_deref()
                    .is_some_and(|title| title.starts_with("background ready"))
        });
        if background_ready && !tab_opened {
            tab_opened = true;
            host.borrow_mut().set_tabs(vec![TabInfo {
                id: 1,
                window_id: 1,
                url: page_url.clone(),
                title: "site".into(),
                active: true,
                ..TabInfo::default()
            }]);
            host.borrow_mut().window_focused(Some(1));
            let (webview, events) = view(&page_url);
            views.push((content_part.clone(), webview, events, page_url.clone()));
        }
        // Its document has loaded: the host is told, and puts in what goes
        // there.
        if let Some((_, _, events, _)) = views.iter().find(|(part, ..)| *part == content_part)
            && events.complete.get()
            && injected.is_empty()
            && asked.borrow().inject.is_empty()
        {
            events.complete.set(false);
            host.borrow_mut().document_started(1, 0, &page_url);
        }
        // Each part's messages, as the part they came through.
        let pending: Vec<_> = messages.borrow_mut().drain(..).collect();
        for (from, text) in pending {
            let Some((part, _, _, url)) =
                views.iter().find(|(_, webview, ..)| webview.id() == from)
            else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            let (part, url) = (part.clone(), url.clone());
            let out = host.borrow_mut().message(&part, &url, &message);
            for pending in out.requests {
                host.borrow_mut()
                    .done(&pending, Err("not in this check".into()));
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    report.check(
        "the_host_runs_the_enabled_extension_s_background",
        not_loaded.is_empty()
            && views.iter().any(|(part, _, _, url)| {
                part.place == Place::Background
                    && *url == format!("chrome-extension://{ID}/_velocity/background.html")
            }),
        format!(
            "not loaded: {not_loaded:?}; views: {:?}",
            views
                .iter()
                .map(|(part, _, _, url)| (&part.place, url))
                .collect::<Vec<_>>()
        ),
    );
    let title = answered(&views).unwrap_or_default();
    report.check(
        "the_host_puts_in_the_content_script_and_carries_its_message",
        injected == ["content.js"]
            && title == r#"answered {"ok":true,"stored":{"hello":1},"tab":1}"#,
        format!("injected {injected:?}; the site's title {title:?}"),
    );
    let stored = std::fs::read_to_string(root.join("data").join(ID).join("storage-local.json"))
        .unwrap_or_default();
    report.check(
        "the_host_keeps_the_extension_s_storage_in_its_folder",
        serde_json::from_str::<Value>(&stored).is_ok_and(|v| v == json!({"got": {"hello": 1}})),
        format!("data/<id>/storage-local.json: {stored:?}"),
    );
    // The extension's network rules, on a page of a site.
    let rules_site = start_rules_site();
    let rules_page = format!("http://127.0.0.1:{rules_site}/rules-page");
    host.borrow_mut().set_tabs(vec![
        TabInfo {
            id: 1,
            window_id: 1,
            url: page_url.clone(),
            ..TabInfo::default()
        },
        TabInfo {
            id: 2,
            window_id: 1,
            url: rules_page.clone(),
            active: true,
            ..TabInfo::default()
        },
    ]);
    let ruled = {
        let host = host.clone();
        let rules: NetRules =
            Rc::new(move |info: &RequestInfo| host.borrow_mut().net_request(info));
        let delegate = Rc::new(Delegate {
            net_rules: Some((2, rules)),
            ..Delegate::default()
        });
        let webview = WebViewBuilder::new(&servo, rendering.clone())
            .delegate(delegate.clone())
            .url(url::Url::parse(&rules_page).expect("an address"))
            .build();
        let waited = Instant::now();
        while !delegate.complete.get() && waited.elapsed() < Duration::from_secs(30) {
            servo.spin_event_loop();
            std::thread::sleep(Duration::from_millis(2));
        }
        let settle = Instant::now();
        while settle.elapsed() < Duration::from_secs(2) {
            servo.spin_event_loop();
            std::thread::sleep(Duration::from_millis(2));
        }
        let seen = evaluate(
            &servo,
            &webview,
            "JSON.stringify({blocked: window.__blocked || 0, original: window.__original || 0, surrogate: window.__surrogate || 0, plain: window.__plain || 0, echo: window.__echo || null})",
        );
        drop(webview);
        seen
    };
    let ruled_value: Value = serde_json::from_str(&ruled).unwrap_or(Value::Null);
    report.check(
        "an_extension_s_network_rules_block_and_redirect_on_servo",
        ruled_value
            == json!({"blocked": 0, "original": 0, "surrogate": 1, "plain": 1, "echo": "/echo?keep=1"}),
        format!(
            "on {rules_page}: {ruled} (blocked.js must not run; redirect-me.js is the extension's surrogate.js; utm_source is taken out of the fetch)"
        ),
    );
    // (What the host had for the parts since - the second tab's events -
    // is not this check's: only what comes after turning it off is.)
    asked.borrow_mut().deliver.clear();
    // Turned off: its background stops, its parts are no longer heard.
    wanted.enabled = false;
    host.borrow_mut()
        .sync(std::slice::from_ref(&wanted), &|_| false);
    for extension in std::mem::take(&mut asked.borrow_mut().stop) {
        views
            .retain(|(part, ..)| !(part.extension == extension && part.place == Place::Background));
        stopped.push(extension);
    }
    let heard = host.borrow_mut().message(
        &content_part,
        &page_url,
        &json!({"type": "call", "id": 99, "method": "runtime.sendMessage", "args": [{"again": 1}]}),
    );
    report.check(
        "a_turned_off_extension_stops_and_is_not_heard",
        stopped == [ID]
            && host.borrow_mut().running().count() == 0
            && heard == ForBrowser::default()
            && asked.borrow().deliver.is_empty(),
        format!(
            "stopped: {stopped:?}; running: {:?}; what a message got: {heard:?}",
            host.borrow_mut().running().collect::<Vec<_>>()
        ),
    );
    drop(views);
    drop(servo);
    let _ = std::fs::remove_dir_all(&root);
}

/// The site of the network rules check: a page whose scripts and fetch the
/// extension's rules act on; `/echo` answers with the address it was asked.
fn start_rules_site() -> u16 {
    let listener = TcpListener::bind("127.0.0.1:0").expect("a port for the site");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || {
                let Ok(clone) = stream.try_clone() else {
                    return;
                };
                let mut reader = BufReader::new(clone);
                let mut first = String::new();
                let _ = reader.read_line(&mut first);
                let mut line = String::new();
                while reader.read_line(&mut line).is_ok_and(|read| read > 2) {
                    line.clear();
                }
                let target = first.split(' ').nth(1).unwrap_or("/").to_string();
                let (kind, body) = match target.split('?').next().unwrap_or("") {
                    "/rules-page" => (
                        "text/html",
                        "<!doctype html><meta charset=utf-8><title>rules</title>\
                         <script src=/blocked.js></script><script src=/redirect-me.js></script>\
                         <script src=/plain.js></script>\
                         <script>fetch('/echo?utm_source=x&keep=1').then(r => r.text()).then(t => { window.__echo = t; });</script>"
                            .to_string(),
                    ),
                    "/blocked.js" => ("text/javascript", "window.__blocked = 1;".into()),
                    "/redirect-me.js" => ("text/javascript", "window.__original = 1;".into()),
                    "/plain.js" => ("text/javascript", "window.__plain = 1;".into()),
                    "/echo" => ("text/plain", target.clone()),
                    _ => ("text/plain", String::new()),
                };
                let mut stream = stream;
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    port
}

fn main() {
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();
    if std::env::args().nth(1).as_deref() == Some("--host") {
        let started = Instant::now();
        let mut report = Report::default();
        host_check(&mut report);
        println!(
            "== extensions through the host: {} checks, {} failed, {} ms ==",
            report.count,
            report.failed,
            started.elapsed().as_millis()
        );
        std::process::exit(if report.failed == 0 { 0 } else { 1 });
    }
    if std::env::args().nth(1).as_deref() == Some("--real") {
        let args: Vec<String> = std::env::args().collect();
        let (Some(kind), Some(crx)) = (args.get(2), args.get(3)) else {
            eprintln!("velocity-servo-extcheck --real <ubol|signal-skip> <package.crx>");
            std::process::exit(2);
        };
        let started = Instant::now();
        let report = real::run(kind, Path::new(crx));
        println!(
            "== {kind} on Servo: {} checks, {} failed, {} ms ==",
            report.count,
            report.failed,
            started.elapsed().as_millis()
        );
        std::process::exit(if report.failed == 0 && report.count > 0 {
            0
        } else {
            1
        });
    }
    if let Some(folder) = std::env::args().nth(1) {
        explore(Path::new(&folder));
        return;
    }
    let started = Instant::now();
    let mut report = Report::default();
    let root = std::env::temp_dir().join(format!("velocity-extcheck-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (files, data) = (root.join("files"), root.join("data"));
    write_extension(&files);

    let manifest = Manifest::parse(MANIFEST.as_bytes()).expect("the manifest");
    let document = manifest.document().clone();
    let access = Access::of(&manifest, None, false);
    let mut runtime = Runtime::default();
    runtime.add(Extension::new(
        ID.into(),
        files.clone(),
        data.clone(),
        manifest,
        access,
    ));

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
    let mut protocols = servo::protocol_handler::ProtocolRegistry::default();
    protocols
        .register(
            "chrome-extension",
            ExtensionFiles {
                id: ID.into(),
                manifest: document,
                files: files.clone(),
            },
        )
        .expect("chrome-extension is not a scheme Servo keeps");
    let servo = ServoBuilder::default()
        .protocol_registry(protocols)
        .event_loop_waker(Box::new(Waker(Arc::new(AtomicBool::new(false)))))
        .build();

    let messages: Rc<RefCell<Vec<(WebViewId, String)>>> = Rc::default();
    let manifest_json = MANIFEST.replace('\n', " ");
    let view = |address: &str, content: Option<&str>| {
        let scripts = Rc::new(UserContentManager::new(&servo));
        scripts.add_script(Rc::new(UserScript::new(
            part_script(&manifest_json, content),
            None,
        )));
        let delegate = Rc::new(Delegate {
            messages: messages.clone(),
            ..Delegate::default()
        });
        let webview = WebViewBuilder::new(&servo, rendering.clone())
            .delegate(delegate.clone())
            .user_content_manager(scripts)
            .url(url::Url::parse(address).expect("an address"))
            .build();
        (webview, delegate)
    };

    let background_url = format!("chrome-extension://{ID}/_velocity/background.html");
    let background_part = Endpoint {
        extension: ID.into(),
        place: Place::Background,
    };
    runtime.part_started(background_part.clone());
    let (background, background_events) = view(&background_url, None);

    let site = start_site();
    let page_url = format!("http://127.0.0.1:{site}/page");
    let content_part = Endpoint {
        extension: ID.into(),
        place: Place::ContentScript { tab: 1, frame: 0 },
    };
    // Wait for the background, then open the site (its content script's
    // first message needs someone to answer).
    let ready = |events: &Delegate| {
        events
            .title
            .borrow()
            .as_deref()
            .is_some_and(|t| t.starts_with("background ready"))
    };
    let mut waited = Instant::now();
    while !ready(&background_events) && waited.elapsed() < Duration::from_secs(60) {
        servo.spin_event_loop();
        std::thread::sleep(Duration::from_millis(2));
    }
    let inside = evaluate(
        &servo,
        &background,
        "[document.readyState, typeof chrome, typeof self.skipWaiting, document.scripts.length, location.href, self.origin].join(' | ')",
    );
    eprintln!("the background page: {inside}");
    report.check(
        "the_background_runs_in_the_browser_s_page",
        ready(&background_events)
            && background_events.title.borrow().as_deref() == Some("background ready function"),
        format!(
            "{background_url}: title {:?} (\"function\": the worker's stand-ins came first)",
            background_events.title.borrow()
        ),
    );
    runtime.part_started(content_part.clone());
    // What goes into the site's page is the runtime's to say: its
    // declared (and registered) content scripts for that address.
    let injected = runtime.injections(1, &page_url, true, false);
    let content: String = injected
        .iter()
        .flat_map(|(_, injection)| injection.js.iter())
        .filter_map(|path| std::fs::read_to_string(files.join(path)).ok())
        .collect::<Vec<_>>()
        .join("\n;\n");
    report.check(
        "the_runtime_picks_the_site_s_content_scripts",
        injected.len() == 1
            && injected[0].1.js == ["content.js"]
            && content.contains("sendMessage"),
        format!("for {page_url}: {injected:?}"),
    );
    let (tab, tab_events) = view(&page_url, Some(&content));
    let tabs = vec![TabInfo {
        id: 1,
        window_id: 1,
        url: page_url.clone(),
        title: "site".into(),
        active: true,
        ..TabInfo::default()
    }];

    // The bridge: each part's message to the runtime, and what it answers
    // back into the parts' pages.
    let parts = [
        (
            background.id(),
            Caller {
                endpoint: background_part.clone(),
                url: background_url.clone(),
                windows: WindowsOfCaller {
                    current: Some(1),
                    last_focused: Some(1),
                },
            },
        ),
        (
            tab.id(),
            Caller {
                endpoint: content_part.clone(),
                url: page_url.clone(),
                windows: WindowsOfCaller {
                    current: Some(1),
                    last_focused: Some(1),
                },
            },
        ),
    ];
    let answered = || {
        tab_events
            .title
            .borrow()
            .as_deref()
            .is_some_and(|t| t.starts_with("answered") || t.starts_with("error"))
    };
    waited = Instant::now();
    let mut carried = 0;
    let mut settle: Option<Instant> = None;
    // Until the background has answered, and a little after, for what is
    // still on its way.
    while settle.is_none_or(|since| since.elapsed() < Duration::from_secs(2))
        && waited.elapsed() < Duration::from_secs(60)
    {
        if settle.is_none() && answered() {
            settle = Some(Instant::now());
        }
        servo.spin_event_loop();
        let pending: Vec<_> = messages.borrow_mut().drain(..).collect();
        for (from, text) in pending {
            let Some((_, caller)) = parts.iter().find(|(id, _)| *id == from) else {
                continue;
            };
            let Ok(message) = serde_json::from_str::<Value>(&text) else {
                continue;
            };
            carried += 1;
            let effects = runtime.from_part(caller, &message, &tabs);
            for (to, out) in effects.send {
                let target = if to == background_part {
                    &background
                } else if to == content_part {
                    &tab
                } else {
                    continue;
                };
                target.evaluate_javascript(format!("window.__velocityExtDeliver({out})"), |_| {});
            }
        }
        std::thread::sleep(Duration::from_millis(2));
    }
    let title = tab_events.title.borrow().clone().unwrap_or_default();
    report.check(
        "a_content_script_s_message_is_answered_by_the_background",
        title == r#"answered {"ok":true,"stored":{"hello":1},"tab":1}"#,
        format!("the site's title {title:?}; bridge messages carried: {carried}"),
    );
    let stored = std::fs::read_to_string(data.join("storage-local.json")).unwrap_or_default();
    report.check(
        "the_background_s_storage_is_kept_on_disk",
        serde_json::from_str::<Value>(&stored).is_ok_and(|v| v == json!({"got": {"hello": 1}})),
        format!("storage-local.json: {stored:?}"),
    );
    let storage = evaluate(&servo, &tab, "String(window.__storage)");
    report.check(
        "a_content_script_has_its_extension_s_storage",
        storage == "had it",
        format!("the content script's storage.local.get: {storage}"),
    );
    // The extension's own origin is named in its policy beside 'self': its
    // pages still run nothing else.
    evaluate(
        &servo,
        &background,
        "const s = document.createElement('script'); s.src = 'data:text/javascript,window.__foreign = 1'; document.head.appendChild(s); 'added'",
    );
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(2) {
        servo.spin_event_loop();
        std::thread::sleep(Duration::from_millis(2));
    }
    let foreign = evaluate(&servo, &background, "String(window.__foreign)");
    report.check(
        "the_extension_s_pages_run_no_foreign_script",
        foreign == "undefined",
        format!("a data: script added to the background page ran: {foreign}"),
    );
    let _ = tab_events.complete.get();

    drop((background, tab));
    drop(servo);
    let _ = std::fs::remove_dir_all(&root);
    println!(
        "== extensions: {} checks, {} failed, {} ms ==",
        report.count,
        report.failed,
        started.elapsed().as_millis()
    );
    std::process::exit(if report.failed == 0 { 0 } else { 1 });
}
