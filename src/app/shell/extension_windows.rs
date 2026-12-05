//! The windows extensions open of their own (`chrome.windows`), and the
//! bridge pages through which they ask for them. What an extension is given
//! for that, and the rules a call is answered by, are in
//! `crate::extensions::windows`.
//!
//! For each extension that runs in the engine of ordinary tabs and has
//! Velocity's files for windows, Velocity keeps its bridge page open,
//! unseen, in a window of its own that is never shown. A call that comes
//! through it is answered here. The browser's window is described as it is;
//! a page of the same extension opens in a window of Velocity's - a window
//! of the system with that page alone in it, which the extension can find
//! among its tabs, move, focus and close, and hears of when the user closes
//! it. A website asked for goes to a tab, as any other; the address of
//! another extension, a file or the browser's own pages, nowhere.
//!
//! The engines of proxy-bound tabs run extensions as well, but have no
//! bridge: there the calls fail as they did before (docs/LIMITATIONS.md).

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::WindowEvent,
    event_loop::EventLoopWindowTarget,
    window::{Fullscreen, Window, WindowBuilder, WindowId},
};

use super::{state::AppAction, App, UserEvent};
use crate::extensions::runtime::calls::Pending;
use crate::extensions::runtime::shared;
use crate::extensions::runtime::tabs::TabInfo;
use crate::extensions::runtime::windows_api::WindowInfo;
use crate::{
    browser::{commands::Command, layout::Rect},
    extensions::{
        id::extension_of_url,
        windows::{self as rules, Bounds, Kind, Placement, Request, TabFacts, Target, WindowFacts},
    },
    tabs::{InsertAt, DEFAULT_CONTEXT},
    webview::{
        events::{ViewEvent, ViewId},
        host::{create_extension_popup_view, ExtensionPopupSpec, ExtensionPopupView},
    },
};

/// How many windows one extension may have open at once.
const MAX_WINDOWS: usize = 8;
/// A bridge page that has not said it is there this long after it was
/// opened is reported in the log (once).
const BRIDGE_PATIENCE: Duration = Duration::from_secs(20);

/// When, after an extension's window closed, the page of the browser's
/// window is given the focus: at once, and again while the system settles
/// which window is active. (Given it only at once, the page went without:
/// the system then gave the focus to the window itself; given it a while
/// later, it had it.)
///
/// The engine lets the closed window's page go some time after: going, it
/// may take the focus with it, so the tries go on for a few seconds - and
/// stop as soon as the user does something in the browser (see
/// `App::on_user_event`).
const PAGE_FOCUS_TRIES_MS: [std::time::Duration; 7] = [
    std::time::Duration::from_millis(0),
    std::time::Duration::from_millis(150),
    std::time::Duration::from_millis(400),
    std::time::Duration::from_millis(900),
    std::time::Duration::from_millis(1500),
    std::time::Duration::from_millis(2500),
    std::time::Duration::from_millis(3500),
];

/// The bridges, the windows, and the windows asked for.
pub struct ExtensionWindows {
    /// The unseen window the bridge pages live in.
    host: Option<Window>,
    bridges: Vec<Bridge>,
    windows: Vec<OwnWindow>,
    /// Windows asked for and not made yet: they need the event loop.
    asked: Vec<Asked>,
    /// The extensions that run in the engine of ordinary tabs and have
    /// Velocity's files for windows: a bridge each.
    wanted: Vec<String>,
    next_window: i64,
    next_tab: i64,
    /// Windows opened and calls answered since the start (the self-test).
    pub opened: u64,
    pub calls: u64,
    /// Times the system gave one of its windows the focus (the self-test:
    /// a desktop with nobody at it may give none).
    pub focus_given: u64,
    /// A window that had the focus closed: the page it was opened over gets
    /// the focus back (`App::refocus_after_extension_window`).
    refocus: bool,
    /// What `close` found of the focus (the self-test's report).
    closed_focus: Vec<String>,
}

impl Default for ExtensionWindows {
    fn default() -> Self {
        ExtensionWindows {
            host: None,
            bridges: Vec::new(),
            windows: Vec::new(),
            asked: Vec::new(),
            wanted: Vec::new(),
            next_window: rules::FIRST_WINDOW_ID,
            next_tab: rules::FIRST_TAB_ID,
            opened: 0,
            calls: 0,
            focus_given: 0,
            refocus: false,
            closed_focus: Vec::new(),
        }
    }
}

struct Bridge {
    extension: String,
    context: String,
    view: ExtensionPopupView,
    /// Its page said it is there.
    ready: bool,
    opened: Instant,
    /// It was reported in the log as not there yet.
    late: bool,
}

/// A window of Velocity's with a page of an extension in it.
struct OwnWindow {
    id: i64,
    tab: i64,
    extension: String,
    context: String,
    kind: Kind,
    // The view goes before its window: the engine's view is closed first.
    view: ExtensionPopupView,
    window: Window,
    title: String,
    loading: bool,
    /// The system last said it had the focus (its focus events): asked
    /// when it closes, the window may already have handed the focus on.
    focused: bool,
    /// The browser's window it was opened over, which owns it: the system
    /// keeps it above that window, and makes that window active again when
    /// it closes (not whichever program's window is next).
    owner: Option<WindowId>,
}

/// A window asked for, to be made with the event loop at hand.
struct Asked {
    extension: String,
    context: String,
    url: String,
    kind: Kind,
    focused: bool,
    placement: Placement,
    state: Option<String>,
    /// The call to answer once it is made.
    call: u64,
    /// Where the browser runs the extensions itself (Servo): the host's
    /// request this answers (`call` is then of no use).
    pending: Option<Pending>,
}

/// What a bridge page sends (`velocity/bridge.js`).
#[derive(serde::Deserialize)]
struct Message {
    windows: Call,
}

#[derive(serde::Deserialize)]
struct Call {
    #[serde(default)]
    ready: bool,
    #[serde(default)]
    id: u64,
    #[serde(default)]
    method: String,
    #[serde(default)]
    args: Vec<Value>,
    #[serde(default)]
    from: String,
}

fn state_of(window: &Window) -> &'static str {
    if window.is_minimized() {
        "minimized"
    } else if window.fullscreen().is_some() {
        "fullscreen"
    } else if window.is_maximized() {
        "maximized"
    } else {
        "normal"
    }
}

/// Where a window of the system is, outer frame and all, in logical pixels.
fn bounds_of(window: &Window) -> Bounds {
    let scale = window.scale_factor();
    let position = window
        .outer_position()
        .map(|position| position.to_logical::<f64>(scale))
        .unwrap_or(LogicalPosition::new(0.0, 0.0));
    let size = window.outer_size().to_logical::<f64>(scale);
    Bounds {
        left: position.x,
        top: position.y,
        width: size.width,
        height: size.height,
    }
}

/// The same address but for its fragment.
fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

impl OwnWindow {
    fn facts(&self) -> WindowFacts {
        let inner = self
            .window
            .inner_size()
            .to_logical::<f64>(self.window.scale_factor());
        WindowFacts {
            id: self.id,
            kind: self.kind,
            focused: self.window.is_focused(),
            bounds: bounds_of(&self.window),
            state: state_of(&self.window),
            tab: Some(TabFacts {
                id: self.tab,
                window_id: self.id,
                url: self.view.url(),
                title: self.title.clone(),
                loading: self.loading,
                width: inner.width,
                height: inner.height,
            }),
        }
    }

    /// The page fills the window.
    fn fit(&self) {
        let inner = self
            .window
            .inner_size()
            .to_logical::<f64>(self.window.scale_factor());
        self.view
            .set_bounds(Rect::new(0.0, 0.0, inner.width, inner.height));
    }
}

impl ExtensionWindows {
    /// Is `window` one of the windows of this module - the unseen one of the
    /// bridges, or one with an extension's page in it?
    pub fn owns(&self, window: WindowId) -> bool {
        self.host.as_ref().is_some_and(|host| host.id() == window)
            || self.windows.iter().any(|own| own.window.id() == window)
    }

    /// The view of an extension's window, by its identifier (its downloads
    /// are controlled through it).
    pub fn view_by_id(&self, view: ViewId) -> Option<&ExtensionPopupView> {
        self.windows
            .iter()
            .map(|own| &own.view)
            .find(|own| own.id == view)
    }

    /// The windows open, as the runtime of the browser knows windows and
    /// their one tab each (`App::tell_extensions_the_browser`).
    pub(crate) fn for_host(&self) -> Vec<(WindowInfo, TabInfo)> {
        self.windows
            .iter()
            .map(|own| {
                let facts = own.facts();
                let tab = facts.tab.clone();
                (
                    WindowInfo {
                        id: own.id as u64,
                        kind: own.kind,
                        left: facts.bounds.left as i64,
                        top: facts.bounds.top as i64,
                        width: facts.bounds.width as i64,
                        height: facts.bounds.height as i64,
                        state: facts.state,
                        private: false,
                    },
                    TabInfo {
                        id: own.tab as u64,
                        window_id: own.id as u64,
                        index: 0,
                        url: tab.as_ref().map(|tab| tab.url.clone()).unwrap_or_default(),
                        title: own.title.clone(),
                        favicon_url: None,
                        active: true,
                        loading: own.loading,
                        width: tab.as_ref().map_or(0, |tab| tab.width as u32),
                        height: tab.as_ref().map_or(0, |tab| tab.height as u32),
                        ..TabInfo::default()
                    },
                )
            })
            .collect()
    }

    /// The windows open, as `(extension, address, window id)` (the
    /// self-test).
    pub fn open_windows(&self) -> Vec<(String, String, i64)> {
        self.windows
            .iter()
            .map(|own| (own.extension.clone(), own.view.url(), own.id))
            .collect()
    }

    /// The bridges, as `(extension, whether its page said it is there)`
    /// (the self-test).
    pub fn bridges(&self) -> Vec<(String, bool)> {
        self.bridges
            .iter()
            .map(|bridge| (bridge.extension.clone(), bridge.ready))
            .collect()
    }

    fn bridge(&self, context: &str, extension: &str) -> Option<&Bridge> {
        self.bridges
            .iter()
            .find(|bridge| bridge.context == context && bridge.extension == extension)
    }

    /// Hands Velocity's answer to call `call` to the bridge page that made it.
    fn answer(&self, context: &str, extension: &str, call: u64, result: Result<Value, String>) {
        let Some(bridge) = self.bridge(context, extension) else {
            return;
        };
        let answer = match result {
            Ok(value) => json!({ "value": value }),
            Err(error) => json!({ "error": error }),
        };
        bridge.view.eval(&format!(
            "window.__velocityWindowsAnswer({call}, {answer});"
        ));
    }

    /// Tells every part of the extension of `name` (`onRemoved`, ...).
    fn tell(&self, context: &str, extension: &str, name: &str, args: Value) {
        let Some(bridge) = self.bridge(context, extension) else {
            return;
        };
        bridge.view.eval(&format!(
            "window.__velocityWindowsEvent({}, {args});",
            json!(name)
        ));
    }

    /// Closes a window of an extension's, and tells the extension.
    fn close(&mut self, id: i64, why: &str) -> bool {
        let Some(index) = self.windows.iter().position(|own| own.id == id) else {
            return false;
        };
        let own = self.windows.remove(index);
        // The focus goes back to the page from a window that had it, or
        // while the user is in the browser at all (the system may have told
        // of the window losing the focus as it went); one closed while the
        // user is in another program takes nothing from it.
        let had_focus = own.focused || own.window.is_focused();
        let in_browser = super::platform::foreground_is_ours();
        tracing::debug!(extension = %own.extension, id, why, had_focus, in_browser, "an extension's window closes");
        self.closed_focus.push(format!(
            "closed: had the focus {had_focus}, the browser in front {in_browser}"
        ));
        self.tell(&own.context, &own.extension, "onRemoved", json!([id]));
        own.view.set_visible(false);
        drop(own);
        self.refocus |= had_focus || in_browser;
        true
    }

    /// What was found of the focus as windows closed since last asked (the
    /// self-test's report).
    pub fn take_closed_focus(&mut self) -> Vec<String> {
        std::mem::take(&mut self.closed_focus)
    }

    /// Closes the windows the browser's window `owner` owns, before it goes:
    /// the system would take them with it, unasked.
    pub(crate) fn close_owned_by(&mut self, owner: WindowId) {
        let owned: Vec<i64> = self
            .windows
            .iter()
            .filter(|own| own.owner == Some(owner))
            .map(|own| own.id)
            .collect();
        for id in owned {
            self.close(id, "the browser's window it was opened over closed");
        }
    }

    /// Was a window closed since this was last asked?
    pub fn take_refocus(&mut self) -> bool {
        std::mem::take(&mut self.refocus)
    }

    /// The bridges and windows of `context` go: its engine is gone, and
    /// they with it. The bridges come back with the engine (`work`).
    pub fn forget_context(&mut self, context: &str) {
        self.windows.retain(|own| own.context != context);
        self.bridges.retain(|bridge| bridge.context != context);
        self.asked.retain(|asked| asked.context != context);
    }
}

impl App {
    /// What runs in the engine of ordinary tabs changed (`present`, as it
    /// reported it): each extension of these that has Velocity's files for
    /// windows gets its bridge, and those that went lose theirs, and their
    /// windows.
    pub(crate) fn extension_bridges_wanted(&mut self, present: &[(String, bool)]) {
        // The browser's own runtime (Servo) gives extensions windows itself:
        // no bridge, whatever their copy has for WebView2.
        let own_runtime = crate::extensions::runtime::shared::installed();
        let wanted: Vec<String> = present
            .iter()
            .filter(|(_, running)| *running && !own_runtime)
            .filter_map(|(id, _)| {
                let extension = self
                    .core
                    .extensions_wanted
                    .iter()
                    .find(|wanted| wanted.id == *id)?;
                extension
                    .path
                    .join(rules::BRIDGE_PAGE)
                    .is_file()
                    .then(|| id.clone())
            })
            .collect();
        self.core.windowed_extensions = wanted.iter().cloned().collect();
        // Windows stay while their extension runs: for the browser's own
        // runtime that is the plan's word, not a bridge.
        let running: Vec<&String> = present
            .iter()
            .filter(|(_, running)| *running)
            .map(|(id, _)| id)
            .collect();
        let windows = &mut self.extension_windows;
        let gone: Vec<i64> = windows
            .windows
            .iter()
            .filter(|own| {
                if own_runtime {
                    !running.contains(&&own.extension)
                } else {
                    !wanted.contains(&own.extension)
                }
            })
            .map(|own| own.id)
            .collect();
        for id in gone {
            windows.close(id, "its extension does not run any more");
        }
        windows
            .bridges
            .retain(|bridge| wanted.contains(&bridge.extension));
        if wanted != windows.wanted {
            tracing::info!(
                extensions = wanted.len(),
                "extensions with windows of their own"
            );
        }
        windows.wanted = wanted;
        self.core.queue(AppAction::ExtensionWindows);
    }

    /// Work that needs the event loop: the bridges wanted and not open, and
    /// the windows asked for.
    pub(crate) fn extension_windows_work(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        self.open_extension_bridges(target);
        for asked in std::mem::take(&mut self.extension_windows.asked) {
            let made = self.make_extension_window(target, &asked);
            let windows = &mut self.extension_windows;
            match made {
                Ok(id) if asked.pending.is_some() => {
                    windows.opened += 1;
                    // The runtime of the browser answers (and hears of the
                    // window first, to describe it).
                    self.tell_extensions_the_browser();
                    if let Some(pending) = &asked.pending {
                        shared::with(|host| host.done(pending, Ok(Some(id as u64))));
                    }
                }
                Err(err) if asked.pending.is_some() => {
                    tracing::warn!(extension = %asked.extension, %err, "an extension's window could not be made");
                    if let Some(pending) = &asked.pending {
                        shared::with(|host| host.done(pending, Err(err)));
                    }
                }
                Ok(id) => {
                    windows.opened += 1;
                    let facts = windows
                        .windows
                        .iter()
                        .find(|own| own.id == id)
                        .map(OwnWindow::facts);
                    if let Some(facts) = facts {
                        windows.answer(
                            &asked.context,
                            &asked.extension,
                            asked.call,
                            Ok(rules::window_json(&facts, true)),
                        );
                        windows.tell(
                            &asked.context,
                            &asked.extension,
                            "onCreated",
                            json!([rules::window_json(&facts, false)]),
                        );
                    }
                }
                Err(err) => {
                    tracing::warn!(extension = %asked.extension, %err, "an extension's window could not be made");
                    windows.answer(&asked.context, &asked.extension, asked.call, Err(err));
                }
            }
        }
    }

    /// Looks again at the bridges (housekeeping): one whose page has not
    /// said it is there is reported, and those of an engine that started
    /// again are opened.
    pub(crate) fn check_extension_bridges(&mut self) {
        let windows = &mut self.extension_windows;
        for bridge in &mut windows.bridges {
            if !bridge.ready && !bridge.late && bridge.opened.elapsed() >= BRIDGE_PATIENCE {
                bridge.late = true;
                tracing::warn!(extension = %bridge.extension, "an extension's bridge page did not start");
            }
        }
        let missing = windows
            .wanted
            .iter()
            .any(|extension| windows.bridge(DEFAULT_CONTEXT, extension).is_none());
        if missing {
            self.core.queue(AppAction::ExtensionWindows);
        }
    }

    fn open_extension_bridges(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        let missing: Vec<String> = self
            .extension_windows
            .wanted
            .iter()
            .filter(|extension| {
                self.extension_windows
                    .bridge(DEFAULT_CONTEXT, extension)
                    .is_none()
            })
            .cloned()
            .collect();
        if missing.is_empty() {
            return;
        }
        // Only into an engine that runs: a bridge does not start one.
        if !self
            .core
            .contexts
            .get(DEFAULT_CONTEXT)
            .is_some_and(|context| context.extensions && context.is_started())
        {
            return;
        }
        if self.extension_windows.host.is_none() {
            let builder = WindowBuilder::new()
                .with_title(crate::PRODUCT_NAME)
                .with_inner_size(LogicalSize::new(64.0, 64.0))
                .with_decorations(false)
                .with_visible(false);
            #[cfg(windows)]
            let builder = {
                use tao::platform::windows::WindowBuilderExtWindows;
                builder.with_skip_taskbar(true)
            };
            match builder.build(target) {
                Ok(window) => self.extension_windows.host = Some(window),
                Err(err) => {
                    tracing::error!(%err, "the window of extensions' bridges could not be made");
                    return;
                }
            }
        }
        for extension in missing {
            let id = self.core.allocate_view_id();
            let Some(host) = self.extension_windows.host.as_ref() else {
                return;
            };
            let sink = self.core.sink(host.id(), id);
            let spec = ExtensionPopupSpec {
                id,
                url: rules::page_url(&extension, rules::BRIDGE_PAGE),
                bounds: Rect::new(0.0, 0.0, 1.0, 1.0),
                appearance: self.core.appearance(),
                devtools: self.core.settings.devtools_enabled,
                general_autofill: false,
                password_autosave: false,
                download_dir: self.core.download_dir(),
                windows: false,
            };
            let Some(context) = self.core.contexts.get_mut(DEFAULT_CONTEXT) else {
                return;
            };
            match make_view(host, context, spec, sink) {
                Ok(view) => {
                    tracing::debug!(%extension, "an extension's bridge page opens");
                    self.extension_windows.bridges.push(Bridge {
                        extension,
                        context: DEFAULT_CONTEXT.to_string(),
                        view,
                        ready: false,
                        opened: Instant::now(),
                        late: false,
                    });
                }
                Err(err) => {
                    tracing::warn!(%extension, %err, "an extension's bridge page could not be opened");
                    return;
                }
            }
        }
    }

    /// Makes the window `asked` for; returns its identifier.
    fn make_extension_window(
        &mut self,
        target: &EventLoopWindowTarget<UserEvent>,
        asked: &Asked,
    ) -> Result<i64, String> {
        let open = self
            .extension_windows
            .windows
            .iter()
            .filter(|own| own.extension == asked.extension)
            .count();
        if open >= MAX_WINDOWS {
            return Err(format!(
                "an extension may have {MAX_WINDOWS} windows open at most"
            ));
        }
        let screens: Vec<Bounds> = target
            .available_monitors()
            .map(|monitor| {
                let scale = monitor.scale_factor();
                let position = monitor.position().to_logical::<f64>(scale);
                let size = monitor.size().to_logical::<f64>(scale);
                Bounds {
                    left: position.x,
                    top: position.y,
                    width: size.width,
                    height: size.height,
                }
            })
            .collect();
        let around = self
            .browser_window_for_extensions()
            .map(|win| bounds_of(&win.window));
        let bounds = rules::place(asked.placement, around, &screens);
        let title = self
            .core
            .extensions_installed
            .iter()
            .find(|extension| extension.id == asked.extension)
            .map(|extension| extension.name.clone())
            .unwrap_or_else(|| crate::PRODUCT_NAME.to_string());
        let appearance = self.core.appearance();
        let owner = self
            .browser_window_for_extensions()
            .map(|win| win.window.id());
        let builder = WindowBuilder::new()
            .with_title(&title)
            .with_inner_size(LogicalSize::new(bounds.width, bounds.height))
            .with_position(LogicalPosition::new(bounds.left, bounds.top))
            .with_min_inner_size(LogicalSize::new(rules::MIN_SIZE, rules::MIN_SIZE))
            .with_background_color(crate::webview::host::EXTENSION_BACKGROUND)
            .with_focused(asked.focused)
            .with_visible(false);
        #[cfg(windows)]
        let builder = {
            use tao::platform::windows::{
                IconExtWindows, WindowBuilderExtWindows, WindowExtWindows,
            };
            let builder = match owner.and_then(|id| self.windows.get(&id)) {
                Some(win) => builder.with_owner_window(win.window.hwnd() as _),
                None => builder,
            };
            let builder = builder.with_theme(match appearance.theme {
                crate::settings::Theme::Dark => Some(tao::window::Theme::Dark),
                crate::settings::Theme::Light => Some(tao::window::Theme::Light),
                crate::settings::Theme::System => None,
            });
            // Icon resource 1 is embedded by build.rs.
            match tao::window::Icon::from_resource(1, None) {
                Ok(icon) => builder.with_window_icon(Some(icon)),
                Err(_) => builder,
            }
        };
        let window = builder.build(target).map_err(|err| err.to_string())?;
        let view_id = self.core.allocate_view_id();
        let sink = self.core.sink(window.id(), view_id);
        let inner = window.inner_size().to_logical::<f64>(window.scale_factor());
        let spec = ExtensionPopupSpec {
            id: view_id,
            url: asked.url.clone(),
            bounds: Rect::new(0.0, 0.0, inner.width, inner.height),
            appearance,
            devtools: self.core.settings.devtools_enabled,
            general_autofill: self.core.settings.general_autofill,
            password_autosave: self.core.settings.password_autosave,
            download_dir: self.core.download_dir(),
            windows: true,
        };
        let context = self
            .core
            .contexts
            .get_mut(&asked.context)
            .ok_or_else(|| "the engine of the extension does not run".to_string())?;
        let view = make_view(&window, context, spec, sink)?;
        view.set_visible(true);
        window.set_visible(true);
        match asked.state.as_deref() {
            Some("maximized") => window.set_maximized(true),
            Some("minimized") => window.set_minimized(true),
            Some("fullscreen") | Some("locked-fullscreen") => {
                window.set_fullscreen(Some(Fullscreen::Borderless(None)))
            }
            _ => {}
        }
        if asked.focused {
            window.set_focus();
            view.focus();
        }
        let windows = &mut self.extension_windows;
        let id = windows.next_window;
        windows.next_window += 1;
        let tab = windows.next_tab;
        windows.next_tab += 1;
        tracing::info!(extension = %asked.extension, id, kind = asked.kind.as_str(), "an extension's window opens");
        windows.windows.push(OwnWindow {
            id,
            tab,
            extension: asked.extension.clone(),
            context: asked.context.clone(),
            kind: asked.kind,
            view,
            window,
            title,
            loading: true,
            focused: false,
            owner,
        });
        Ok(id)
    }

    /// An extension's window closed: the browser's window and the page in
    /// its active tab get the focus back, as in Chrome when such a window
    /// closes. A password manager's page waits for that focus before it
    /// hands a passkey request on to the system's own (Windows Hello, a
    /// security key) once its window, offering it, is closed: without it
    /// the request waited minutes and then failed.
    /// When the page is to be given the focus again next.
    pub(crate) fn page_focus_due(&self) -> Option<std::time::Instant> {
        self.page_focus_pending
            .map(|(_, started, step)| started + PAGE_FOCUS_TRIES_MS[step])
    }

    pub(crate) fn refocus_after_extension_window(&mut self) {
        for found in self.extension_windows.take_closed_focus() {
            if self.page_focus_trace.len() < 32 {
                self.page_focus_trace.push(found);
            }
        }
        // The system settles which window is active after the extension's
        // has gone, and may give the focus to the window itself after the
        // page was given it: it is given again a few times over the next
        // moment - only while the user is in the browser, never taken from
        // another program.
        if let Some((id, started, step)) = self.page_focus_pending {
            if std::time::Instant::now() >= started + PAGE_FOCUS_TRIES_MS[step] {
                let ours = super::platform::foreground_is_ours();
                if ours {
                    if let Some(win) = self.windows.get(&id) {
                        win.window.set_focus();
                        win.focus_content();
                    }
                }
                // What each try found (the self-test's report).
                if self.page_focus_trace.len() < 32 {
                    self.page_focus_trace.push(format!(
                        "{}ms:{}",
                        started.elapsed().as_millis(),
                        if ours { "given" } else { "not ours" }
                    ));
                }
                self.page_focus_pending =
                    (step + 1 < PAGE_FOCUS_TRIES_MS.len()).then_some((id, started, step + 1));
            }
        }
        if !self.extension_windows.take_refocus() {
            return;
        }
        // Another of its windows still open keeps the focus where it is.
        if !self.extension_windows.windows.is_empty() {
            self.page_focus_trace
                .push("not given: another window of an extension is open".into());
            return;
        }
        let Some(id) = self
            .browser_window_for_extensions()
            .map(|win| win.window.id())
        else {
            self.page_focus_trace
                .push("not given: no browser window".into());
            return;
        };
        if let Some(win) = self.windows.get(&id) {
            win.window.set_focus();
            if let Some(view) = win.active_view() {
                view.focus();
            }
        }
        // The system makes the window active after this, and gives the
        // focus to the window itself then: the page takes it again when
        // that is told (`App::on_window_event`).
        self.page_focus_pending = Some((id, std::time::Instant::now(), 1));
        self.touch_focus(id);
    }

    /// The browser's window an extension is told about: the one used last,
    /// of those extensions run in (not a private one).
    fn browser_window_for_extensions(&self) -> Option<&crate::browser::window::BrowserWindow> {
        self.current_window_id()
            .and_then(|id| self.windows.get(&id))
            .filter(|win| !win.private)
            .or_else(|| self.windows.values().find(|win| !win.private))
    }

    /// The browser's window as `chrome.windows` describes one, under the
    /// identifier the extension knows it by.
    fn browser_window_facts(&self, id: i64) -> WindowFacts {
        match self.browser_window_for_extensions() {
            Some(win) => WindowFacts {
                id,
                kind: Kind::Normal,
                focused: win.window.is_focused(),
                bounds: bounds_of(&win.window),
                state: state_of(&win.window),
                tab: None,
            },
            None => WindowFacts {
                id,
                kind: Kind::Normal,
                focused: false,
                bounds: Bounds {
                    left: 0.0,
                    top: 0.0,
                    width: 0.0,
                    height: 0.0,
                },
                state: "normal",
                tab: None,
            },
        }
    }

    /// Routes what a view of this module reported.
    pub(crate) fn on_extension_windows_view_event(
        &mut self,
        window: WindowId,
        view: ViewId,
        event: ViewEvent,
    ) {
        if let ViewEvent::ProcessFailed { kind } = &event {
            if kind == "browser" {
                // The engine is gone, and every view in it: the windows
                // shown on the bridges' side go with it, and the browser's
                // own windows start it again (`on_engine_exit`).
                let context = self
                    .extension_windows
                    .bridges
                    .iter()
                    .find(|bridge| bridge.view.id == view)
                    .map(|bridge| bridge.context.clone())
                    .or_else(|| {
                        self.extension_windows
                            .windows
                            .iter()
                            .find(|own| own.view.id == view)
                            .map(|own| own.context.clone())
                    });
                if let Some(context) = context {
                    self.extension_windows.forget_context(&context);
                }
                return;
            }
        }
        if let Some(index) = self
            .extension_windows
            .bridges
            .iter()
            .position(|bridge| bridge.view.id == view)
        {
            self.on_bridge_event(index, event);
            return;
        }
        let Some(own) = self
            .extension_windows
            .windows
            .iter_mut()
            .find(|own| own.window.id() == window && own.view.id == view)
        else {
            return;
        };
        let id = own.id;
        match event {
            ViewEvent::TitleChanged(title) => {
                own.window.set_title(if title.trim().is_empty() {
                    crate::PRODUCT_NAME
                } else {
                    &title
                });
                own.title = title;
            }
            ViewEvent::LoadStarted { .. } => own.loading = true,
            ViewEvent::LoadFinished { .. } | ViewEvent::NavResult { .. } => own.loading = false,
            ViewEvent::CloseRequested => {
                self.extension_windows.close(id, "its page closed it");
            }
            ViewEvent::ProcessFailed { kind } => {
                tracing::warn!(%kind, "the engine process of an extension's window failed");
                self.extension_windows
                    .close(id, "its engine process failed");
            }
            ViewEvent::Command(Command::DevTools) => {
                if self.core.settings.devtools_enabled {
                    own.view.open_devtools();
                }
            }
            ViewEvent::Command(Command::CloseTab | Command::CloseWindow) => {
                self.extension_windows.close(id, "a shortcut closed it");
            }
            // A link to a site the user followed: a tab, in the browser's
            // window. What its script asks for on its own goes nowhere, as
            // in an extension's toolbar window.
            ViewEvent::NewWindow { url, user_gesture } => {
                if !(user_gesture && crate::navigation::is_web_url(&url)) {
                    tracing::info!(
                        user_gesture,
                        "an extension's window asked for an address on its own: not opened"
                    );
                    return;
                }
                let context = own.context.clone();
                let target = self
                    .browser_window_for_extensions()
                    .map(|win| win.window.id());
                if let Some(win) = target.and_then(|id| self.windows.get_mut(&id)) {
                    win.open_tab(&mut self.core, &url, InsertAt::End, true, None, &context);
                    win.window.set_focus();
                }
            }
            // A file its page saves: a download of the browser's window, as
            // one of its toolbar window's is.
            ViewEvent::Download(download) => {
                let target = self
                    .browser_window_for_extensions()
                    .map(|win| win.window.id());
                if let Some(win) = target.and_then(|id| self.windows.get_mut(&id)) {
                    win.on_download_event(&mut self.core, view, download);
                }
            }
            _ => {}
        }
    }

    fn on_bridge_event(&mut self, index: usize, event: ViewEvent) {
        let bridge = &mut self.extension_windows.bridges[index];
        match event {
            ViewEvent::Ipc { source_url, body } => {
                let page = rules::page_url(&bridge.extension, rules::BRIDGE_PAGE);
                if without_fragment(&source_url) != page {
                    return;
                }
                let Ok(Message { windows: call }) = serde_json::from_str::<Message>(&body) else {
                    tracing::debug!("a bridge page sent what is not a call");
                    return;
                };
                if call.ready {
                    if !bridge.ready {
                        tracing::debug!(extension = %bridge.extension, "an extension's bridge page is there");
                    }
                    bridge.ready = true;
                    return;
                }
                let (context, extension) = (bridge.context.clone(), bridge.extension.clone());
                self.extension_windows.calls += 1;
                // Only the extension's own pages and background: the bridge
                // turns away anything else, and so does the host.
                if extension_of_url(&call.from) != Some(extension.as_str()) {
                    self.extension_windows.answer(
                        &context,
                        &extension,
                        call.id,
                        Err("only the extension's own pages may ask for windows".into()),
                    );
                    return;
                }
                let answer = match Request::parse(&call.method, &call.args, &call.from) {
                    Ok(request) => {
                        self.extension_window_call(&context, &extension, call.id, request)
                    }
                    Err(err) => Some(Err(err)),
                };
                if let Some(answer) = answer {
                    self.extension_windows
                        .answer(&context, &extension, call.id, answer);
                }
            }
            ViewEvent::NavResult {
                success: false,
                superseded: false,
                url,
                ..
            } => {
                tracing::warn!(extension = %bridge.extension, %url, "an extension's bridge page did not load");
            }
            _ => {}
        }
    }

    /// A window request of an extension the browser runs itself (Servo):
    /// the answer, or `None` when it comes later (a window to make). The
    /// number it answers with is the window's, which the host was told.
    pub(crate) fn extension_window_for_host(
        &mut self,
        pending: &Pending,
        request: &Request,
    ) -> Option<Result<Option<u64>, String>> {
        let extension = pending.to.extension.clone();
        let windows = &mut self.extension_windows;
        match request {
            Request::Create {
                url,
                kind,
                focused,
                placement,
                state,
            } => {
                let Some(url) = url else {
                    return Some(Err(
                        "Velocity opens a window of an extension's own page only: give its address"
                            .into(),
                    ));
                };
                match rules::target_of(url, &extension) {
                    Target::OwnPage(url) => {
                        windows.asked.push(Asked {
                            extension,
                            context: DEFAULT_CONTEXT.to_string(),
                            url,
                            kind: *kind,
                            focused: *focused,
                            placement: *placement,
                            state: state.clone(),
                            call: 0,
                            pending: Some(pending.clone()),
                        });
                        self.core.queue(AppAction::ExtensionWindows);
                        None
                    }
                    // A website: a tab of the browser's window.
                    Target::Site(url) => {
                        let target = self.current_window_id();
                        let Some(win) = target.and_then(|id| self.windows.get_mut(&id)) else {
                            return Some(Err("there is no browser window to open it in".into()));
                        };
                        win.open_tab(
                            &mut self.core,
                            &url,
                            InsertAt::End,
                            *focused,
                            None,
                            DEFAULT_CONTEXT,
                        );
                        Some(Ok(target.and_then(|id| self.window_number_of(id))))
                    }
                    Target::Refused => Some(Err(
                        "this address does not open in a window of the extension".into(),
                    )),
                }
            }
            Request::Update {
                id,
                focused,
                placement,
                state,
            } => {
                let found = windows
                    .windows
                    .iter()
                    .find(|own| own.id == *id && own.extension == extension);
                let Some(own) = found else {
                    // The browser's own window: only its focus is the
                    // extension's to ask for.
                    if *focused == Some(true) {
                        if let Some(win) = self
                            .current_window_id()
                            .and_then(|id| self.windows.get(&id))
                        {
                            win.window.set_minimized(false);
                            win.window.set_focus();
                        }
                    }
                    return Some(Ok(Some(*id as u64)));
                };
                if !placement.is_empty() {
                    let now = bounds_of(&own.window);
                    let inner = own
                        .window
                        .inner_size()
                        .to_logical::<f64>(own.window.scale_factor());
                    own.window.set_outer_position(LogicalPosition::new(
                        placement.left.unwrap_or(now.left),
                        placement.top.unwrap_or(now.top),
                    ));
                    if placement.width.is_some() || placement.height.is_some() {
                        own.window.set_inner_size(LogicalSize::new(
                            placement.width.unwrap_or(inner.width),
                            placement.height.unwrap_or(inner.height),
                        ));
                    }
                }
                match state.as_deref() {
                    Some("minimized") => own.window.set_minimized(true),
                    Some("maximized") => own.window.set_maximized(true),
                    Some("fullscreen") | Some("locked-fullscreen") => own
                        .window
                        .set_fullscreen(Some(Fullscreen::Borderless(None))),
                    Some("normal") => {
                        own.window.set_fullscreen(None);
                        own.window.set_minimized(false);
                        own.window.set_maximized(false);
                    }
                    _ => {}
                }
                if *focused == Some(true) {
                    own.window.set_minimized(false);
                    own.window.set_focus();
                    own.view.focus();
                }
                Some(Ok(Some(*id as u64)))
            }
            Request::Remove { id } => {
                let own = windows
                    .windows
                    .iter()
                    .any(|own| own.id == *id && own.extension == extension);
                if own {
                    windows.close(*id, "its extension closed it");
                    Some(Ok(None))
                } else {
                    Some(Err(
                        "Velocity does not let an extension close the browser's window".into(),
                    ))
                }
            }
            _ => Some(Err("this window call is not offered".into())),
        }
    }

    /// Carries out a call; `None` when it is answered later (a window to
    /// make).
    fn extension_window_call(
        &mut self,
        context: &str,
        extension: &str,
        call: u64,
        request: Request,
    ) -> Option<Result<Value, String>> {
        let windows = &self.extension_windows;
        let own = |id: i64| {
            windows
                .windows
                .iter()
                .find(|own| own.id == id && own.extension == extension)
        };
        // Someone else's window: no business of this extension's.
        let others = |id: i64| {
            windows
                .windows
                .iter()
                .any(|own| own.id == id && own.extension != extension)
        };
        let no_window = |id: i64| Err(format!("No window with id: {id}."));
        Some(match request {
            Request::Create {
                url,
                kind,
                focused,
                placement,
                state,
            } => {
                let Some(url) = url else {
                    return Some(Err(
                        "Velocity opens a window of an extension's own page only: give its address"
                            .into(),
                    ));
                };
                match rules::target_of(&url, extension) {
                    Target::OwnPage(url) => {
                        self.extension_windows.asked.push(Asked {
                            extension: extension.to_string(),
                            context: context.to_string(),
                            url,
                            kind,
                            focused,
                            placement,
                            state,
                            call,
                            pending: None,
                        });
                        self.core.queue(AppAction::ExtensionWindows);
                        return None;
                    }
                    Target::Site(url) => {
                        let target = self
                            .browser_window_for_extensions()
                            .map(|win| win.window.id());
                        let Some(win) = target.and_then(|id| self.windows.get_mut(&id)) else {
                            return Some(Err("there is no browser window to open it in".into()));
                        };
                        win.open_tab(&mut self.core, &url, InsertAt::End, focused, None, context);
                        if focused {
                            win.window.set_focus();
                        }
                        Ok(rules::window_json(
                            &self.browser_window_facts(rules::BROWSER_WINDOW_ID),
                            true,
                        ))
                    }
                    Target::Refused => {
                        tracing::info!(%extension, "an extension asked for a window of an address it may not open");
                        Err("this address does not open in a window of the extension".into())
                    }
                }
            }
            Request::Get { id, populate } => match own(id) {
                Some(own) => Ok(rules::window_json(&own.facts(), populate)),
                None if others(id) => no_window(id),
                None => Ok(rules::window_json(&self.browser_window_facts(id), populate)),
            },
            Request::GetAll { populate, types } => {
                let wanted = |kind: Kind| {
                    types
                        .as_ref()
                        .is_none_or(|types| types.iter().any(|named| named == kind.as_str()))
                };
                let mut all = Vec::new();
                if wanted(Kind::Normal) {
                    all.push(rules::window_json(
                        &self.browser_window_facts(rules::BROWSER_WINDOW_ID),
                        populate,
                    ));
                }
                all.extend(
                    windows
                        .windows
                        .iter()
                        .filter(|own| own.extension == extension && wanted(own.kind))
                        .map(|own| rules::window_json(&own.facts(), populate)),
                );
                Ok(Value::Array(all))
            }
            Request::GetCurrent { populate, from } => {
                let caller = windows.windows.iter().find(|own| {
                    own.extension == extension
                        && without_fragment(&own.view.url()) == without_fragment(&from)
                });
                Ok(match caller {
                    Some(own) => rules::window_json(&own.facts(), populate),
                    None => rules::window_json(
                        &self.browser_window_facts(rules::BROWSER_WINDOW_ID),
                        populate,
                    ),
                })
            }
            Request::Update {
                id,
                focused,
                placement,
                state,
            } => match own(id) {
                Some(own) => {
                    if !placement.is_empty() {
                        let now = bounds_of(&own.window);
                        let inner = own
                            .window
                            .inner_size()
                            .to_logical::<f64>(own.window.scale_factor());
                        own.window.set_outer_position(LogicalPosition::new(
                            placement.left.unwrap_or(now.left),
                            placement.top.unwrap_or(now.top),
                        ));
                        if placement.width.is_some() || placement.height.is_some() {
                            own.window.set_inner_size(LogicalSize::new(
                                placement.width.unwrap_or(inner.width),
                                placement.height.unwrap_or(inner.height),
                            ));
                        }
                    }
                    match state.as_deref() {
                        Some("minimized") => own.window.set_minimized(true),
                        Some("maximized") => own.window.set_maximized(true),
                        Some("fullscreen") | Some("locked-fullscreen") => own
                            .window
                            .set_fullscreen(Some(Fullscreen::Borderless(None))),
                        Some("normal") => {
                            own.window.set_fullscreen(None);
                            own.window.set_minimized(false);
                            own.window.set_maximized(false);
                        }
                        _ => {}
                    }
                    if focused == Some(true) {
                        own.window.set_minimized(false);
                        own.window.set_focus();
                        own.view.focus();
                    }
                    Ok(rules::window_json(&own.facts(), false))
                }
                None if others(id) => no_window(id),
                None => {
                    if focused == Some(true) {
                        if let Some(win) = self.browser_window_for_extensions() {
                            win.window.set_minimized(false);
                            win.window.set_focus();
                        }
                    }
                    Ok(rules::window_json(&self.browser_window_facts(id), false))
                }
            },
            Request::Remove { id } => {
                if own(id).is_some() {
                    self.extension_windows.close(id, "its extension closed it");
                    Ok(Value::Null)
                } else if others(id) {
                    no_window(id)
                } else {
                    Err("Velocity does not let an extension close the browser's window".into())
                }
            }
            Request::GetTab { id } | Request::UpdateTab { id, .. } | Request::RemoveTab { id }
                if !windows
                    .windows
                    .iter()
                    .any(|own| own.tab == id && own.extension == extension) =>
            {
                Err(format!("No tab with id: {id}."))
            }
            Request::GetTab { id } => {
                let tab = windows
                    .windows
                    .iter()
                    .find(|own| own.tab == id)
                    .and_then(|own| own.facts().tab);
                Ok(tab.map(|tab| rules::tab_json(&tab)).unwrap_or(Value::Null))
            }
            Request::UpdateTab { id, active } => {
                let Some(own) = windows.windows.iter().find(|own| own.tab == id) else {
                    return Some(Err(format!("No tab with id: {id}.")));
                };
                if active {
                    own.window.set_minimized(false);
                    own.window.set_focus();
                    own.view.focus();
                }
                Ok(own
                    .facts()
                    .tab
                    .map(|tab| rules::tab_json(&tab))
                    .unwrap_or(Value::Null))
            }
            Request::RemoveTab { id } => {
                let window = windows
                    .windows
                    .iter()
                    .find(|own| own.tab == id)
                    .map(|own| own.id);
                if let Some(window) = window {
                    self.extension_windows
                        .close(window, "its extension closed its tab");
                }
                Ok(Value::Null)
            }
            Request::ActiveTab { from } => {
                // A page of one of its windows: that window is its current
                // one, and the engine's answer (the page itself) stands.
                let in_own_window = windows.windows.iter().any(|own| {
                    own.extension == extension
                        && without_fragment(&own.view.url()) == without_fragment(&from)
                });
                if in_own_window {
                    return Some(Ok(Value::Null));
                }
                let tab = self
                    .browser_window_for_extensions()
                    .and_then(|win| win.strip.active())
                    .filter(|tab| {
                        tab.url.starts_with("http://") || tab.url.starts_with("https://")
                    });
                Ok(tab
                    .map(|tab| json!({ "url": tab.url, "title": tab.title }))
                    .unwrap_or(Value::Null))
            }
            Request::Tabs { query } => {
                let mine: Vec<&OwnWindow> = windows
                    .windows
                    .iter()
                    .filter(|own| own.extension == extension)
                    .collect();
                let tabs: Vec<Value> = mine
                    .iter()
                    .map(|own| (own.facts(), own.kind))
                    .filter_map(|(facts, kind)| {
                        let tab = facts.tab?;
                        rules::tab_matches(&query, &tab, kind).then(|| rules::tab_json(&tab))
                    })
                    .collect();
                Ok(json!({
                    "tabs": tabs,
                    "windows": mine.iter().map(|own| own.id).collect::<Vec<_>>(),
                }))
            }
        })
    }

    /// Routes an event of the system's window `id`, one of this module's.
    pub(crate) fn on_extension_window_event(&mut self, id: WindowId, event: WindowEvent<'_>) {
        let windows = &mut self.extension_windows;
        if let WindowEvent::Focused(focused) = event {
            if let Some(own) = windows.windows.iter_mut().find(|own| own.window.id() == id) {
                own.focused = focused;
                windows.focus_given += u64::from(focused);
            }
        }
        let Some(own) = windows.windows.iter().find(|own| own.window.id() == id) else {
            // The bridges' window is never shown: nothing happens to it.
            return;
        };
        let (window, context, extension) = (own.id, own.context.clone(), own.extension.clone());
        match event {
            WindowEvent::CloseRequested => {
                windows.close(window, "the user closed it");
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                own.fit();
                let facts = rules::window_json(&own.facts(), false);
                windows.tell(&context, &extension, "onBoundsChanged", json!([facts]));
            }
            WindowEvent::Moved(_) => {
                let facts = rules::window_json(&own.facts(), false);
                windows.tell(&context, &extension, "onBoundsChanged", json!([facts]));
            }
            WindowEvent::Focused(true) => {
                windows.tell(&context, &extension, "onFocusChanged", json!([window]));
            }
            WindowEvent::Focused(false) => {
                windows.tell(
                    &context,
                    &extension,
                    "onFocusChanged",
                    json!([rules::WINDOW_ID_NONE]),
                );
            }
            _ => {}
        }
    }
}

/// Makes an extension's view in `window`. Where WebView2 is not the engine,
/// only the browser's own runtime (Servo) has extensions to show.
fn make_view(
    window: &Window,
    context: &mut crate::webview::host::NetContext,
    spec: ExtensionPopupSpec,
    sink: crate::webview::host::ViewSink,
) -> Result<ExtensionPopupView, String> {
    if !cfg!(windows) && !shared::installed() {
        return Err("extensions need the WebView2 engine".into());
    }
    #[cfg(not(windows))]
    let fixed = {
        use gtk::prelude::*;
        use tao::platform::unix::WindowExtUnix;
        let fixed = gtk::Fixed::new();
        let vbox = window.default_vbox().ok_or("window has no content box")?;
        vbox.pack_start(&fixed, true, true, 0);
        fixed.show_all();
        fixed
    };
    let parent = crate::webview::host::Parent {
        window,
        #[cfg(not(windows))]
        fixed: &fixed,
    };
    create_extension_popup_view(&parent, context, spec, sink).map_err(|err| err.to_string())
}
