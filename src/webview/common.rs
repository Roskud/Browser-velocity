//! What the browser's views are made with and report, whatever the engine:
//! shared by the Windows CEF views (`host_cef.rs`) and the Linux development
//! shell (`host_linux.rs`).

use std::{
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use super::events::{ViewEvent, ViewId};
use crate::{
    browser::layout::Rect,
    navigation::internal::UrlFlavor,
    security::{
        attribution::{Attribution, NavKind, Verdict},
        url_policy::{decide_navigation, NavContext, NavDecision},
    },
};

/// Graphite background painted before a document renders (no white flash).
pub const BACKGROUND: (u8, u8, u8, u8) = (21, 21, 21, 255);
/// The same for the light theme (no dark flash): `--bg-0` of the light theme
/// in `ui/css/tokens.css`.
pub const LIGHT_BACKGROUND: (u8, u8, u8, u8) = (239, 239, 237, 255);

/// Matches `--radius-m` in `ui/css/tokens.css`: the corner radius the
/// overlay's own page draws its popup box with. Windows clips the window
/// itself to the same curve, so the plain rectangle the engine otherwise
/// gives it does not show a sharp corner past the page's own rounded border.
#[cfg_attr(not(windows), allow(dead_code))]
pub const POPUP_RADIUS_DIP: f64 = 10.0;

/// A CSS radius, in the document's own DPI-independent pixels, as the
/// physical pixels a window-clipping API needs at `dpi` (96 = 100%).
#[cfg_attr(not(windows), allow(dead_code))]
pub fn physical_radius_px(radius_dip: f64, dpi: u32) -> i32 {
    (radius_dip * dpi as f64 / 96.0).round().max(0.0) as i32
}

/// How windows and views are to look around what they show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Appearance {
    /// The browser's own interface.
    pub theme: crate::settings::Theme,
    /// Independent preference for web content.
    pub website_theme: crate::settings::WebsiteTheme,
    /// Whether that comes out dark at the moment: for "system", what the
    /// operating system says.
    pub dark: bool,
}

impl Appearance {
    /// The color painted until a document has rendered.
    pub fn background(self) -> (u8, u8, u8, u8) {
        if self.dark {
            BACKGROUND
        } else {
            LIGHT_BACKGROUND
        }
    }
}

/// Where WebViews are embedded.
pub struct Parent<'a> {
    pub window: &'a tao::window::Window,
    #[cfg(not(windows))]
    pub fixed: &'a gtk::Fixed,
}

/// Delivers a WebView's events to the browser.
#[derive(Clone)]
pub struct ViewSink {
    deliver: Rc<dyn Fn(ViewEvent)>,
    fork: Option<Rc<dyn Fn(ViewId) -> ViewSink>>,
}

impl ViewSink {
    pub fn new(deliver: impl Fn(ViewEvent) + 'static) -> ViewSink {
        ViewSink {
            deliver: Rc::new(deliver),
            fork: None,
        }
    }

    /// Creates a sink for `view` that can also fork sibling sinks for child
    /// popup views routed to the same window event loop.
    pub fn for_window(view: ViewId, deliver_for: impl Fn(ViewId, ViewEvent) + 'static) -> ViewSink {
        let shared: Rc<dyn Fn(ViewId, ViewEvent)> = Rc::new(deliver_for);
        fn make(view: ViewId, shared: Rc<dyn Fn(ViewId, ViewEvent)>) -> ViewSink {
            let deliver_shared = shared.clone();
            let fork_shared = shared;
            ViewSink {
                deliver: Rc::new(move |event| (deliver_shared)(view, event)),
                fork: Some(Rc::new(move |child_view| {
                    make(child_view, fork_shared.clone())
                })),
            }
        }
        make(view, shared)
    }

    /// Creates a sibling sink for a newly adopted popup view, if supported.
    pub fn fork_for_view(&self, view: ViewId) -> Option<ViewSink> {
        self.fork.as_ref().map(|make| make(view))
    }

    pub fn send(&self, event: ViewEvent) {
        (self.deliver)(event)
    }
}

/// The extensions the engine of a context should have (see
/// `crate::extensions`), and who to tell what it made of them.
pub struct ExtensionPlan {
    pub wanted: Vec<crate::extensions::store::Wanted>,
    /// Called once, from inside the engine's message handling: it must only
    /// pass the report on.
    pub done: Box<dyn FnOnce(crate::extensions::EngineReport)>,
}

/// What an engine is told when a plan is carried out: worked out from the
/// engine's record (see `crate::extensions::store::read_synced`) at that
/// moment, not when the plan was left - only one plan is with the engine at
/// a time, so the record then says what the earlier ones did.
#[cfg_attr(not(windows), allow(dead_code))]
pub struct ExtensionOrder {
    pub wanted: Vec<crate::extensions::store::Wanted>,
    /// Identifiers to install again although the engine has them: their
    /// files are new.
    pub renew: Vec<String>,
    /// What the browser gave this engine before: the only extensions taken
    /// away from it when they are not wanted. The engine lists extensions of
    /// its own as well, and those are not the browser's to remove.
    pub given_before: Vec<String>,
    pub done: Box<dyn FnOnce(crate::extensions::EngineReport)>,
}

/// Keeps WebRTC to the proxy in the documents of a guarded context (see
/// `webrtc_guard.js`).
pub const WEBRTC_GUARD: &str = include_str!("webrtc_guard.js");

/// Passive, event-driven media playback watcher injected into web documents so
/// CEF tabs report audible playback for the tab speaker indicator and
/// background-tab lifecycle protection (never touches built-in prototypes and
/// sends zero messages on silent pages).
#[cfg_attr(not(windows), allow(dead_code))]
pub const AUDIO_WATCH_SCRIPT: &str = r#"(() => {
  try {
    if (location.protocol !== "https:" && location.protocol !== "http:") return;
    if (window.__velocityAudioWatch) return;
    Object.defineProperty(window, "__velocityAudioWatch", { value: true });
    let post = null;
    const send = (playing) => {
      try {
        if (!post) {
          const bridge = (window.ipc && typeof window.ipc.postMessage === "function")
            ? window.ipc
            : (window.chrome && window.chrome.webview && typeof window.chrome.webview.postMessage === "function" ? window.chrome.webview : null);
          if (!bridge) return;
          post = bridge.postMessage.bind(bridge);
        }
        post(playing ? '{"velocity_audio":{"playing":true}}' : '{"velocity_audio":{"playing":false}}');
      } catch (_) {}
    };
    const active = new Set();
    let reported = false;
    let observer = null;
    let obsTimer = 0;
    const isAudible = (el) =>
      !!el &&
      el.isConnected !== false &&
      (el.tagName === "AUDIO" || el.tagName === "VIDEO") &&
      !el.paused &&
      !el.ended &&
      !el.muted &&
      (typeof el.volume !== "number" || el.volume > 0);
    const scheduleSync = () => {
      if (obsTimer) return;
      obsTimer = setTimeout(() => {
        obsTimer = 0;
        sync();
      }, 200);
    };
    const sync = () => {
      for (const el of active) {
        if (!isAudible(el)) active.delete(el);
      }
      const now = active.size > 0;
      if (now !== reported) {
        reported = now;
        send(now);
      }
      if (now && !observer && typeof MutationObserver === "function" && document.documentElement) {
        observer = new MutationObserver(scheduleSync);
        observer.observe(document.documentElement, { childList: true, subtree: true });
      } else if (!now && observer) {
        observer.disconnect();
        observer = null;
        if (obsTimer) { clearTimeout(obsTimer); obsTimer = 0; }
      }
    };
    const onMedia = (e) => {
      const el = (e && typeof e.composedPath === "function" && e.composedPath()[0]) || (e && e.target);
      if (!el || (el.tagName !== "AUDIO" && el.tagName !== "VIDEO")) return;
      if (isAudible(el)) active.add(el);
      else active.delete(el);
      sync();
    };
    for (const ev of ["playing", "play", "pause", "ended", "emptied", "volumechange", "abort", "error"]) {
      document.addEventListener(ev, onMedia, true);
    }
    window.addEventListener("pagehide", () => {
      active.clear();
      if (obsTimer) { clearTimeout(obsTimer); obsTimer = 0; }
      if (observer) { observer.disconnect(); observer = null; }
      if (reported) { reported = false; send(false); }
    }, true);
  } catch (_) {}
})();"#;

/// Parses a media-playback state message emitted by [`AUDIO_WATCH_SCRIPT`].
#[cfg_attr(not(windows), allow(dead_code))]
pub fn parse_audio_message(body: &str) -> Option<bool> {
    match body {
        r#"{"velocity_audio":{"playing":true}}"# => Some(true),
        r#"{"velocity_audio":{"playing":false}}"# => Some(false),
        _ => None,
    }
}

pub struct UiSpec {
    pub id: ViewId,
    /// Document inside the UI bundle with its query, e.g. `chrome.html?theme=dark`.
    pub document: String,
    pub bounds: Rect,
    pub visible: bool,
    pub flavor: UrlFlavor,
    pub devtools: bool,
    pub appearance: Appearance,
    /// Whether the window is to be clipped to `POPUP_RADIUS_DIP`'s rounded
    /// corners - a floating popup wants this; the toolbar, square itself
    /// and as wide as the window, does not.
    pub rounded: bool,
}

/// Kinds of engine-held browsing data that can be cleared.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize)]
#[serde(default)]
pub struct DataKinds {
    pub cookies: bool,
    pub cache: bool,
    /// Local storage, IndexedDB, service workers and the like.
    pub site_storage: bool,
    pub saved_passwords: bool,
    pub autofill: bool,
}

impl DataKinds {
    pub fn any(&self) -> bool {
        self.cookies || self.cache || self.site_storage || self.saved_passwords || self.autofill
    }
}

/// What an extension's window is made with.
pub struct ExtensionPopupSpec {
    pub id: ViewId,
    /// The page the extension's manifest names for its toolbar button.
    pub url: String,
    pub bounds: Rect,
    /// Its color scheme, which pages are offered (on Windows).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub appearance: Appearance,
    pub devtools: bool,
    /// What the user chose for forms, as in tabs.
    pub general_autofill: bool,
    #[cfg_attr(not(windows), allow(dead_code))]
    pub password_autosave: bool,
    /// Folder a file the window's own page saves (an extension's "Export",
    /// say) is saved to - the setting as it is when the window opens; a
    /// change while it is still open reaches the next one, as a popup is
    /// opened fresh every time.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub download_dir: PathBuf,
    /// Its pages get `chrome.windows` from Velocity
    /// (`crate::extensions::windows::SHIM`): only for an extension that has
    /// a bridge page open in this engine, which answers the calls.
    pub windows: bool,
}

/// Ordinary documents may leave both html and body transparent. CEF keeps
/// this canvas behind them after first paint, independent of the UI theme.
#[cfg(windows)]
pub const WEB_BACKGROUND: (u8, u8, u8, u8) = (255, 255, 255, 255);

/// What an extension's window shows behind a page that paints no background
/// of its own: white in either theme, as in Chrome's extension windows -
/// such pages are made for that, and their text is black. (The browser's
/// graphite would leave it unreadable.) A page that declares a dark color
/// scheme gets the engine's dark canvas all the same. The window is hidden
/// until its page has been measured, so this is never seen as a flash.
pub const EXTENSION_BACKGROUND: (u8, u8, u8, u8) = (255, 255, 255, 255);

/// State shared between a content view's callbacks and its owner. Callbacks
/// run inside the message loop and must not touch browser state directly, so
/// everything they need to decide synchronously lives here.
pub struct ContentShared {
    /// Platform URL of the document currently committed in the view.
    pub current_url: RefCell<String>,
    /// URL of the main-frame navigation in flight (cleared by the commit).
    pub pending_url: RefCell<String>,
    /// Recent navigations of child frames (see the type).
    pub frame_navigations: crate::privacy::FrameNavigations,
    /// The content filter.
    pub filter: std::sync::Arc<crate::privacy::FilterShared>,
    /// What the browser asked the engine to do, to tell its own navigations
    /// from a page's.
    pub(crate) attribution: Attribution,
    /// When the browser last asked the engine to give this view the focus,
    /// if the engine has not reported the focus since.
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) focus_requested: Cell<Option<std::time::Instant>>,
    pub file_urls_enabled: Cell<bool>,
    /// Messages dropped because they came from a document that is not an
    /// internal page.
    pub rejected_messages: Cell<u64>,
    /// Navigations refused by the policy.
    pub denied_navigations: Cell<u64>,
    /// Folder new downloads are saved to. Reference-counted so that
    /// `attach_downloads` can be given just this cell - live, so a change
    /// of setting still reaches it - instead of the whole `ContentShared`,
    /// which carries navigation-attribution and filter state a download
    /// has no business touching.
    pub download_dir: Rc<RefCell<PathBuf>>,
    /// Ask where to save each download (the "Ask where to save" setting);
    /// live for the same reason as `download_dir`.
    pub ask_download_location: Rc<Cell<bool>>,
    /// Downloads in progress (development shell bookkeeping).
    pub active_downloads: Cell<u32>,
    pub flavor: UrlFlavor,
}

impl ContentShared {
    /// The navigation policy, applied when the engine announces a top-level
    /// navigation. Returns whether it may proceed.
    pub(crate) fn on_navigation(&self, sink: &ViewSink, target: String) -> bool {
        match self.attribution.begin(&target) {
            Verdict::Decide { browser_initiated } => self.decide(sink, target, browser_initiated),
            // The engine tells how this navigation came about, but only to
            // the handler that runs right after this one. `confirm` finishes
            // the decision there, and the navigation is cancelled if need be.
            Verdict::AwaitKind => true,
        }
    }

    /// Finishes the decision `on_navigation` left open, now that the engine
    /// has told how the navigation came about. Returns whether the navigation
    /// may proceed (true as well when nothing was left open).
    #[cfg_attr(not(windows), allow(dead_code))]
    pub(crate) fn confirm(
        &self,
        sink: &ViewSink,
        target: &str,
        kind: NavKind,
        redirected: bool,
    ) -> bool {
        match self.attribution.confirm(target, kind, redirected) {
            Some((target, browser_initiated)) => self.decide(sink, target, browser_initiated),
            None => true,
        }
    }

    fn decide(&self, sink: &ViewSink, target: String, browser_initiated: bool) -> bool {
        let current = self.current_url.borrow().clone();
        let decision = decide_navigation(
            &target,
            &NavContext {
                current_url: &current,
                browser_initiated,
                file_urls_enabled: self.file_urls_enabled.get(),
                flavor: self.flavor,
            },
        );
        match decision {
            NavDecision::Allow => {
                // The content filter must recognize the page the user is
                // going to, so it never blocks it.
                *self.pending_url.borrow_mut() = target.clone();
                self.frame_navigations.clear();
                sink.send(ViewEvent::NavStarting { url: target });
                true
            }
            // The browser decides whether to launch the external application.
            NavDecision::External => {
                // The navigation ends as "aborted"; the browser is told first, so
                // that it keeps the tab's page instead of showing an error for it.
                let scheme = external_scheme(&target);
                sink.send(ViewEvent::ExternalStarting {
                    url: target.clone(),
                });
                if !scheme.is_empty() {
                    sink.send(ViewEvent::ExternalProtocol {
                        url: target,
                        origin: current,
                        app_name: scheme.clone(),
                        scheme,
                        user_initiated: browser_initiated,
                    });
                }
                false
            }
            NavDecision::Deny(_) => {
                self.denied_navigations
                    .set(self.denied_navigations.get() + 1);
                sink.send(ViewEvent::NavigationDenied { url: target });
                false
            }
        }
    }
}

fn external_scheme(url: &str) -> String {
    url.split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

#[derive(Clone, Debug)]
pub struct ContentSettings {
    pub devtools: bool,
    pub file_urls: bool,
    pub general_autofill: bool,
    pub password_autosave: bool,
    pub appearance: Appearance,
    pub download_dir: PathBuf,
    /// Ask for a file name and folder before each download is saved.
    pub ask_download_location: bool,
    pub block_notification_requests: bool,
    /// The content filter shared by every view of the profile.
    pub filter: std::sync::Arc<crate::privacy::FilterShared>,
    /// The engine's own tracking prevention level.
    pub tracking: crate::settings::TrackingLevel,
    /// Web pages get the password page script (`passwords::assist`): saved
    /// passwords may be offered to them, or what they sign in with saved.
    pub password_assist: bool,
    /// The page tools script (Link Peek, Smart Selection) for web pages;
    /// none when both are turned off.
    pub page_tools: Option<String>,
    /// An extension is installed in the profile (turned on or not): its
    /// tabs are to be what extensions see (on CEF, pages of Chrome's
    /// runtime), so that turning one on needs no tab made again.
    pub extensions_run: bool,
}

pub struct ContentSpec {
    pub id: ViewId,
    /// Platform URL to load first (a browser-initiated navigation).
    pub url: Option<String>,
    pub bounds: Rect,
    pub visible: bool,
    pub private: bool,
    pub flavor: UrlFlavor,
    pub settings: ContentSettings,
}

/// Counts a tab view in its network context for as long as the view exists.
pub(crate) struct LiveView(Rc<Cell<usize>>);

impl LiveView {
    pub(crate) fn new(counter: &Rc<Cell<usize>>) -> LiveView {
        counter.set(counter.get() + 1);
        LiveView(counter.clone())
    }
}

impl Drop for LiveView {
    fn drop(&mut self) {
        self.0.set(self.0.get().saturating_sub(1));
    }
}

/// A cookie as the engine keeps it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StoredCookie {
    pub name: String,
    pub value: String,
    /// With a leading dot for a cookie of the domain and its subdomains.
    pub domain: String,
    pub path: String,
    pub expires_unix_s: Option<i64>,
    pub is_session: bool,
    pub secure: bool,
    pub http_only: bool,
    pub same_site: crate::migration::SameSite,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadAction {
    Pause,
    Resume,
    Cancel,
}

#[derive(Debug, thiserror::Error)]
pub enum HostError {
    #[cfg(all(shell, not(windows)))]
    #[error("WebView error: {0}")]
    Wry(#[from] wry::Error),
    #[error("{0}")]
    Platform(String),
}

pub type Result<T> = std::result::Result<T, HostError>;

/// A network context (profile/proxy group) with its own user data folder and
/// browser arguments. Tabs with different proxy settings live in different
/// contexts.
pub struct NetContext {
    pub name: String,
    pub data_dir: PathBuf,
    pub browser_args: String,
    /// Loopback port of the Velocity gateway serving this context, if any.
    pub gateway_port: Option<u16>,
    /// Number of tab views that currently live in this context.
    pub(crate) live: Rc<Cell<usize>>,
    /// The engine of this context is started with extensions allowed.
    pub extensions: bool,
    /// WebRTC must not send UDP around the proxy here: every document of
    /// the context gets [`WEBRTC_GUARD`] as defense in depth alongside the
    /// engine switch.
    pub webrtc_guarded: bool,
    /// What the engine should run for extensions, waiting for a view of
    /// this context through which it can be told.
    pub(crate) extension_plan: Option<ExtensionPlan>,
    /// When the engine was last told a plan it has not answered yet. One
    /// plan at a time: each is worked out from what the engine has at that
    /// moment, and two at once would each see what the other is changing.
    pub(crate) extension_plan_told: Rc<Cell<Option<std::time::Instant>>>,
    #[cfg(not(windows))]
    pub(crate) web_context: wry::WebContext,
}

impl NetContext {
    pub fn new(
        name: &str,
        data_dir: PathBuf,
        browser_args: String,
        gateway_port: Option<u16>,
        extensions: bool,
    ) -> NetContext {
        NetContext {
            extensions,
            webrtc_guarded: false,
            extension_plan: None,
            extension_plan_told: Rc::new(Cell::new(None)),
            name: name.to_string(),
            #[cfg(not(windows))]
            web_context: wry::WebContext::new(Some(data_dir.clone())),
            data_dir,
            browser_args,
            gateway_port,
            live: Rc::new(Cell::new(0)),
        }
    }

    /// How many tab views live in this context right now. While it is not
    /// zero the context's data folder is in use by the web engine.
    pub fn live_views(&self) -> usize {
        self.live.get()
    }
}

impl NetContext {
    /// Leaves a plan for the engine of this context. It is carried out
    /// through the next view created in the context, or through one that is
    /// there ([`ContentView::apply_extension_plan`]) - after the plan the
    /// engine is busy with, if it is busy with one; a plan left before that
    /// replaces the one before it, which is told so.
    pub fn plan_extensions(&mut self, plan: ExtensionPlan) {
        if let Some(previous) = self.extension_plan.replace(plan) {
            (previous.done)(crate::extensions::EngineReport {
                unavailable: Some("replaced by a newer plan".into()),
                ..Default::default()
            });
        }
    }

    /// The waiting plan as an order for the engine, if there is one and
    /// the engine is not busy with another (the caller comes back when that
    /// one has been answered). `record_dir` keeps what the browser gave this
    /// engine. A context without extensions answers the plan at once and
    /// gives no order.
    pub fn extension_order(&mut self, record_dir: &std::path::Path) -> Option<ExtensionOrder> {
        // An answer that does not come - the view it was asked through is
        // gone, say - must not keep every later plan waiting.
        const GIVEN_UP_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
        if self
            .extension_plan_told
            .get()
            .is_some_and(|told| told.elapsed() < GIVEN_UP_AFTER)
        {
            return None;
        }
        let plan = self.extension_plan.take()?;
        if !self.extensions {
            (plan.done)(crate::extensions::EngineReport {
                unavailable: Some(if cfg!(windows) {
                    "extensions are not allowed in this run of the engine".into()
                } else {
                    "extensions are not supported in the Linux development shell".into()
                }),
                ..Default::default()
            });
            return None;
        }
        use crate::extensions::store;
        let ExtensionPlan { wanted, done } = plan;
        let synced = store::read_synced(record_dir);
        // A version the engine was not given yet is installed over the one
        // it has.
        let renew = wanted
            .iter()
            .filter(|extension| synced.get(&extension.id) != Some(&extension.directory))
            .map(|extension| extension.id.clone())
            .collect();
        // Written down before the engine has them: should its answer never
        // come, they are still known as the browser's.
        let ahead = store::synced_ahead(
            &synced,
            wanted.iter().map(|extension| extension.id.as_str()),
        );
        if ahead != synced {
            store::write_synced(record_dir, &ahead);
        }
        let given_before: Vec<String> = synced.into_keys().collect();
        let told = self.extension_plan_told.clone();
        let asked = std::time::Instant::now();
        told.set(Some(asked));
        Some(ExtensionOrder {
            wanted,
            renew,
            given_before: given_before.clone(),
            done: Box::new(move |mut report| {
                report.given_before = given_before;
                // An answer after this plan was given up on: a later plan
                // may have been told since, and what this one saw is not
                // written down.
                report.late = told.get() != Some(asked);
                if !report.late {
                    told.set(None);
                }
                done(report)
            }),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_css_radius_scales_with_the_windows_dpi() {
        // 100%: the document's own pixels are the window's.
        assert_eq!(physical_radius_px(10.0, 96), 10);
        // 150% and 200%: the same curve, as many physical pixels wide.
        assert_eq!(physical_radius_px(10.0, 144), 15);
        assert_eq!(physical_radius_px(10.0, 192), 20);
        // Rounds rather than truncating, and never goes negative.
        assert_eq!(physical_radius_px(10.0, 120), 13);
        assert_eq!(physical_radius_px(0.0, 192), 0);
    }

    #[test]
    fn external_protocol_navigation_emits_starting_and_protocol_events() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let recorded = events.clone();
        let sink = ViewSink::new(move |event| recorded.borrow_mut().push(event));
        let shared = ContentShared {
            current_url: RefCell::new("https://example.com/contact".to_string()),
            pending_url: RefCell::new(String::new()),
            frame_navigations: crate::privacy::FrameNavigations::default(),
            filter: std::sync::Arc::new(crate::privacy::FilterShared::default()),
            attribution: Attribution::new(UrlFlavor::CustomScheme, None),
            focus_requested: Cell::new(None),
            file_urls_enabled: Cell::new(false),
            rejected_messages: Cell::new(0),
            denied_navigations: Cell::new(0),
            download_dir: Rc::new(RefCell::new(PathBuf::new())),
            ask_download_location: Rc::new(Cell::new(false)),
            active_downloads: Cell::new(0),
            flavor: UrlFlavor::CustomScheme,
        };

        assert!(!shared.on_navigation(&sink, "mailto:support@example.com".into()));
        let events = events.borrow();
        assert_eq!(events.len(), 2);
        assert_eq!(
            events[0],
            ViewEvent::ExternalStarting {
                url: "mailto:support@example.com".into()
            }
        );
        assert_eq!(
            events[1],
            ViewEvent::ExternalProtocol {
                url: "mailto:support@example.com".into(),
                origin: "https://example.com/contact".into(),
                scheme: "mailto".into(),
                app_name: "mailto".into(),
                user_initiated: false,
            }
        );
    }

    #[test]
    fn view_sink_forks_sibling_views_recursively() {
        let seen: Rc<RefCell<Vec<(ViewId, String)>>> = Rc::default();
        let captured = seen.clone();
        let parent = ViewSink::for_window(10, move |view, event| {
            if let ViewEvent::TitleChanged(title) = event {
                captured.borrow_mut().push((view, title));
            }
        });
        let child = parent.fork_for_view(20).expect("window sink forks");
        let grandchild = child.fork_for_view(30).expect("child sink forks too");
        parent.send(ViewEvent::TitleChanged("parent".into()));
        child.send(ViewEvent::TitleChanged("child".into()));
        grandchild.send(ViewEvent::TitleChanged("grandchild".into()));
        assert_eq!(
            *seen.borrow(),
            vec![
                (10, "parent".to_string()),
                (20, "child".to_string()),
                (30, "grandchild".to_string()),
            ]
        );
        assert!(ViewSink::new(|_| {}).fork_for_view(99).is_none());
    }
}
