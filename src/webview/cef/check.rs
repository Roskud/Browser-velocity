//! `velocity --cef-check <FILE>`: CEF as the browser runs it, checked on
//! this machine (docs/CEF.md, stage 1).
//!
//! A window of the browser's (tao) with a page of CEF's in a child window,
//! the loop of the browser pumping CEF. The check loads a page from a server
//! of its own, reads its title, runs a script, lets the page start a
//! download that is saved where the check says (no dialog), resizes, hides
//! and shows the page, closes it and shuts CEF down. It writes a JSON report
//! and exits with 0 when every check passed.

use std::{
    cell::RefCell,
    io::{BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tao::{
    dpi::LogicalSize,
    event::{Event, StartCause},
    event_loop::{ControlFlow, EventLoopBuilder},
    platform::windows::WindowExtWindows,
    window::WindowBuilder,
};

use super::{
    view::{ContentView, DownloadOffer, Owner, Pixels, ViewEvent},
    RuntimeSettings,
};

const TITLE: &str = "Velocity CEF check";
const EVAL_TITLE: &str = "velocity: the script ran";
const FILE: &[u8] = b"velocity cef check: saved where the browser said\n";
/// A page of the browser's own, served on its own scheme.
const INTERNAL_PAGE: &str = "velocity-internal://localhost/pages/about.html";
const LIMIT: Duration = Duration::from_secs(90);

/// Requests that came to the server as to a proxy.
static PROXIED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Requests the content filter stopped.
static BLOCKED: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// A name nothing resolves: a page under it loads only through the proxy.
const PROXIED_URL: &str = "http://velocity-check.invalid/page";

/// A server for the page and the file (and a proxy for them).
fn serve() -> u16 {
    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("a local port");
    let port = listener.local_addr().expect("its address").port();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            // Chromium can open an idle connection before sending a request.
            std::thread::spawn(move || serve_request(stream));
        }
    });
    port
}

fn serve_request(mut stream: TcpStream) {
    let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
    let mut reader = BufReader::new(&mut stream);
    let mut line = String::new();
    if !matches!(reader.read_line(&mut line), Ok(n) if n > 0) {
        return;
    }
    loop {
        let mut header = String::new();
        match reader.read_line(&mut header) {
            Ok(n) if n > 2 => continue,
            Ok(1 | 2) => break,
            _ => return,
        }
    }
    let path = line.split_whitespace().nth(1).unwrap_or("/").to_string();
    // A proxy's request names the whole address.
    if path.starts_with("http://") {
        PROXIED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    }
    let (kind, extra, body): (&str, &str, Vec<u8>) = if path.starts_with("/file") {
        (
            "application/octet-stream",
            "Content-Disposition: attachment; filename=\"velocity-cef-check.bin\"\r\n",
            FILE.to_vec(),
        )
    } else {
        (
            "text/html; charset=utf-8",
            "",
            format!(
                "<!doctype html><html><head><meta charset=\"utf-8\"><title>{TITLE}</title></head><body><p>CEF</p><img src=\"http://ad.doubleclick.net/velocity-check.gif\" alt=\"\"><script>window.ipc.postMessage('velocity: hello from the page')</script></body></html>"
            )
            .into_bytes(),
        )
    };
    let head = format!(
        "HTTP/1.1 200 OK\r\nContent-Type: {kind}\r\n{extra}Content-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes());
    let _ = stream.write_all(&body);
}

/// Steps of the check, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Step {
    Loading,
    Script,
    Download,
    Internal,
    Finding,
    Closing,
    Done,
}

#[derive(Default)]
struct Found {
    created_ms: Option<u128>,
    title_ms: Option<u128>,
    script_ms: Option<u128>,
    loaded_status: Option<i32>,
    load_error: Option<String>,
    offers: u32,
    download_url: Option<String>,
    download_path: Option<PathBuf>,
    download_ms: Option<u128>,
    closed_ms: Option<u128>,
    ipc: Option<(String, bool, String)>,
    eval_json: Option<String>,
    internal_title: Option<String>,
    dialogs: u32,
    preference: Option<(bool, String)>,
    preference_facts: Option<Value>,
    preference_isolation: Option<Result<(), String>>,
    find_matches: Option<i32>,
    find_attempts: Vec<String>,
    page_text: Option<String>,
    devtools: Option<Result<String, String>>,
    private_title_ms: Option<u128>,
    private_error: Option<String>,
    private_policy_applied: bool,
    confirm_json: Option<String>,
    events: Vec<String>,
    popup_requested: bool,
    popup_loaded: bool,
    popup_script: Option<String>,
    popup_id: Option<String>,
    popup_storage: bool,
    early_close_wanted: u32,
    early_close_created: u32,
    early_close_closed: u32,
}

enum Wakeup {
    Pump(Duration),
}

/// Runs the check; the exit code of the program.
pub fn run(report: &Path) -> i32 {
    let chrome_style = std::env::var_os("VELOCITY_CEF_CHECK_CHROME").is_some();
    let started = Instant::now();
    let work = std::env::temp_dir().join(format!("velocity-cef-check-{}", std::process::id()));
    let downloads = work.join("downloads");
    let _ = std::fs::create_dir_all(&downloads);
    let port = serve();

    let event_loop = EventLoopBuilder::<Wakeup>::with_user_event().build();
    let proxy = event_loop.create_proxy();
    let proxy = std::sync::Mutex::new(proxy);
    let wake: super::Wake = Arc::new(move |delay| {
        if let Ok(proxy) = proxy.lock() {
            let _ = proxy.send_event(Wakeup::Pump(delay));
        }
    });
    match super::start(
        &RuntimeSettings {
            data_dir: work.join("profile"),
            locale: "en-US".into(),
            // As the browser starts the engine in front of its gateway: here
            // the check's own server is the gateway.
            switches: crate::webview::args::build_browser_args(
                &crate::webview::args::BrowserArgsConfig {
                    network: crate::webview::args::NetworkMode::Gateway { port },
                    webrtc: crate::settings::WebRtcPolicy::DisableNonProxiedUdp,
                    kill_switch: true,
                    hardware_acceleration: true,
                },
            )
            .map(|args| crate::webview::args::split_browser_args(&args))
            .unwrap_or_default(),
        },
        wake,
    ) {
        Ok(()) => {}
        Err(err) => {
            write_report(report, &Found::default(), Some(&err.to_string()), started);
            return 1;
        }
    };

    let window = match WindowBuilder::new()
        .with_title(TITLE)
        .with_inner_size(LogicalSize::new(900.0, 640.0))
        .build(&event_loop)
    {
        Ok(window) => window,
        Err(err) => {
            write_report(report, &Found::default(), Some(&err.to_string()), started);
            return 1;
        }
    };
    let scale = window.scale_factor();
    let layout = crate::browser::layout::Rect {
        x: 0.0,
        y: 40.0,
        width: 900.0,
        height: 600.0,
    };

    let found = Rc::new(RefCell::new(Found::default()));
    let events: Rc<RefCell<Vec<ViewEvent>>> = Rc::default();
    let owner = {
        let events = events.clone();
        let found = found.clone();
        let downloads = downloads.clone();
        Owner {
            events: Box::new(move |event| events.borrow_mut().push(event)),
            download_path: Box::new(move |offer: &DownloadOffer| {
                found.borrow_mut().offers += 1;
                let name = Path::new(&offer.suggested_name)
                    .file_name()
                    .map(|name| name.to_owned())
                    .unwrap_or_else(|| "download".into());
                // A folder selected through CLI/settings may use forward
                // slashes. Exercise that boundary with the real CEF download.
                let path = downloads.join(name).to_string_lossy().replace('\\', "/");
                let target = crate::downloads::DownloadTarget::selected(PathBuf::from(path));
                super::view::DownloadDecision::Save(target)
            }),
            navigation: Box::new(|_| true),
            shortcuts: Box::new(|_| false),
            net: Arc::new(super::view::NetPolicy {
                filter: Some(Arc::new(crate::privacy::FilterShared::default())),
                blocked: Some(Box::new(|request| {
                    if request.url.contains("doubleclick.net") {
                        BLOCKED.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    }
                })),
                ..Default::default()
            }),
            adopt_popup: None,
        }
    };
    let url = format!("http://127.0.0.1:{port}/page");
    let context = match super::context::Context::new(&super::context::ContextSpec {
        data_dir: Some(work.join("profile").join("check")),
        languages: "en-US,en".into(),
        webrtc_policy: "default".into(),
    }) {
        Ok(context) => context,
        Err(err) => {
            write_report(report, &found.borrow(), Some(&err.to_string()), started);
            super::stop();
            return 1;
        }
    };
    let preference_peer = super::context::Context::new(&super::context::ContextSpec {
        data_dir: Some(work.join("profile").join("preference-peer")),
        languages: "en-US,en".into(),
        webrtc_policy: "default".into(),
    })
    .ok();
    let preference_peer_ready = Rc::new(std::cell::Cell::new(false));
    if let Some(peer) = &preference_peer {
        let ready = preference_peer_ready.clone();
        peer.when_ready(move |_| ready.set(true));
    }
    let view = ContentView::create_with(
        window.hwnd(),
        Pixels::from_layout(layout, scale),
        &url,
        &context,
        owner,
        super::view::Options {
            chrome_style,
            ..Default::default()
        },
    );
    let mut early_closed = check_early_close(&window, &context, &found, chrome_style);

    // Optional real-extension probe: use the production popup factory, not
    // a bare CEF view. The caller supplies an extension loaded into this
    // isolated run; no extension from the user's profile is modified.
    let popup_events = Rc::new(RefCell::new(Vec::new()));
    let popup_result: Arc<std::sync::Mutex<Option<String>>> = Arc::default();
    let mut popup = std::env::var("VELOCITY_CEF_CHECK_POPUP")
        .ok()
        .and_then(|url| {
            use crate::webview::host;
            found.borrow_mut().popup_requested = true;
            found.borrow_mut().popup_id =
                crate::extensions::id::extension_of_url(&url).map(str::to_string);
            let mut net = host::NetContext::new(
                "popup-check",
                work.join("popup-check"),
                String::new(),
                None,
                true,
            );
            let events = popup_events.clone();
            host::create_extension_popup_view(
                &host::Parent { window: &window },
                &mut net,
                host::ExtensionPopupSpec {
                    id: 100,
                    url,
                    bounds: layout,
                    appearance: host::Appearance {
                        theme: crate::settings::Theme::Light,
                        website_theme: Default::default(),
                        dark: false,
                    },
                    devtools: false,
                    general_autofill: false,
                    password_autosave: false,
                    download_dir: downloads.clone(),
                    windows: false,
                },
                host::ViewSink::new(move |event| events.borrow_mut().push(event)),
            )
            .map_err(|err| tracing::error!(%err, "extension popup probe creation failed"))
            .ok()
        });

    // A private context, kept in memory, whose every request goes through
    // the server as through the gateway.
    let private_events: Rc<RefCell<Vec<ViewEvent>>> = Rc::default();
    let private_view = super::context::Context::new(&super::context::ContextSpec {
        data_dir: None,
        languages: "en-US,en".into(),
        webrtc_policy: "disable_non_proxied_udp".into(),
    })
    .ok()
    .map(|private| {
        let private = Rc::new(private);
        let ready = private.clone();
        let facts = found.clone();
        private.when_ready(move |result| {
            facts.borrow_mut().private_policy_applied = result.is_ok()
                && ready.preference("webrtc.ip_handling_policy")
                    == Some(json!("disable_non_proxied_udp"));
        });
        let events = private_events.clone();
        let view = ContentView::create_with(
            window.hwnd(),
            Pixels::from_layout(
                crate::browser::layout::Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 300.0,
                    height: 40.0,
                },
                scale,
            ),
            PROXIED_URL,
            &private,
            Owner {
                events: Box::new(move |event| events.borrow_mut().push(event)),
                download_path: Box::new(|_| super::view::DownloadDecision::Refuse),
                navigation: Box::new(|_| true),
                shortcuts: Box::new(|_| false),
                net: Default::default(),
                adopt_popup: None,
            },
            super::view::Options {
                chrome_style,
                ..Default::default()
            },
        );
        (private, view)
    });
    let mut private_view = private_view;
    let mut private_closed = private_view.is_none();

    // Apart from `found`: a script's answer may come while it is borrowed.
    let eval_result: Rc<RefCell<Option<String>>> = Rc::default();
    let confirm_result: Rc<RefCell<Option<String>>> = Rc::default();
    let devtools_result: Rc<RefCell<Option<Result<String, String>>>> = Rc::default();
    let mut dialog_to_answer: Option<u64> = None;
    let mut preference_wanted = false;
    let mut find_at: Option<Instant> = None;
    let page_text: Rc<RefCell<Option<String>>> = Rc::default();
    let mut find_tries = 0u32;
    let mut step = Step::Loading;
    let mut view = Some(view);
    let report = report.to_path_buf();
    let ms = move || started.elapsed().as_millis();
    event_loop.run(move |event, _target, control_flow| {
        if !super::is_started() {
            *control_flow = ControlFlow::Exit;
            return;
        }
        match event {
            Event::UserEvent(Wakeup::Pump(delay)) => super::schedule(delay),
            Event::NewEvents(StartCause::Init) => super::schedule(Duration::ZERO),
            _ => {}
        }
        let next = super::pump().unwrap_or_else(Instant::now);
        for event in std::mem::take(&mut *popup_events.borrow_mut()) {
            if matches!(
                event,
                crate::webview::events::ViewEvent::LoadFinished { .. }
            ) {
                found.borrow_mut().popup_loaded = true;
                if let Some(popup) = &popup {
                    let result = popup_result.clone();
                    popup.eval_with_result(
                        "({id: chrome.runtime.id, title: document.title})",
                        move |json| *result.lock().expect("popup result") = Some(json),
                    );
                    popup.eval("if (chrome.runtime.getManifest().permissions?.includes('storage')) { chrome.storage.local.set({velocityCefPopupProbe: 42}, () => chrome.storage.local.get('velocityCefPopupProbe', data => { if (!chrome.runtime.lastError && data.velocityCefPopupProbe === 42) window.ipc.postMessage('velocity:popup-storage=42'); chrome.storage.local.remove('velocityCefPopupProbe'); })); } else { localStorage.setItem('velocityCefPopupProbe', '42'); if (localStorage.getItem('velocityCefPopupProbe') === '42') window.ipc.postMessage('velocity:popup-storage=42'); localStorage.removeItem('velocityCefPopupProbe'); }");
                }
            }
            if let crate::webview::events::ViewEvent::Ipc { source_url, body } = &event {
                if body == "velocity:popup-storage=42" && crate::extensions::id::extension_of_url(source_url) == found.borrow().popup_id.as_deref() {
                    found.borrow_mut().popup_storage = true;
                }
            }
        }
        if let Some(result) = popup_result.lock().expect("popup result").take() {
            found.borrow_mut().popup_script = Some(result);
        }

        let happened: Vec<ViewEvent> = std::mem::take(&mut *events.borrow_mut());
        for event in happened {
            let mut found = found.borrow_mut();
            found.events.push(format!("{event:?}"));
            match event {
                ViewEvent::Created => {
                    found.created_ms = Some(ms());
                    preference_wanted = true;
                }
                ViewEvent::CreateFailed(err) => {
                    found.load_error = Some(format!("not made: {err}"));
                    step = Step::Done;
                }
                ViewEvent::Dialog { id, message, .. } if message == "velocity: ok?" => {
                    found.dialogs += 1;
                    dialog_to_answer = Some(id);
                }
                ViewEvent::Ipc {
                    source_url,
                    main_frame,
                    body,
                } => {
                    found.ipc.get_or_insert((source_url, main_frame, body));
                }
                ViewEvent::Title(title) if title == TITLE && step == Step::Loading => {
                    found.title_ms = Some(ms());
                    step = Step::Script;
                    if let Some(view) = &view {
                        // The page is resized, hidden and shown on the way.
                        view.set_bounds(Pixels::from_layout(
                            crate::browser::layout::Rect {
                                height: 500.0,
                                ..layout
                            },
                            scale,
                        ));
                        view.set_visible(false);
                        view.set_visible(true);
                        view.eval(&format!("document.title = {EVAL_TITLE:?};"));
                        let answer = confirm_result.clone();
                        view.eval_with_result("confirm('velocity: ok?')", move |json| {
                            *answer.borrow_mut() = Some(json);
                        });
                        let result = eval_result.clone();
                        view.eval_with_result("[6 * 7, location.pathname]", move |json| {
                            *result.borrow_mut() = Some(json);
                        });
                    }
                }
                ViewEvent::Title(title) if title == EVAL_TITLE && step == Step::Script => {
                    found.script_ms = Some(ms());
                    // A search in this page's own text first.
                    step = Step::Finding;
                    find_at = Some(Instant::now());
                }
                ViewEvent::FindResult {
                    matches,
                    active,
                    last,
                } if step == Step::Finding && (!last || (matches == 0 && find_tries < 3)) => {
                    found
                        .find_attempts
                        .push(format!("try {find_tries}: {matches} {active} {last}"));
                    if !last {
                        continue;
                    }
                    find_at = Some(Instant::now() + Duration::from_millis(500));
                }
                ViewEvent::FindResult { matches, last, .. } if last && step == Step::Finding => {
                    found.find_matches = Some(matches);
                    step = Step::Download;
                    found.download_url = Some(format!("http://127.0.0.1:{port}/file"));
                    if let Some(view) = &view {
                        view.find_stop();
                        let answer = devtools_result.clone();
                        view.devtools_call(
                            "Runtime.evaluate",
                            r#"{"expression":"6 * 7","returnByValue":true}"#,
                            move |result| *answer.borrow_mut() = Some(result),
                        );
                        // The page starts the download, as a link would.
                        view.eval("location.href = '/file';");
                    }
                }
                ViewEvent::Loaded(status) => {
                    found.loaded_status.get_or_insert(status);
                }
                ViewEvent::LoadFailed { code, text, url } => {
                    // A download replaces no page: CEF reports it aborted.
                    if step != Step::Download {
                        found.load_error = Some(format!("{code} {text} at {url}"));
                    }
                }
                ViewEvent::Download(state) if state.complete && step == Step::Download => {
                    found.download_path = Some(state.path);
                    found.download_ms = Some(ms());
                    step = Step::Internal;
                    if let Some(view) = &view {
                        view.load_url(INTERNAL_PAGE);
                    }
                }
                ViewEvent::Title(title)
                    if step == Step::Internal && title.contains("Velocity") && title != TITLE =>
                {
                    found.internal_title = Some(title);
                    step = Step::Closing;
                    if let Some(view) = &view {
                        view.close();
                    }
                }
                ViewEvent::Closed => {
                    found.closed_ms = Some(ms());
                    step = Step::Done;
                }
                _ => {}
            }
        }

        let private_happened: Vec<ViewEvent> = std::mem::take(&mut *private_events.borrow_mut());
        for event in private_happened {
            match event {
                ViewEvent::Title(title) if title == TITLE => {
                    found.borrow_mut().private_title_ms = Some(ms());
                    if let Some((_, view)) = &private_view {
                        view.close();
                    }
                }
                ViewEvent::CreateFailed(err) => {
                    found.borrow_mut().private_error = Some(format!("not made: {err}"));
                    private_closed = true;
                }
                ViewEvent::LoadFailed { code, text, .. } => {
                    found.borrow_mut().private_error = Some(format!("{code} {text}"));
                    if let Some((_, view)) = &private_view {
                        view.close();
                    }
                }
                ViewEvent::Closed => private_closed = true,
                _ => {}
            }
        }

        if find_at.is_some_and(|at| Instant::now() >= at) {
            find_at = None;
            find_tries += 1;
            if let Some(view) = &view {
                // Try 1 as is; 2 with the page focused; 3 as a "next".
                if find_tries >= 2 {
                    view.focus();
                }
                view.find("CEF", false, find_tries >= 3);
                let text = page_text.clone();
                view.eval_with_result(
                    "document.body ? document.body.innerText.slice(0, 300) : 'no body'",
                    move |json| *text.borrow_mut() = Some(json),
                );
            }
            // No answer at all is a result too: the next try comes anyway.
            if find_tries < 3 {
                find_at = Some(Instant::now() + Duration::from_secs(2));
            }
        }
        if std::mem::take(&mut preference_wanted) {
            if let Some(view) = &view {
                found.borrow_mut().preference =
                    view.try_preference("webrtc.ip_handling_policy", "disable_non_proxied_udp");
                found.borrow_mut().preference_facts = view.preference_facts("webrtc.ip_handling_policy");
                match &preference_peer {
                    Some(peer) if preference_peer_ready.get() => {
                        found.borrow_mut().preference_isolation = Some(check_preference_isolation(&context, peer));
                    }
                    Some(_) => preference_wanted = true,
                    None => found.borrow_mut().preference_isolation = Some(Err("the second request context was not made".into())),
                }
            }
        }

        // Answered outside the borrow of `found`: the answer may come at once.
        if let (Some(id), Some(view)) = (dialog_to_answer.take(), &view) {
            view.answer_dialog(id, true, None);
        }
        if let Some(result) = devtools_result.borrow_mut().take() {
            found.borrow_mut().devtools = Some(result);
        }
        if let Some(text) = page_text.borrow_mut().take() {
            found.borrow_mut().page_text = Some(text);
        }
        if let Some(json) = confirm_result.borrow_mut().take() {
            found.borrow_mut().confirm_json = Some(json);
        }
        if let Some(json) = eval_result.borrow_mut().take() {
            found.borrow_mut().eval_json = Some(json);
        }
        let timed_out = started.elapsed() > LIMIT;
        let popup_ready = !found.borrow().popup_requested || (found.borrow().popup_script.is_some() && found.borrow().popup_storage);
        let early_close_ready = {
            let found = found.borrow();
            found.early_close_created == found.early_close_wanted
                && found.early_close_closed == found.early_close_wanted
        };
        if (step == Step::Done && private_closed && popup_ready && early_close_ready) || timed_out {
            early_closed.clear();
            popup.take();
            view.take();
            private_view.take();
            let mut failure = timed_out.then(|| format!("timed out in step {step:?}"));
            if !super::stop() {
                let shutdown = "CEF windows did not close before shutdown";
                failure = Some(match failure {
                    Some(reason) => format!("{reason}; {shutdown}"),
                    None => shutdown.into(),
                });
            }
            let ok = write_report(&report, &found.borrow(), failure.as_deref(), started);
            std::process::exit(if ok { 0 } else { 1 });
        }
        *control_flow = ControlFlow::WaitUntil(find_at.map_or(next, |at| at.min(next)));
    })
}

/// Close before creation, then from inside OnAfterCreated itself. CEF
/// still has initialization work after that callback returns.
fn check_early_close(
    window: &tao::window::Window,
    context: &super::context::Context,
    found: &Rc<RefCell<Found>>,
    chrome_style: bool,
) -> Vec<Rc<RefCell<Option<ContentView>>>> {
    found.borrow_mut().early_close_wanted = 2;
    [false, true]
        .into_iter()
        .map(|inside_created| {
            let slot: Rc<RefCell<Option<ContentView>>> = Rc::default();
            let weak = Rc::downgrade(&slot);
            let found = found.clone();
            let view = ContentView::create_with(
                window.hwnd(),
                Pixels {
                    width: 1,
                    height: 1,
                    ..Default::default()
                },
                "about:blank",
                context,
                Owner {
                    events: Box::new(move |event| match event {
                        ViewEvent::Created => {
                            found.borrow_mut().early_close_created += 1;
                            if inside_created {
                                if let Some(slot) = weak.upgrade() {
                                    if let Some(view) = slot.borrow().as_ref() {
                                        view.close();
                                    }
                                }
                            }
                        }
                        ViewEvent::Closed => found.borrow_mut().early_close_closed += 1,
                        _ => {}
                    }),
                    download_path: Box::new(|_| super::view::DownloadDecision::Refuse),
                    navigation: Box::new(|request| request.url == "about:blank"),
                    shortcuts: Box::new(|_| false),
                    net: Arc::new(super::view::NetPolicy {
                        refuse_network: true,
                        ..Default::default()
                    }),
                    adopt_popup: None,
                },
                super::view::Options {
                    chrome_style,
                    visible: false,
                    ..Default::default()
                },
            );
            *slot.borrow_mut() = Some(view);
            if !inside_created {
                slot.borrow().as_ref().expect("created view handle").close();
            }
            slot
        })
        .collect()
}

/// A real extension-management setting changes in one profile, is read
/// back there, and leaves a second profile's effective setting untouched.
fn check_preference_isolation(
    context: &super::context::Context,
    peer: &super::context::Context,
) -> Result<(), String> {
    const KEY: &str = "extensions.ui.developer_mode";
    let original = context
        .preference(KEY)
        .ok_or("the first profile has no extension developer setting")?;
    let enabled = original
        .as_bool()
        .ok_or("extension developer mode is not a boolean")?;
    let other = peer
        .preference(KEY)
        .ok_or("the second profile has no extension developer setting")?;
    if !other.is_boolean() {
        return Err("the second profile's extension developer mode is not a boolean".into());
    }
    context.set_preference(KEY, &json!(!enabled))?;
    let isolated = peer.preference(KEY).as_ref() == Some(&other);
    let restored = context.set_preference(KEY, &original);
    if !isolated {
        return Err("changing one profile altered the other profile's setting".into());
    }
    restored
}

/// Reads the mark Windows keeps on files from the internet.
fn zone_identifier(path: &Path) -> Option<String> {
    let mut stream = path.as_os_str().to_owned();
    stream.push(":Zone.Identifier");
    std::fs::read_to_string(PathBuf::from(stream)).ok()
}

/// Whether `zone_text` records the Windows Internet Zone (`ZoneId=3`).
fn has_internet_zone(zone_text: &str) -> bool {
    zone_text.lines().any(|line| line.trim() == "ZoneId=3")
}

/// Whether `url` targets a non-loopback HTTP(S) host where Windows MOTW
/// (`ZoneId=3`) is expected on downloads.
fn is_non_loopback_http(url: &str) -> bool {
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

fn download_zone_ok(url: Option<&str>, zone: Option<&str>) -> bool {
    match url {
        Some(url) if is_non_loopback_http(url) => zone.is_some_and(has_internet_zone),
        _ => true,
    }
}

fn write_report(path: &Path, found: &Found, failure: Option<&str>, started: Instant) -> bool {
    let saved = found
        .download_path
        .as_ref()
        .and_then(|path| std::fs::read(path).ok());
    let zone = found.download_path.as_deref().and_then(zone_identifier);
    let (secondary_created, secondary_closed) = super::secondary_browser_counts();
    let mut report = json!({
        "secondary_browsers": { "created": secondary_created, "closed": secondary_closed },
        "early_close": {"wanted": found.early_close_wanted, "created": found.early_close_created, "closed": found.early_close_closed},
        "extension_popup": {"requested": found.popup_requested, "loaded": found.popup_loaded, "script": found.popup_script, "storage_roundtrip": found.popup_storage},
        "runtime_style": if std::env::var_os("VELOCITY_CEF_CHECK_CHROME").is_some() { "chrome" } else { "alloy" },
        "created_ms": found.created_ms,
        "title_ms": found.title_ms,
        "script_ms": found.script_ms,
        "loaded_status": found.loaded_status,
        "load_error": found.load_error,
        "download_offers": found.offers,
        "download_path": found.download_path,
        "download_ms": found.download_ms,
        "download_is_the_file": saved.as_deref() == Some(FILE),
        "zone_identifier": zone,
        "closed_ms": found.closed_ms,
        "ipc": found.ipc.as_ref().map(|(url, main, body)| json!({"source_url": url, "main_frame": main, "body": body})),
        "eval_json": found.eval_json,
        "internal_title": found.internal_title,
        "dialogs": found.dialogs,
        "preference_on_a_made_browser": found.preference,
        "preference_facts": found.preference_facts,
        "preference_isolation": found.preference_isolation,
        "find_matches": found.find_matches,
        "find_attempts": found.find_attempts,
        "page_text_when_searched": found.page_text,
        "devtools": found.devtools.as_ref().map(|result| match result {
            Ok(text) => json!({"ok": text}),
            Err(text) => json!({"error": text}),
        }),
        "private_title_ms": found.private_title_ms,
        "private_error": found.private_error,
    "blocked_requests": BLOCKED.load(std::sync::atomic::Ordering::SeqCst),
        "proxied_requests": PROXIED.load(std::sync::atomic::Ordering::SeqCst),
        "confirm_json": found.confirm_json,
        "total_ms": started.elapsed().as_millis(),
        // Chromium will not run elevated: it starts itself again without
        // the rights (CEF then reports exit code 38).
        "session": crate::app::shell::platform::session_facts(),
        "events": found.events,
    });
    let checks = [
        (
            "secondary_browsers_closed",
            secondary_created == secondary_closed,
        ),
        (
            "context_webrtc_policy_applied_before_a_page",
            found.private_policy_applied,
        ),
        ("browser_created", found.created_ms.is_some()),
        ("page_title", found.title_ms.is_some()),
        ("script_ran", found.script_ms.is_some()),
        ("page_loaded_200", found.loaded_status == Some(200)),
        ("no_load_error", found.load_error.is_none()),
        (
            "request_context_preference_roundtrip",
            found
                .preference
                .as_ref()
                .is_some_and(|(changed, _)| *changed),
        ),
        (
            "request_context_preferences_are_isolated",
            found
                .preference_isolation
                .as_ref()
                .is_some_and(Result::is_ok),
        ),
        (
            "download_saved_where_the_browser_said",
            report["download_is_the_file"] == true && found.offers == 1,
        ),
        (
            "download_zone_identifier_on_non_loopback",
            download_zone_ok(found.download_url.as_deref(), zone.as_deref()),
        ),
        ("browser_closed", found.closed_ms.is_some()),
        (
            "ipc_from_the_page_with_its_real_address",
            found.ipc.as_ref().is_some_and(|(url, main, body)| {
                url.ends_with("/page") && *main && body == "velocity: hello from the page"
            }),
        ),
        (
            "private_context_only_through_the_proxy",
            found.private_title_ms.is_some()
                && PROXIED.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        ),
        (
            "ad_request_blocked",
            BLOCKED.load(std::sync::atomic::Ordering::SeqCst) >= 1,
        ),
        ("find_in_page", found.find_matches.is_some_and(|n| n >= 1)),
        (
            "devtools_method",
            found
                .devtools
                .as_ref()
                .is_some_and(|result| result.as_ref().is_ok_and(|text| text.contains("42"))),
        ),
        (
            "confirm_answered_by_the_browser",
            found.dialogs == 1 && found.confirm_json.as_deref() == Some("true"),
        ),
        (
            "internal_page_on_its_own_scheme",
            found.internal_title.is_some(),
        ),
        (
            "script_result_as_json",
            found.eval_json.as_deref() == Some("[42,\"/page\"]"),
        ),
    ];
    let mut checks = checks.to_vec();
    if found.early_close_wanted > 0 {
        checks.push((
            "views_close_before_and_during_creation",
            found.early_close_created == found.early_close_wanted
                && found.early_close_closed == found.early_close_wanted,
        ));
    }
    if found.popup_requested {
        let actual = found
            .popup_script
            .as_deref()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        checks.push((
            "extension_popup_runs_in_cef",
            found.popup_loaded
                && found.popup_id.is_some()
                && actual.as_ref().and_then(|value| value["id"].as_str())
                    == found.popup_id.as_deref(),
        ));
        checks.push(("extension_popup_storage_and_ipc", found.popup_storage));
    }
    let ok = failure.is_none() && checks.iter().all(|(_, passed)| *passed);
    report["checks"] = Value::from(
        checks
            .iter()
            .map(|(name, passed)| json!({"name": name, "passed": passed}))
            .collect::<Vec<_>>(),
    );
    report["failure"] = json!(failure);
    report["ok"] = json!(ok);
    let text = serde_json::to_string_pretty(&report).unwrap_or_default();
    println!("{text}");
    let _ = std::fs::write(path, text);
    ok
}

#[cfg(test)]
mod tests {
    use super::{download_zone_ok, has_internet_zone, is_non_loopback_http, zone_identifier};

    #[test]
    fn zone_identifier_requires_zone_id_3_on_non_loopback_downloads() {
        assert!(!is_non_loopback_http("http://127.0.0.1:8080/file"));
        assert!(!is_non_loopback_http("http://localhost:8080/file"));
        assert!(!is_non_loopback_http("http://[::1]:8080/file"));
        assert!(is_non_loopback_http("https://example.com/setup.exe"));

        assert!(has_internet_zone("[ZoneTransfer]\r\nZoneId=3\r\n"));
        assert!(!has_internet_zone("[ZoneTransfer]\r\nZoneId=2\r\n"));

        assert!(download_zone_ok(Some("http://127.0.0.1:8080/file"), None));
        assert!(!download_zone_ok(
            Some("https://example.com/setup.exe"),
            None
        ));
        assert!(!download_zone_ok(
            Some("https://example.com/setup.exe"),
            Some("[ZoneTransfer]\r\nZoneId=2\r\n")
        ));
        assert!(download_zone_ok(
            Some("https://example.com/setup.exe"),
            Some("[ZoneTransfer]\r\nZoneId=3\r\n")
        ));
    }

    #[test]
    fn zone_identifier_reads_ads_when_present() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("sample.exe");
        std::fs::write(&file, b"mz").unwrap();
        assert!(zone_identifier(&file).is_none());

        let mut ads = file.as_os_str().to_owned();
        ads.push(":Zone.Identifier");
        if std::fs::write(
            std::path::PathBuf::from(&ads),
            "[ZoneTransfer]\r\nZoneId=3\r\n",
        )
        .is_ok()
        {
            let read = zone_identifier(&file).unwrap();
            assert!(has_internet_zone(&read));
        }
    }
}
