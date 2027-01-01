//! The Chromium Embedded Framework as Velocity's engine (docs/CEF.md, stage 1).
//!
//! Built only with the `cef-engine` feature, on Windows. CEF runs on the
//! browser's main thread: it is started with `external_message_pump`, and the
//! window loop calls [`Runtime::pump`] when CEF asks for it, with frequent
//! fallback turns around browser creation and closure. Every handler of CEF's therefore
//! runs on the main thread, the same thread the rest of the shell lives on.
//!
//! Browsers are made in the Alloy style: no Chrome interface at all (no
//! download bubble, menus, permission prompts or dialogs of the engine's);
//! the browser draws all of it itself.

pub mod check;
pub mod context;
pub mod extensions;
pub mod ipc;
mod permissions;
mod scheme;
pub mod view;
mod widevine;

use std::{
    cell::Cell,
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc::{self, RecvTimeoutError},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};

use cef::*;

thread_local! {
    /// Pages of CEF's that live now (made, not yet closed).
    static LIVE_BROWSERS: Cell<usize> = const { Cell::new(0) };
    static PUMP_COUNTS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    /// Of the fallback turns, those taken at the busy pace
    /// ([`MAX_PUMP_DELAY`]), and the shortest gap between two of any kind.
    static PUMP_BUSY: Cell<(u64, Option<Duration>)> = const { Cell::new((0, None)) };
    /// Chrome windows created internally, including an extension's tabs.
    static SECONDARY_BROWSERS: std::cell::RefCell<BTreeMap<i32, Browser>> =
        const { std::cell::RefCell::new(BTreeMap::new()) };
    static SECONDARY_COUNTS: Cell<(u64, u64)> = const { Cell::new((0, 0)) };
    /// Addresses that Chrome windows of the engine's own (an extension's
    /// `tabs.create` or `windows.create`) were to show: the browser opens
    /// them as its tabs instead (`take_stray_urls`).
    static STRAY_URLS: std::cell::RefCell<Vec<(String, Option<RequestContext>)>> =
        const { std::cell::RefCell::new(Vec::new()) };
    /// CEF as the browser runs it: started once, on the main thread.
    static RUNTIME: std::cell::RefCell<Option<Runtime>> = const { std::cell::RefCell::new(None) };
    /// When CEF last asked for work, or a page of its was made or went:
    /// until a while after that, the loop comes back often (see `pump`).
    static LAST_ACTIVITY: Cell<Option<Instant>> = const { Cell::new(None) };
    /// How many pages are loading now (`page_loading`).
    static LOADING: Cell<usize> = const { Cell::new(0) };
}

/// The turns of work CEF asked for (`on_schedule_message_pump_work` or
/// `Runtime::schedule`), shared across threads so delayed work arms the
/// pump timer without waking the UI thread until the deadline arrives.
///
/// As CEF has it: a request for work at once is kept until a turn is done;
/// a request for work later replaces the one for later before it - it is
/// not the earlier of the two that counts. Kept as the earlier, the later
/// one was lost when the earlier came: CEF does not ask again for delayed
/// work it already asked for, and stood still until the fallback turn.
static NEXT_DUE: Mutex<Due> = Mutex::new(Due {
    now: false,
    later: None,
});

struct Due {
    /// A turn is wanted at once.
    now: bool,
    /// A turn is wanted then.
    later: Option<Instant>,
}

/// Channel to the background timer thread that wakes the UI loop when a
/// delayed CEF deadline expires.
static PUMP_TIMER: Mutex<Option<mpsc::Sender<Instant>>> = Mutex::new(None);

/// Whether an immediate (`Duration::ZERO`) wake event is already queued for
/// the UI loop, coalescing bursts of `on_schedule_message_pump_work(0)` calls
/// into a single `UserEvent::Engine(Duration::ZERO)`.
static IMMEDIATE_WAKE_QUEUED: AtomicBool = AtomicBool::new(false);

/// Cross-thread mirror of `LOADING` so `schedule_from_cef` knows whether any
/// page is actively loading before applying `MIN_IDLE_PUMP_GAP`.
static LOADING_COUNT: AtomicUsize = AtomicUsize::new(0);

/// When the last `do_message_loop_work()` turn ran, used to pace back-to-back
/// immediate requests when no page is loading.
static LAST_PUMP_AT: Mutex<Option<Instant>> = Mutex::new(None);

/// Up to this much ahead, a turn asked for counts as one asked for at once.
const AT_ONCE: Duration = Duration::from_millis(1);

/// Minimum spacing between back-to-back immediate (`<= 1 ms`) CEF pump turns.
/// Even while a slow page or iframe stays `LOADING`, spinning Chromium's
/// external pump at 100–450 Hz burns 40–50%+ of a core in the browser process;
/// 16 ms caps background spin bursts at ~60 Hz while user/window events and
/// delayed timers still pump immediately without delay.
const MIN_LOADING_PUMP_GAP: Duration = Duration::from_millis(16);
const MIN_IDLE_PUMP_GAP: Duration = Duration::from_millis(16);

fn min_immediate_gap(loading: usize) -> Duration {
    if loading > 0 {
        MIN_LOADING_PUMP_GAP
    } else {
        MIN_IDLE_PUMP_GAP
    }
}

fn wake_immediately_once(wake: &Wake) {
    if !IMMEDIATE_WAKE_QUEUED.swap(true, Ordering::AcqRel) {
        (wake)(Duration::ZERO);
    }
}

fn record_due(at: Instant) {
    if let Ok(mut due) = NEXT_DUE.lock() {
        if at <= Instant::now() + AT_ONCE {
            due.now = true;
        } else {
            due.later = Some(at);
        }
    }
}

fn take_due() -> Option<Instant> {
    NEXT_DUE.lock().ok().and_then(|mut due| {
        let at = due.now.then(Instant::now).or(due.later);
        due.now = false;
        due.later = None;
        at
    })
}

/// Takes the turns CEF asked for that have come: one at once, and one for
/// later once its time is there. One still ahead stays (the pump timer
/// wakes the loop for it).
fn take_due_reached(now: Instant) -> bool {
    // Cleared before reading `NEXT_DUE` so any immediate request that races
    // past our lock check still observes `false` and queues a fresh wake.
    IMMEDIATE_WAKE_QUEUED.store(false, Ordering::Release);
    NEXT_DUE.lock().ok().is_some_and(|mut due| {
        let at_once = std::mem::take(&mut due.now);
        let later = due.later.is_some_and(|at| at <= now);
        if later {
            due.later = None;
        }
        at_once || later
    })
}

/// When the next turn CEF asked for is due.
fn peek_due() -> Option<Instant> {
    NEXT_DUE
        .lock()
        .ok()
        .and_then(|due| due.now.then(Instant::now).or(due.later))
}

fn start_pump_timer(wake: Wake) {
    let (tx, rx) = mpsc::channel::<Instant>();
    if let Ok(mut slot) = PUMP_TIMER.lock() {
        *slot = Some(tx);
    }
    let spawned = std::thread::Builder::new()
        .name("velocity-cef-timer".into())
        .spawn(move || {
            let mut next: Option<Instant> = None;
            loop {
                let request = match next {
                    None => match rx.recv() {
                        Ok(deadline) => deadline,
                        Err(_) => return,
                    },
                    Some(deadline) => {
                        let left = deadline.saturating_duration_since(Instant::now());
                        match rx.recv_timeout(left) {
                            Ok(deadline) => deadline,
                            Err(RecvTimeoutError::Timeout) => {
                                next = None;
                                if let Some(due) = peek_due() {
                                    if due <= Instant::now() {
                                        wake_immediately_once(&wake);
                                    } else {
                                        next = Some(due);
                                    }
                                }
                                continue;
                            }
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                };
                // The latest request is the one in force (see `NEXT_DUE`).
                next = Some(request);
            }
        });
    if let Err(err) = spawned {
        tracing::warn!(%err, "cannot start CEF pump timer thread");
        if let Ok(mut slot) = PUMP_TIMER.lock() {
            *slot = None;
        }
    }
}

fn stop_pump_timer() {
    if let Ok(mut slot) = PUMP_TIMER.lock() {
        *slot = None;
    }
    IMMEDIATE_WAKE_QUEUED.store(false, Ordering::Release);
    let _ = take_due();
}

/// Schedules a CEF pump turn after `delay`: immediate (`<= 1 ms`) wakes the
/// UI loop at once (coalesced if one is already queued, and paced to
/// [`min_immediate_gap`] so back-to-back requests cannot busy-spin at 300+ Hz);
/// delayed work arms the background timer without waking the UI thread prematurely.
fn schedule_from_cef(wake: &Wake, delay: Duration) {
    let now = Instant::now();
    let effective_at = if delay <= AT_ONCE {
        let gap = min_immediate_gap(LOADING_COUNT.load(Ordering::Acquire));
        LAST_PUMP_AT
            .lock()
            .ok()
            .and_then(|g| *g)
            .map(|last| last + gap)
            .filter(|earliest| *earliest > now)
    } else {
        Some(now + delay)
    };
    let Some(at) = effective_at else {
        record_due(now);
        wake_immediately_once(wake);
        return;
    };
    record_due(at);
    let sent = PUMP_TIMER
        .lock()
        .ok()
        .and_then(|slot| slot.as_ref().map(|tx| tx.send(at).is_ok()))
        .unwrap_or(false);
    if !sent {
        (wake)(at.saturating_duration_since(now));
    }
}

/// Something of CEF's happened that may need turns it does not ask for.
pub(crate) fn active() {
    LAST_ACTIVITY.set(Some(Instant::now()));
}

/// A page started (`true`) or stopped loading: while one loads, the loop
/// comes back as often as while CEF is busy (as cefclient's does always) -
/// a load needs turns CEF does not always ask for, and one left for the
/// idle fallback waited a second.
pub(crate) fn page_loading(loading: bool) {
    active();
    let next = if loading {
        LOADING.get() + 1
    } else {
        LOADING.get().saturating_sub(1)
    };
    LOADING.set(next);
    LOADING_COUNT.store(next, Ordering::Release);
}

/// A page of CEF's was made (`on_after_created`).
pub(crate) fn browser_made() {
    active();
    LIVE_BROWSERS.set(LIVE_BROWSERS.get() + 1);
}

/// A page of CEF's is gone (`on_before_close`).
pub(crate) fn browser_gone() {
    active();
    LIVE_BROWSERS.set(LIVE_BROWSERS.get().saturating_sub(1));
}

/// How many pages of CEF's live now.
pub fn live_browsers() -> usize {
    LIVE_BROWSERS.get()
}

/// Native Chrome windows observed by the default client's lifecycle handler.
pub(crate) fn secondary_browser_counts() -> (u64, u64) {
    SECONDARY_COUNTS.get()
}

/// Starts CEF for the browser (once; later calls change nothing).
pub fn start(settings: &RuntimeSettings, wake: Wake) -> Result<(), StartError> {
    if RUNTIME.with_borrow(Option::is_some) {
        return Ok(());
    }
    let runtime = Runtime::start(settings, wake)?;
    RUNTIME.set(Some(runtime));
    Ok(())
}

/// CEF's root folder, once started: contexts keep their data in it.
pub fn data_dir() -> Option<PathBuf> {
    RUNTIME.with_borrow(|runtime| runtime.as_ref().map(|runtime| runtime.data_dir.clone()))
}

/// Whether CEF has been started by [`start`].
pub fn is_started() -> bool {
    RUNTIME.with_borrow(Option::is_some)
}

/// CEF asked for a turn of work after `delay` (see [`Wake`]).
pub fn schedule(delay: Duration) {
    RUNTIME.with_borrow(|runtime| {
        if let Some(runtime) = runtime {
            runtime.schedule(delay);
        }
    });
}

/// Does CEF's due work; when the window loop should come back for more.
pub fn pump() -> Option<Instant> {
    RUNTIME.with_borrow(|runtime| runtime.as_ref().map(Runtime::pump))
}

/// What keeps the fallback turns frequent: how many pages count as loading,
/// and how long since CEF last counted as busy (self-test).
pub(crate) fn pump_busy_state() -> (usize, Option<Duration>) {
    (LOADING.get(), LAST_ACTIVITY.get().map(|at| at.elapsed()))
}

/// How many fallback turns were taken at the busy pace, and the shortest
/// gap between two turns, since the last call (self-test).
pub(crate) fn take_pump_pace() -> (u64, Option<Duration>) {
    PUMP_BUSY.replace((0, None))
}

/// Requested and fallback turns, for the self-test's idle CPU measurement.
pub(crate) fn pump_counts() -> (u64, u64) {
    PUMP_COUNTS.get()
}

/// Stops CEF, after its pages have closed.
pub fn stop() -> bool {
    RUNTIME.take().is_none_or(Runtime::shutdown)
}

/// Longest wait between two turns of CEF's work while it is busy (as
/// cefclient does): CEF does not ask for every turn it needs - around the
/// making and closing of its pages above all.
pub const MAX_PUMP_DELAY: Duration = Duration::from_millis(33);

/// The same once CEF has been quiet for [`BUSY_FOR`]: it asks for the work
/// it knows of, and an idle browser is not to wake 4 times a second.
pub const IDLE_PUMP_DELAY: Duration = Duration::from_secs(1);

/// How long CEF counts as busy after it asked for work, or a page of its
/// was made or went.
pub const BUSY_FOR: Duration = Duration::from_secs(2);

/// The longest wait before the next turn, as busy as CEF is at `now`.
fn fallback_delay(now: Instant, last_activity: Option<Instant>) -> Duration {
    if LOADING.get() > 0 {
        return MAX_PUMP_DELAY;
    }
    match last_activity {
        Some(at) if now.saturating_duration_since(at) < BUSY_FOR => MAX_PUMP_DELAY,
        // Never told of anything yet: starting, busy.
        None => MAX_PUMP_DELAY,
        Some(_) => IDLE_PUMP_DELAY,
    }
}

/// If this process is one of CEF's sub-processes (renderer, GPU, network,
/// utility), runs it and returns its exit code. Must be the first thing the
/// program does: such a process has command-line arguments of CEF's, not
/// the browser's.
pub fn run_subprocess() -> Option<i32> {
    let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
    let args = cef::args::Args::new();
    let cmd_line = args.as_cmd_line()?;
    if cmd_line.has_switch(Some(&CefString::from("type"))) != 1 {
        return None;
    }
    // The renderers need the browser's part of the app: `window.ipc`.
    let mut app = SubprocessApp::new();
    let code = execute_process(
        Some(args.as_main_args()),
        Some(&mut app),
        std::ptr::null_mut(),
    );
    Some(code.max(0))
}

/// Where and how CEF keeps its data.
pub struct RuntimeSettings {
    /// The profile folder: cookies, cache, site data.
    pub data_dir: PathBuf,
    /// The language of the engine's own pages and of `Accept-Language`.
    pub locale: String,
    /// Chromium switches of the browser process, `--name` or
    /// `--name=value`: the proxy and WebRTC policy of
    /// [`crate::webview::args::build_browser_args`].
    pub switches: Vec<String>,
}

/// Asks the window loop for a turn of CEF's work: now (`Duration::ZERO`) or
/// after a delay. Called from any thread.
pub type Wake = Arc<dyn Fn(Duration) + Send + Sync>;

wrap_life_span_handler! {
    struct SecondaryLife {
        // A window of an extension's, shown as a tab instead: kept hidden.
        hidden: bool,
    }

    impl LifeSpanHandler {
        fn on_after_created(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                let id = browser.identifier();
                SECONDARY_BROWSERS.with_borrow_mut(|browsers| {
                    browsers.insert(id, browser.clone());
                });
                // Chrome shows its window once it is made: hidden then too.
                if self.hidden {
                    hide_secondary_window(browser);
                    close_if_still_blank(id);
                }
                let hidden = self.hidden;
                on_main_thread(move || {
                    if !hidden {
                        return;
                    }
                    let browser =
                        SECONDARY_BROWSERS.with_borrow(|browsers| browsers.get(&id).cloned());
                    if let Some(browser) = browser {
                        hide_secondary_window(&browser);
                    }
                });
                let (created, closed) = SECONDARY_COUNTS.get();
                SECONDARY_COUNTS.set((created + 1, closed));
                tracing::debug!(id, "a secondary Chrome browser was created");
            }
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            if let Some(browser) = browser {
                let id = browser.identifier();
                SECONDARY_BROWSERS.with_borrow_mut(|browsers| {
                    browsers.remove(&id);
                });
                let (created, closed) = SECONDARY_COUNTS.get();
                SECONDARY_COUNTS.set((created, closed + 1));
                tracing::debug!(id, "a secondary Chrome browser closed");
            }
        }
    }
}

/// The addresses Chrome windows of the engine's own were to show since the
/// last call, each with the request context of its window: the browser
/// opens them as tabs of its own, in that context.
pub fn take_stray_urls() -> Vec<(String, Option<RequestContext>)> {
    STRAY_URLS.with_borrow_mut(std::mem::take)
}

/// Hides the top-level window of a Chrome window of the engine's own: the
/// browser shows what it was to show as a tab instead.
fn hide_secondary_window(browser: &Browser) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetAncestor, GetWindowLongPtrW, SetWindowLongPtrW, SetWindowPos, ShowWindow, GA_ROOT,
            GWL_EXSTYLE, HWND_BOTTOM, SWP_HIDEWINDOW, SWP_NOACTIVATE, SWP_NOSIZE, SW_HIDE,
            WS_EX_APPWINDOW, WS_EX_TOOLWINDOW,
        },
    };
    let Some(host) = browser.host() else {
        return;
    };
    let handle = host.window_handle();
    if handle.0.is_null() {
        return;
    }
    // SAFETY: the handle is the browser's own window, alive while the
    // browser is; these calls accept any window handle.
    unsafe {
        let root = GetAncestor(HWND(handle.0.cast()), GA_ROOT);
        let window = if root.0.is_null() {
            HWND(handle.0.cast())
        } else {
            root
        };
        // Chrome shows its window again a moment after it is made (once,
        // as it opens): off every screen and out of the taskbar, it is not
        // seen even then, whenever that is.
        let style = GetWindowLongPtrW(window, GWL_EXSTYLE);
        let style = (style | WS_EX_TOOLWINDOW.0 as isize) & !(WS_EX_APPWINDOW.0 as isize);
        SetWindowLongPtrW(window, GWL_EXSTYLE, style);
        let _ = SetWindowPos(
            window,
            Some(HWND_BOTTOM),
            -32000,
            -32000,
            0,
            0,
            SWP_NOSIZE | SWP_NOACTIVATE | SWP_HIDEWINDOW,
        );
        let _ = ShowWindow(window, SW_HIDE);
    }
}

/// A hidden window of an extension's that has shown nothing after a while
/// (left on `about:blank`) is closed: kept, Chrome would show its own
/// panels for it (downloads), over everything and with no window to go
/// with them. Give slow async extension popups a few seconds before closing.
fn close_if_still_blank(id: i32) {
    on_main_thread_after(Duration::from_secs(5), move || {
        let browser = SECONDARY_BROWSERS.with_borrow(|browsers| browsers.get(&id).cloned());
        let Some(browser) = browser else {
            return;
        };
        let blank = browser.main_frame().is_none_or(|frame| {
            let url = CefString::from(&frame.url()).to_string();
            url.is_empty() || url == "about:blank"
        });
        if blank {
            tracing::info!("a hidden window of an extension's showed nothing and is closed");
            if let Some(host) = browser.host() {
                host.close_browser(1);
            }
        }
    });
}

/// Closes a Chrome window of the engine's own, outside the handler that
/// asks for it (closing from inside one is not safe).
fn close_secondary_later(id: i32) {
    on_main_thread(move || {
        let browser = SECONDARY_BROWSERS.with_borrow(|browsers| browsers.get(&id).cloned());
        if let Some(host) = browser.and_then(|browser| browser.host()) {
            host.close_browser(1);
        }
    });
}

/// The network context a profile folder of CEF's is of: `context-default`
/// or `context-proxy-<id>` (`host_cef::folder_of`, from the context's own
/// folder name). Any other folder - none at all, for a profile kept in
/// memory - is of no context the browser knows: nothing is given to it.
fn context_name_from_cache_path(cache_path: &str) -> Option<String> {
    let name = Path::new(cache_path).file_name()?.to_str()?;
    let name = name.strip_prefix("context-")?;
    if name == crate::tabs::DEFAULT_CONTEXT {
        return Some(crate::tabs::DEFAULT_CONTEXT.to_string());
    }
    let id = name.strip_prefix("proxy-")?.parse::<i64>().ok()?;
    Some(format!("proxy:{id}"))
}

/// The network context of a Chrome window of the engine's own, if known.
fn browser_context_name(browser: Option<&Browser>) -> Option<String> {
    browser
        .and_then(|browser| browser.host())
        .and_then(|host| host.request_context())
        .map(|rc| CefString::from(&rc.cache_path()).to_string())
        .and_then(|path| context_name_from_cache_path(&path))
}

fn should_refuse_secondary_network(
    context: Option<&str>,
    front_started: bool,
    route_exists: bool,
    url: &str,
) -> bool {
    let lower = url.to_ascii_lowercase();
    let networked = ["http://", "https://", "ws://", "wss://", "ftp://"]
        .iter()
        .any(|scheme| lower.starts_with(scheme));
    match context {
        // A window of no known context gets no network at all.
        None => networked,
        Some(crate::tabs::DEFAULT_CONTEXT) => false,
        Some(_) if front_started && route_exists => false,
        Some(_) => networked,
    }
}

wrap_resource_request_handler! {
    struct SecondaryResources {
        context: Option<String>,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            let Some(request) = request else {
                return ReturnValue::CONTINUE;
            };
            let url = CefString::from(&request.url()).to_string();
            let context = self.context.as_deref();
            if should_refuse_secondary_network(
                context,
                crate::proxy::front::is_started(),
                context.is_some_and(crate::proxy::front::has_route),
                &url,
            ) {
                return ReturnValue::CANCEL;
            }
            ReturnValue::CONTINUE
        }
    }
}

wrap_request_handler! {
    struct SecondaryRequests;

    impl RequestHandler {
        fn resource_request_handler(
            &self,
            browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            _is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            let context = browser_context_name(browser.as_deref());
            Some(SecondaryResources::new(context))
        }

        fn auth_credentials(
            &self,
            browser: Option<&mut Browser>,
            _origin_url: Option<&CefString>,
            is_proxy: ::std::os::raw::c_int,
            _host: Option<&CefString>,
            _port: ::std::os::raw::c_int,
            _realm: Option<&CefString>,
            _scheme: Option<&CefString>,
            callback: Option<&mut AuthCallback>,
        ) -> ::std::os::raw::c_int {
            if is_proxy != 1 {
                return 0;
            }
            let Some(callback) = callback else {
                return 0;
            };
            let Some(context) = browser_context_name(browser.as_deref()) else {
                return 0;
            };
            if let Some((user, secret)) = crate::proxy::front::secondary_login(&context) {
                callback.cont(
                    Some(&CefString::from(user.as_str())),
                    Some(&CefString::from(secret.as_str())),
                );
                return 1;
            }
            0
        }

        fn on_before_browse(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _user_gesture: ::std::os::raw::c_int,
            _is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            if !frame.is_some_and(|frame| frame.is_main() == 1) {
                return 0;
            }
            let url = request
                .map(|request| CefString::from(&request.url()).to_string())
                .unwrap_or_default();
            if url.is_empty() || url == "about:blank" {
                return 0;
            }
            tracing::info!("a Chrome window of the engine's own is opened as a tab instead");
            let context = browser
                .as_ref()
                .and_then(|browser| browser.host())
                .and_then(|host| host.request_context());
            STRAY_URLS.with_borrow_mut(|urls| {
                if urls.len() < 16 {
                    urls.push((url, context));
                }
            });
            if let Some(browser) = browser {
                close_secondary_later(browser.identifier());
            }
            // Never shown in the engine's window.
            1
        }
    }
}

// Chrome shows its window when its first page starts to load, after the
// browser had put it away when it was made: put away again at each turn of
// its loading.
wrap_load_handler! {
    struct SecondaryLoad;

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            browser: Option<&mut Browser>,
            _is_loading: ::std::os::raw::c_int,
            _can_go_back: ::std::os::raw::c_int,
            _can_go_forward: ::std::os::raw::c_int,
        ) {
            if let Some(browser) = browser {
                hide_secondary_window(browser);
            }
        }
    }
}

wrap_client! {
    struct SecondaryClient;

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(SecondaryLife::new(true))
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(SecondaryRequests::new())
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(SecondaryLoad::new())
        }
    }
}

// The client of a DevTools window: shown as it is, and closed with the
// browser like the engine's other windows.
wrap_client! {
    pub(crate) struct DevToolsClient;

    impl Client {
        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(SecondaryLife::new(false))
        }
    }
}

wrap_browser_process_handler! {
    struct ProcessHandler {
        wake: Wake,
    }

    impl BrowserProcessHandler {
        fn default_client(&self) -> Option<Client> {
            Some(SecondaryClient::new())
        }

        fn on_schedule_message_pump_work(&self, delay_ms: i64) {
            schedule_from_cef(&self.wake, Duration::from_millis(delay_ms.max(0) as u64));
        }
    }
}

wrap_app! {
    struct VelocityApp {
        wake: Wake,
        switches: Arc<Vec<String>>,
    }

    impl App {
        fn browser_process_handler(&self) -> Option<BrowserProcessHandler> {
            Some(ProcessHandler::new(self.wake.clone()))
        }

        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(ipc::Renderer::new())
        }

        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            scheme::register(registrar);
        }

        fn on_before_command_line_processing(
            &self,
            process_type: Option<&CefString>,
            command_line: Option<&mut CommandLine>,
        ) {
            // The browser process only: the rest inherit what it decides.
            if process_type.is_some_and(|kind| !kind.to_string().is_empty()) {
                return;
            }
            let Some(command_line) = command_line else {
                return;
            };
            for switch in SWITCHES {
                command_line.append_switch(Some(&CefString::from(*switch)));
            }
            if elevated_for_good() {
                command_line.append_switch(Some(&CefString::from("do-not-de-elevate")));
            }
            for switch in self.switches.iter() {
                let Some(switch) = switch.strip_prefix("--") else {
                    continue;
                };
                match switch.split_once('=') {
                    Some((name, value)) => command_line.append_switch_with_value(
                        Some(&CefString::from(name)),
                        Some(&CefString::from(value)),
                    ),
                    None => command_line.append_switch(Some(&CefString::from(switch))),
                }
            }
            // Also cover inherited process arguments and runtime overrides.
            for name in FORBIDDEN_MEDIA_SWITCHES {
                command_line.remove_switch(Some(&CefString::from(*name)));
            }
            // Added to whatever was asked for (`DISABLED_FEATURES`).
            let feature_name = CefString::from("disable-features");
            let disabled = CefString::from(&command_line.switch_value(Some(&feature_name))).to_string();
            let ours = DISABLED_FEATURES.join(",");
            let disabled = if disabled.is_empty() {
                ours
            } else {
                format!("{disabled},{ours}")
            };
            command_line.append_switch_with_value(
                Some(&feature_name),
                Some(&CefString::from(disabled.as_str())),
            );
        }
    }
}

/// Whether this process has an administrator's rights it cannot give up:
/// elevated, with no limited token beside it (User Account Control is off).
/// Chromium will not run elevated where it can start itself without the
/// rights; where it cannot, it runs on with `do-not-de-elevate`, as Chrome
/// itself does on such a machine.
pub fn elevated_for_good() -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{
            GetTokenInformation, TokenElevation, TokenElevationType, TokenElevationTypeDefault,
            TOKEN_ELEVATION, TOKEN_ELEVATION_TYPE, TOKEN_QUERY,
        },
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = HANDLE::default();
    // SAFETY: the token of this process, closed below; the outputs are
    // values of the sizes given.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut kind = TOKEN_ELEVATION_TYPE::default();
        let mut size = 0u32;
        let elevated = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_ok()
            && elevation.TokenIsElevated != 0;
        let unsplit = GetTokenInformation(
            token,
            TokenElevationType,
            Some(&mut kind as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION_TYPE>() as u32,
            &mut size,
        )
        .is_ok()
            && kind == TokenElevationTypeDefault;
        let _ = CloseHandle(token);
        elevated && unsplit
    }
}

/// Started with an administrator's rights it could give up (User Account
/// Control on), the browser starts itself again without them - with the
/// rights of the Windows shell, the user's own - and this process is to
/// exit at once, as Chrome does: Chromium will not run elevated, and the
/// copy it would start itself could not take over a browser that has
/// already begun (its profile is held). True when the copy was started.
pub fn relaunch_without_rights() -> bool {
    use windows::{
        core::PWSTR,
        Win32::{
            Foundation::{CloseHandle, HANDLE},
            Security::{
                DuplicateTokenEx, SecurityImpersonation, TokenPrimary, TOKEN_ACCESS_MASK,
                TOKEN_ADJUST_DEFAULT, TOKEN_ADJUST_SESSIONID, TOKEN_ASSIGN_PRIMARY,
                TOKEN_DUPLICATE, TOKEN_QUERY,
            },
            System::{
                Environment::{FreeEnvironmentStringsW, GetCommandLineW, GetEnvironmentStringsW},
                Threading::{
                    CreateProcessWithTokenW, OpenProcess, OpenProcessToken,
                    CREATE_PROCESS_LOGON_FLAGS, CREATE_UNICODE_ENVIRONMENT, PROCESS_INFORMATION,
                    PROCESS_QUERY_LIMITED_INFORMATION, STARTUPINFOW,
                },
            },
            UI::WindowsAndMessaging::{GetShellWindow, GetWindowThreadProcessId},
        },
    };
    if !is_elevated() || elevated_for_good() {
        return false;
    }
    // SAFETY: Win32 calls with handles opened here and closed before return;
    // the command line and environment are the process's own, valid for
    // the call.
    unsafe {
        let shell = GetShellWindow();
        if shell.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(shell, Some(&mut pid));
        let Ok(process) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) else {
            return false;
        };
        let mut shell_token = HANDLE::default();
        let opened = OpenProcessToken(process, TOKEN_DUPLICATE, &mut shell_token).is_ok();
        let _ = CloseHandle(process);
        if !opened {
            return false;
        }
        let mut token = HANDLE::default();
        let access = TOKEN_ACCESS_MASK(
            TOKEN_QUERY.0
                | TOKEN_ASSIGN_PRIMARY.0
                | TOKEN_DUPLICATE.0
                | TOKEN_ADJUST_DEFAULT.0
                | TOKEN_ADJUST_SESSIONID.0,
        );
        let duplicated = DuplicateTokenEx(
            shell_token,
            access,
            None,
            SecurityImpersonation,
            TokenPrimary,
            &mut token,
        )
        .is_ok();
        let _ = CloseHandle(shell_token);
        if !duplicated {
            return false;
        }
        // The same command line, and this process's environment (the
        // shell's would lose what the browser was started with).
        let mut line: Vec<u16> = GetCommandLineW().as_wide().to_vec();
        line.push(0);
        let environment = GetEnvironmentStringsW();
        let startup = STARTUPINFOW {
            cb: std::mem::size_of::<STARTUPINFOW>() as u32,
            ..Default::default()
        };
        let mut info = PROCESS_INFORMATION::default();
        let started = CreateProcessWithTokenW(
            token,
            CREATE_PROCESS_LOGON_FLAGS(0),
            None,
            Some(PWSTR(line.as_mut_ptr())),
            CREATE_UNICODE_ENVIRONMENT,
            Some(environment.0 as *const _),
            None,
            &startup,
            &mut info,
        )
        .is_ok();
        let _ = FreeEnvironmentStringsW(environment);
        let _ = CloseHandle(token);
        if started {
            let _ = CloseHandle(info.hThread);
            let _ = CloseHandle(info.hProcess);
        }
        started
    }
}

/// Whether this process has an administrator's rights.
fn is_elevated() -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
        System::Threading::{GetCurrentProcess, OpenProcessToken},
    };
    let mut token = HANDLE::default();
    // SAFETY: this process's token, closed below.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_err() {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION::default();
        let mut size = 0u32;
        let elevated = GetTokenInformation(
            token,
            TokenElevation,
            Some(&mut elevation as *mut _ as *mut _),
            std::mem::size_of::<TOKEN_ELEVATION>() as u32,
            &mut size,
        )
        .is_ok()
            && elevation.TokenIsElevated != 0;
        let _ = CloseHandle(token);
        elevated
    }
}

/// Work for the main thread.
type MainWork = Box<dyn FnOnce() + Send>;

wrap_task! {
    struct MainTask {
        work: std::sync::Arc<std::sync::Mutex<Option<MainWork>>>,
    }

    impl Task {
        fn execute(&self) {
            let work = self.work.lock().ok().and_then(|mut work| work.take());
            if let Some(work) = work {
                work();
            }
        }
    }
}

/// Runs `work` on the browser's main thread (CEF's UI thread), from any
/// thread: in a turn of CEF's work.
pub fn on_main_thread(work: impl FnOnce() + Send + 'static) {
    let mut task = MainTask::new(std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(
        work,
    )))));
    post_task(ThreadId::UI, Some(&mut task));
}

/// Runs `work` on the browser's main thread after `delay`, in CEF's own
/// queue: if CEF stops first, the task goes with it (a thread of ours that
/// slept would post to an engine that is gone).
pub fn on_main_thread_after(delay: Duration, work: impl FnOnce() + Send + 'static) {
    let mut task = MainTask::new(std::sync::Arc::new(std::sync::Mutex::new(Some(Box::new(
        work,
    )))));
    let delay_ms = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX);
    post_delayed_task(ThreadId::UI, Some(&mut task), delay_ms);
}

/// Chromium features turned off in the browser process.
const DISABLED_FEATURES: &[&str] = &[
    // Chromium 158's actor overlay assumes TabInterface is attached before
    // WebContentsAttached; CEF creates that association later, so this
    // Chrome UI feature dereferences a null tab on creation.
    "GlicActorUi",
    // AlloyTabInterface::GetBrowserWindowInterface() returns null for Alloy
    // browsers, so FedCM identity requests (e.g. Google One-Tap on Pinterest
    // sign-in) dereference a null pointer on the UI thread (chromiumembedded/cef#4373).
    // Disabling FedCm makes sites fall back to the standard OAuth popup flow.
    "FedCm",
    // Looking for Cast devices on the local network (mDNS, SSDP) costs CPU
    // and wakes Windows' firewall prompt; the browser has no Cast menu.
    "MediaRouter",
    "DialMediaRouteProvider",
    // Google's page-load hints and on-device models: downloads (the models
    // run to gigabytes) and background work for features Velocity lacks.
    "OptimizationHints",
    "OptimizationHintsFetching",
    "OptimizationGuideModelDownloading",
    "OptimizationGuideOnDeviceModel",
];

// In Alloy enable-media-stream grants the entire request before the
// permission handler runs (CEF 8900448, media_access_query.cc:370).
const FORBIDDEN_MEDIA_SWITCHES: &[&str] = &[
    "enable-media-stream",
    "use-fake-ui-for-media-stream",
    "use-fake-device-for-media-stream",
];

/// Switches of the browser process.
const SWITCHES: &[&str] = &[
    // QUIC (UDP) cannot be carried by the gateway: never tried around it.
    "disable-quic",
    // Every window a page asks for comes to the browser (`on_before_popup`,
    // with whether a user's gesture is behind it), which refuses those
    // without one and tells the user. Chromium's own
    // blocker would drop them unseen. No page ever gets a window of the
    // engine's: the browser opens what it allows as a tab.
    "disable-popup-blocking",
    // Credentials are asked of the browser (`auth_credentials`): without
    // this CEF on Chrome's base shows a login prompt of its own instead
    // (chromiumembedded/cef#3603) - for the gateway's front door too.
    "disable-chrome-login-prompt",
    // Keep component updates enabled for certificate revocation lists.
    // This alone does not ensure Widevine is available. The media self-test
    // checks CDM initialization separately from ordinary MP4 decoding.
    // Nor does the engine reach out on its own otherwise: field trials,
    // extension update checks (Velocity installs and updates extensions
    // itself), Google's reports on how its domains load.
    "disable-background-networking",
    "disable-domain-reliability",
    // Chrome's first-run and default-browser prompts are Velocity's to make.
    "no-first-run",
    "no-default-browser-check",
];

wrap_app! {
    struct SubprocessApp;

    impl App {
        fn render_process_handler(&self) -> Option<RenderProcessHandler> {
            Some(ipc::Renderer::new())
        }

        fn on_register_custom_schemes(&self, registrar: Option<&mut SchemeRegistrar>) {
            scheme::register(registrar);
        }
    }
}

/// Why CEF could not be started.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error("the command line could not be read")]
    CommandLine,
    #[error("CEF did not initialize (data folder {0})")]
    Initialize(PathBuf),
}

/// CEF, started in this process. Shut down with [`Runtime::shutdown`] once
/// every browser has closed.
pub struct Runtime {
    last_pump: Cell<Instant>,
    /// CEF's root folder: every context's folder is in it.
    data_dir: PathBuf,
}

impl Runtime {
    /// Starts CEF in the browser process.
    pub fn start(settings: &RuntimeSettings, wake: Wake) -> Result<Runtime, StartError> {
        let _ = api_hash(sys::CEF_API_VERSION_LAST, 0);
        let args = cef::args::Args::new();
        if args.as_cmd_line().is_none() {
            return Err(StartError::CommandLine);
        }
        start_pump_timer(wake.clone());
        widevine::ensure_staged(&settings.data_dir);
        let mut app = VelocityApp::new(wake, Arc::new(settings.switches.clone()));
        let cef_settings = Settings {
            // The browser and every sub-process are the same executable; the
            // sandbox needs the bootstrap of CEF's, decided in stage 3.
            no_sandbox: 1,
            external_message_pump: 1,
            multi_threaded_message_loop: 0,
            persist_session_cookies: 1,
            root_cache_path: cef_path(&settings.data_dir),
            cache_path: cef_path(&settings.data_dir.join("Default")),
            locale: CefString::from(settings.locale.as_str()),
            log_severity: LogSeverity::WARNING,
            log_file: cef_path(&settings.data_dir.join("engine.log")),
            ..Default::default()
        };
        if initialize(
            Some(args.as_main_args()),
            Some(&cef_settings),
            Some(&mut app),
            std::ptr::null_mut(),
        ) != 1
        {
            stop_pump_timer();
            return Err(StartError::Initialize(settings.data_dir.clone()));
        }
        scheme::serve_all();
        record_due(Instant::now());
        Ok(Runtime {
            last_pump: Cell::new(Instant::now()),
            data_dir: settings.data_dir.clone(),
        })
    }

    /// CEF asked for a turn of work after `delay`.
    pub fn schedule(&self, delay: Duration) {
        // Scheduling a maintenance timer is not browser lifecycle activity.
        // Keep its exact deadline without extending the busy fallback: CEF
        // schedules future work even while every page is idle.
        record_due(Instant::now() + delay);
    }

    /// Does CEF's work if it is due. Returns when the loop should come back:
    /// when CEF asked, and at least every [`MAX_PUMP_DELAY`] while it is
    /// busy (the first browser being created included), every
    /// [`IDLE_PUMP_DELAY`] once it is quiet.
    pub fn pump(&self) -> Instant {
        let now = Instant::now();
        // A turn CEF asked for that has come is taken; one it asked for
        // later stays, whatever turn is done now: taken early, it was lost,
        // and CEF stood still until the fallback (a page that did not load).
        let requested = take_due_reached(now);
        let fallback = fallback_delay(now, LAST_ACTIVITY.get());
        if requested || now >= self.last_pump.get() + fallback {
            let (busy, shortest) = PUMP_BUSY.get();
            let gap = now.saturating_duration_since(self.last_pump.get());
            PUMP_BUSY.set((
                busy + u64::from(!requested && fallback == MAX_PUMP_DELAY),
                Some(shortest.map_or(gap, |shortest| shortest.min(gap))),
            ));
            self.last_pump.set(now);
            if let Ok(mut last) = LAST_PUMP_AT.lock() {
                *last = Some(now);
            }
            let (regular, fallback) = PUMP_COUNTS.get();
            PUMP_COUNTS.set((
                regular + u64::from(requested),
                fallback + u64::from(!requested),
            ));
            do_message_loop_work();
        }
        // Creation and closure also require work before or after a live
        // browser exists. CEF does not schedule every required pump turn.
        let latest = self.last_pump.get() + fallback_delay(now, LAST_ACTIVITY.get());
        // If an immediate wake is already queued in the event loop, do not
        // also arm `engine_waker` for `now` (avoids a duplicate `EnginePump`).
        if IMMEDIATE_WAKE_QUEUED.load(Ordering::Acquire) {
            return latest;
        }
        peek_due().map_or(latest, |due| due.min(latest))
    }

    /// Stops CEF: every browser must have closed (`on_before_close`).
    pub fn shutdown(self) -> bool {
        view::close_held_manager();
        stop_pump_timer();
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut idle_since = None;
        loop {
            let secondary = SECONDARY_BROWSERS
                .with_borrow(|browsers| browsers.values().cloned().collect::<Vec<_>>());
            for browser in secondary {
                if let Some(host) = browser.host() {
                    host.close_browser(1);
                }
            }
            do_message_loop_work();
            let closed = live_browsers() == 0 && SECONDARY_BROWSERS.with_borrow(BTreeMap::is_empty);
            if closed {
                let since = idle_since.get_or_insert_with(Instant::now);
                if since.elapsed() >= Duration::from_millis(50) {
                    break;
                }
            } else {
                idle_since = None;
            }
            if Instant::now() >= deadline {
                tracing::error!("CEF windows did not finish closing before shutdown");
                return false;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        shutdown();
        true
    }
}

fn cef_path(path: &Path) -> CefString {
    CefString::from(path.to_string_lossy().as_ref())
}

#[cfg(test)]
mod pump_tests {
    use super::*;

    /// The turns asked for are one for the process: one test at a time.
    static SERIAL: Mutex<()> = Mutex::new(());

    #[test]
    fn a_maintenance_timer_does_not_keep_the_fallback_busy() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_due();
        let now = Instant::now();
        let previous = LAST_ACTIVITY.replace(Some(now - BUSY_FOR - Duration::from_secs(1)));
        let runtime = Runtime {
            last_pump: Cell::new(now),
            data_dir: PathBuf::new(),
        };
        runtime.schedule(Duration::from_secs(60));
        let delay = fallback_delay(Instant::now(), LAST_ACTIVITY.get());
        let scheduled = take_due();
        LAST_ACTIVITY.set(previous);
        assert_eq!(delay, IDLE_PUMP_DELAY);
        assert!(scheduled.is_some_and(|at| at >= now + Duration::from_secs(60)));
    }

    #[test]
    fn the_loop_comes_back_often_only_while_cef_is_busy() {
        let now = Instant::now();
        assert_eq!(fallback_delay(now, None), MAX_PUMP_DELAY);
        assert_eq!(fallback_delay(now, Some(now)), MAX_PUMP_DELAY);
        let quiet = now + BUSY_FOR + Duration::from_millis(1);
        assert_eq!(fallback_delay(quiet, Some(now)), IDLE_PUMP_DELAY);
        assert!(IDLE_PUMP_DELAY >= Duration::from_secs(1));
    }

    #[test]
    fn a_later_request_replaces_the_one_for_later_before_it() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_due();
        let now = Instant::now();
        record_due(now + Duration::from_millis(500));
        record_due(now + Duration::from_secs(20));
        // The first one is not in force any more: its time is no turn.
        assert!(!take_due_reached(now + Duration::from_secs(1)));
        assert!(take_due_reached(now + Duration::from_secs(21)));
        assert!(peek_due().is_none());
    }

    #[test]
    fn a_turn_at_once_leaves_the_one_for_later() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_due();
        let now = Instant::now();
        record_due(now + Duration::from_secs(20));
        record_due(now);
        assert!(take_due_reached(Instant::now()));
        // Done at once, the one for later still stands.
        assert!(peek_due().is_some_and(|at| at > now + Duration::from_secs(19)));
        assert!(!take_due_reached(Instant::now()));
        assert!(take_due_reached(now + Duration::from_secs(21)));
    }

    #[test]
    fn a_turn_asked_for_later_is_not_lost_to_an_earlier_one() {
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_due();
        let now = Instant::now();
        record_due(now + Duration::from_secs(30));
        // A turn done now (the fallback, or another reason) leaves it.
        assert!(!take_due_reached(now));
        assert!(peek_due().is_some_and(|at| at > now));
        // Once it has come, it is taken.
        assert!(take_due_reached(now + Duration::from_secs(31)));
        assert!(peek_due().is_none());
    }

    #[test]
    fn immediate_cef_wakes_coalesce_until_taken() {
        use std::sync::atomic::AtomicUsize;
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_due();
        IMMEDIATE_WAKE_QUEUED.store(false, Ordering::Release);
        if let Ok(mut last) = LAST_PUMP_AT.lock() {
            *last = None;
        }
        assert_eq!(min_immediate_gap(0), MIN_IDLE_PUMP_GAP);
        assert_eq!(min_immediate_gap(1), MIN_LOADING_PUMP_GAP);
        let wakes = Arc::new(AtomicUsize::new(0));
        let seen = wakes.clone();
        let wake: Wake = Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        schedule_from_cef(&wake, Duration::ZERO);
        schedule_from_cef(&wake, Duration::ZERO);
        schedule_from_cef(&wake, Duration::from_millis(1));
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
        assert!(take_due_reached(Instant::now()));
        schedule_from_cef(&wake, Duration::ZERO);
        assert_eq!(wakes.load(Ordering::SeqCst), 2);
        IMMEDIATE_WAKE_QUEUED.store(false, Ordering::Release);
        let _ = take_due();
    }

    #[test]
    fn delayed_cef_work_does_not_wake_ui_immediately() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        let _serial = SERIAL.lock().unwrap_or_else(|e| e.into_inner());
        let _ = take_due();
        let wakes = Arc::new(AtomicUsize::new(0));
        let seen = wakes.clone();
        let wake: Wake = Arc::new(move |_| {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        start_pump_timer(wake.clone());
        schedule_from_cef(&wake, Duration::from_millis(80));
        std::thread::sleep(Duration::from_millis(25));
        assert_eq!(
            wakes.load(Ordering::SeqCst),
            0,
            "delayed schedule must not wake UI thread immediately"
        );
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline && wakes.load(Ordering::SeqCst) == 0 {
            std::thread::sleep(Duration::from_millis(5));
        }
        stop_pump_timer();
        assert_eq!(wakes.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn secondary_request_context_mapping_and_fail_closed_policy() {
        // The folders host_cef::folder_of makes.
        assert_eq!(
            context_name_from_cache_path(r"C:\Users\u\AppData\Local\Velocity\cef\context-default")
                .as_deref(),
            Some(crate::tabs::DEFAULT_CONTEXT)
        );
        assert_eq!(
            context_name_from_cache_path(r"C:\Users\u\AppData\Local\Velocity\cef\context-proxy-42")
                .as_deref(),
            Some("proxy:42")
        );
        // Anything else is of no context known: in memory, or another folder.
        for unknown in [
            "",
            r"C:\Users\u\AppData\Local\Velocity\cef\context-proxy-bad",
            r"C:\Users\u\AppData\Local\Velocity\proxy-42",
            r"C:\Users\u\AppData\Local\Velocity\Default",
        ] {
            assert_eq!(context_name_from_cache_path(unknown), None, "{unknown}");
        }

        assert!(should_refuse_secondary_network(
            Some("proxy:42"),
            false,
            false,
            "https://example.com/"
        ));
        assert!(should_refuse_secondary_network(
            Some("proxy:42"),
            true,
            false,
            "wss://example.com/"
        ));
        assert!(!should_refuse_secondary_network(
            Some("proxy:42"),
            true,
            true,
            "https://example.com/"
        ));
        assert!(!should_refuse_secondary_network(
            Some("proxy:42"),
            false,
            false,
            "chrome-extension://abcdef/bg.js"
        ));
        assert!(!should_refuse_secondary_network(
            Some(crate::tabs::DEFAULT_CONTEXT),
            false,
            false,
            "https://example.com/"
        ));
        // No context known: no network.
        assert!(should_refuse_secondary_network(
            None,
            true,
            true,
            "https://example.com/"
        ));
    }

    #[test]
    fn disabled_features_keep_alloy_crash_guards() {
        assert!(DISABLED_FEATURES.contains(&"GlicActorUi"));
        assert!(DISABLED_FEATURES.contains(&"FedCm"));
    }

    #[test]
    fn media_stream_never_bypasses_site_prompts() {
        assert!(!SWITCHES.contains(&"enable-media-stream"));
        assert!(!SWITCHES.contains(&"use-fake-ui-for-media-stream"));
        assert!(!SWITCHES.contains(&"use-fake-device-for-media-stream"));
    }
}
