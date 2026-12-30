//! The windows extensions open of their own (`chrome.windows`), and the
//! bridge pages through which they ask for them. What an extension is given
//! for that, and the rules a call is answered by, are in
//! `crate::extensions::windows`.
//!
//! For each extension that runs in a network context and has
//! Velocity's files for windows, Velocity keeps its bridge page open,
//! unseen, in a window of its own that is never shown. A call that comes
//! through it is answered here. The browser's window is described as it is;
//! a page of the same extension opens in a window of Velocity's - a window
//! of the system with that page alone in it, which the extension can find
//! among its tabs, move, focus and close, and hears of when the user closes
//! it. A website asked for goes to a tab, as any other; the address of
//! another extension, a file or the browser's own pages, nowhere.
//!
//! Each proxy context has separate bridges for its running extensions.
//! A bridge never starts an engine or borrows the default route.

use std::time::{Duration, Instant};

use serde_json::{json, Value};
use tao::{
    dpi::{LogicalPosition, LogicalSize},
    event::WindowEvent,
    event_loop::EventLoopWindowTarget,
    window::{Fullscreen, Window, WindowBuilder, WindowId},
};

use super::{state::AppAction, App, UserEvent};
use crate::{
    browser::{commands::Command, layout::Rect},
    extensions::{
        action::PendingAction,
        id::extension_of_url,
        windows::{self as rules, Bounds, Kind, Placement, Request, TabFacts, Target, WindowFacts},
    },
    tabs::InsertAt,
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
    pub(super) click_due: Option<Instant>,
    windows: Vec<OwnWindow>,
    /// Windows asked for and not made yet: they need the event loop.
    asked: Vec<Asked>,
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
    /// Per-extension `chrome.action` / `chrome.browserAction` badge & title state.
    actions: std::collections::HashMap<
        String,
        std::collections::HashMap<String, crate::extensions::toolbar::ActionState>,
    >,
    /// Cached result of checking `velocity/bridge.html` on disk, keyed by
    /// `(extension_id, extension_dir)`, so the UI thread never calls `is_file()`.
    bridge_files: std::collections::HashMap<(String, std::path::PathBuf), bool>,
    /// In-flight off-thread bridge file probes to avoid duplicate checks.
    bridge_probes: std::collections::HashSet<(String, std::path::PathBuf)>,
    /// Most recent `present` report per context, re-applied when an async
    /// bridge probe completes.
    last_present: std::collections::HashMap<String, Vec<(String, bool)>>,
}

impl Default for ExtensionWindows {
    fn default() -> Self {
        ExtensionWindows {
            host: None,
            bridges: Vec::new(),
            click_due: None,
            windows: Vec::new(),
            asked: Vec::new(),
            next_window: rules::FIRST_WINDOW_ID,
            next_tab: rules::FIRST_TAB_ID,
            opened: 0,
            calls: 0,
            focus_given: 0,
            refocus: false,
            closed_focus: Vec::new(),
            actions: std::collections::HashMap::new(),
            bridge_files: std::collections::HashMap::new(),
            bridge_probes: std::collections::HashSet::new(),
            last_present: std::collections::HashMap::new(),
        }
    }
}

struct Bridge {
    extension: String,
    context: String,
    view: ExtensionPopupView,
    pending_click: Option<PendingAction>,
    /// Its page said it is there.
    ready: bool,
    opened: Instant,
}

impl Bridge {
    fn dispatch(&self, action: PendingAction) {
        action.dispatch(Instant::now(), |tab| {
            self.view.eval(&format!(
                r#"window.__velocityWindowsEvent("action.onClicked", [{tab}]);"#
            ));
        });
    }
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
    /// The call to answer once it is made; none for a window the engine
    /// was to open itself (`open_stray_extension_page`).
    call: Option<u64>,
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

fn safe_scale(scale: f64) -> f64 {
    if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    }
}

/// Where a window of the system is, outer frame and all, in logical pixels.
fn bounds_of(window: &Window) -> Bounds {
    let scale = safe_scale(window.scale_factor());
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

    /// The windows open, as `(extension, address, window id)` (the
    /// self-test).
    pub fn open_windows(&self) -> Vec<(String, String, i64)> {
        self.windows
            .iter()
            .map(|own| (own.extension.clone(), own.view.url(), own.id))
            .collect()
    }

    pub(super) fn expire_clicks(&mut self, now: Instant) {
        if self.click_due.is_none_or(|due| now < due) {
            return;
        }
        self.click_due = self
            .bridges
            .iter_mut()
            .filter_map(|bridge| {
                let due = bridge.pending_click.as_ref()?.deadline;
                if now >= due {
                    bridge.pending_click = None;
                    return None;
                }
                Some(due)
            })
            .min();
    }

    pub fn bridge_ready(&self, context: &str, id: &str) -> bool {
        self.bridge(context, id).is_some_and(|bridge| bridge.ready)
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

    /// Tells every extension with a bridge that the engine may have set its
    /// APIs again in the extension's pages - it does whenever any extension
    /// loads or goes, or one's permissions change - so that Velocity's are
    /// put back in their place (`windows_shim.js`, `reinstall`).
    pub fn apis_may_have_been_reset(&self, context: &str) {
        for bridge in self
            .bridges
            .iter()
            .filter(|bridge| bridge.context == context && bridge.ready)
        {
            bridge
                .view
                .eval("window.__velocityWindowsEvent(\"__velocityReinstall\", []);");
        }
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
        self.last_present.remove(context);
    }
}

impl App {
    /// What runs in a network context changed (`present`, as it
    /// reported it): each extension of these that has Velocity's files for
    /// windows gets its bridge, and those that went lose theirs, and their
    /// windows.
    pub(crate) fn extension_bridges_wanted(&mut self, context: &str, present: &[(String, bool)]) {
        self.extension_windows
            .last_present
            .insert(context.to_owned(), present.to_vec());
        // Keep the cache bounded to currently wanted extensions.
        let live_keys: std::collections::HashSet<(String, std::path::PathBuf)> = self
            .core
            .extensions_wanted
            .iter()
            .map(|ext| (ext.id.clone(), ext.path.clone()))
            .collect();
        self.extension_windows
            .bridge_files
            .retain(|key, _| live_keys.contains(key));

        let mut wanted = std::collections::HashSet::new();
        let mut to_probe: Vec<(String, std::path::PathBuf)> = Vec::new();
        for (id, running) in present {
            if !*running {
                continue;
            }
            let Some(extension) = self
                .core
                .extensions_wanted
                .iter()
                .find(|wanted| wanted.id == *id)
            else {
                continue;
            };
            let key = (extension.id.clone(), extension.path.clone());
            match self.extension_windows.bridge_files.get(&key).copied() {
                Some(true) => {
                    wanted.insert(id.clone());
                }
                Some(false) => {}
                None => {
                    if self.extension_windows.bridge_probes.insert(key.clone()) {
                        to_probe.push(key);
                    }
                    // Keep any already-active bridge/window alive while the
                    // first off-thread file check completes.
                    if self.extension_windows.bridge(context, id).is_some()
                        || self
                            .core
                            .windowed_extensions
                            .get(context)
                            .is_some_and(|ids| ids.contains(id))
                    {
                        wanted.insert(id.clone());
                    }
                }
            }
        }
        if !to_probe.is_empty() {
            let events = self.core.events.clone();
            let context_owned = context.to_owned();
            let keys_on_err = to_probe.clone();
            super::platform::on_shell_thread(
                move || {
                    let results: Vec<((String, std::path::PathBuf), bool)> = to_probe
                        .into_iter()
                        .map(|(id, path)| {
                            let has_bridge = path.join(rules::BRIDGE_PAGE).is_file();
                            ((id, path), has_bridge)
                        })
                        .collect();
                    Ok(results)
                },
                move |outcome| {
                    let Ok(results) = outcome else {
                        let _ =
                            events.send_event(UserEvent::Task(Box::new(move |app: &mut App| {
                                for key in keys_on_err {
                                    app.extension_windows.bridge_probes.remove(&key);
                                }
                            })));
                        return;
                    };
                    let _ = events.send_event(UserEvent::Task(Box::new(move |app: &mut App| {
                        for (key, has_bridge) in results {
                            app.extension_windows.bridge_probes.remove(&key);
                            app.extension_windows.bridge_files.insert(key, has_bridge);
                        }
                        if let Some(latest) = app
                            .extension_windows
                            .last_present
                            .get(&context_owned)
                            .cloned()
                        {
                            app.extension_bridges_wanted(&context_owned, &latest);
                        }
                    })));
                },
            );
        }
        let windows = &mut self.extension_windows;
        let gone: Vec<i64> = windows
            .windows
            .iter()
            .filter(|own| own.context == context && !wanted.contains(&own.extension))
            .map(|own| own.id)
            .collect();
        for id in gone {
            windows.close(id, "its extension does not run any more");
        }
        let removed = windows.actions.get_mut(context).is_some_and(|actions| {
            let count = actions.len();
            actions.retain(|id, _| wanted.contains(id));
            count != actions.len()
        });
        windows
            .bridges
            .retain(|bridge| bridge.context != context || wanted.contains(&bridge.extension));
        windows.asked.retain(|ask| {
            ask.context != context
                || present
                    .iter()
                    .any(|(id, running)| *running && *id == ask.extension)
        });
        if wanted.is_empty() {
            self.core.windowed_extensions.remove(context);
        } else {
            self.core
                .windowed_extensions
                .insert(context.to_owned(), wanted);
        }
        if removed {
            self.send_extension_actions(context);
        }
        self.core.queue(AppAction::ExtensionWindows);
    }

    /// Work that needs the event loop: the bridges wanted and not open, and
    /// the windows asked for.
    pub(crate) fn extension_windows_work(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        self.open_extension_bridges(target);
        for (click, reply) in std::mem::take(&mut self.core.extension_action_clicks) {
            let action = PendingAction::new(click.tab, click.requested, move |dispatched| {
                reply.send(if dispatched {
                    Ok(Value::Null)
                } else {
                    Err(crate::ui::ipc::CmdError::new(
                        "extension_unavailable",
                        "extension action unavailable",
                    ))
                });
            });
            let windows = &mut self.extension_windows;
            let Some(bridge) = windows
                .bridges
                .iter_mut()
                .find(|b| b.context == click.context && b.extension == click.extension)
            else {
                // No listener in this context. Dropping the request lets the
                // toolbar open the extension menu instead.
                continue;
            };
            if bridge.ready {
                bridge.dispatch(action);
            } else {
                windows.click_due = Some(
                    windows
                        .click_due
                        .map_or(action.deadline, |due| due.min(action.deadline)),
                );
                bridge.pending_click = Some(action);
            }
        }
        for asked in std::mem::take(&mut self.extension_windows.asked) {
            let made = self.make_extension_window(target, &asked);
            let windows = &mut self.extension_windows;
            match made {
                Ok(id) => {
                    windows.opened += 1;
                    let facts = windows
                        .windows
                        .iter()
                        .find(|own| own.id == id)
                        .map(OwnWindow::facts);
                    if let Some(facts) = facts {
                        if let Some(call) = asked.call {
                            windows.answer(
                                &asked.context,
                                &asked.extension,
                                call,
                                Ok(rules::window_json(&facts, true)),
                            );
                        }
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
                    if let Some(call) = asked.call {
                        windows.answer(&asked.context, &asked.extension, call, Err(err));
                    }
                }
            }
        }
    }

    /// The windows of extensions' own that are open (for the self-test's
    /// look at what is shown).
    #[cfg(windows)]
    pub(crate) fn extension_window_handles(&self) -> Vec<isize> {
        use tao::platform::windows::WindowExtWindows;
        self.extension_windows
            .windows
            .iter()
            .map(|own| own.window.hwnd())
            .collect()
    }

    /// The hidden window the bridge pages are made in, if made.
    #[cfg(windows)]
    pub(crate) fn extension_windows_host(&self) -> Option<isize> {
        use tao::platform::windows::WindowExtWindows;
        self.extension_windows
            .host
            .as_ref()
            .map(|window| window.hwnd())
    }

    /// Reopen stalled or missing bridges on the housekeeping cadence.
    /// The retry never starts a network context or switches routes.
    pub(crate) fn check_extension_bridges(&mut self) {
        let windows = &mut self.extension_windows;
        // A hidden bridge must not keep an idle proxy store in use.
        windows.bridges.retain(|bridge| {
            bridge.context == crate::tabs::DEFAULT_CONTEXT
                || windows
                    .windows
                    .iter()
                    .any(|own| own.context == bridge.context)
                || self.windows.values().any(|win| {
                    !win.private
                        && win
                            .strip
                            .tabs()
                            .iter()
                            .any(|tab| tab.context == bridge.context)
                })
        });
        windows.bridges.retain(|bridge| {
            if bridge.ready || bridge.opened.elapsed() < BRIDGE_PATIENCE {
                return true;
            }
            tracing::warn!(extension = %bridge.extension, "an extension's bridge page did not start");
            false
        });
        if self.missing_extension_bridges().next().is_some() {
            self.core.queue(AppAction::ExtensionWindows);
        }
    }

    fn missing_extension_bridges(&self) -> impl Iterator<Item = (String, String)> + '_ {
        self.core
            .windowed_extensions
            .iter()
            .filter(|(name, _)| {
                (*name == crate::tabs::DEFAULT_CONTEXT
                    || self
                        .extension_windows
                        .windows
                        .iter()
                        .any(|own| own.context == **name)
                    || self.windows.values().any(|win| {
                        !win.private && win.strip.tabs().iter().any(|tab| tab.context == **name)
                    }))
                    && self
                        .core
                        .contexts
                        .get(*name)
                        .is_some_and(|engine| engine.extensions && engine.is_started())
            })
            .flat_map(|(name, ids)| ids.iter().map(move |id| (name, id)))
            .filter(|(name, id)| self.extension_windows.bridge(name, id).is_none())
            .map(|(name, id)| (name.clone(), id.clone()))
    }

    fn open_extension_bridges(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        let missing: Vec<_> = self.missing_extension_bridges().collect();
        if missing.is_empty() {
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
        for (name, extension) in missing {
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
            let Some(context) = self.core.contexts.get_mut(&name) else {
                return;
            };
            match make_view(host, context, spec, sink) {
                Ok(view) => {
                    tracing::debug!(%extension, "an extension's bridge page opens");
                    self.extension_windows.bridges.push(Bridge {
                        extension,
                        context: name,
                        view,
                        pending_click: None,
                        ready: false,
                        opened: Instant::now(),
                    });
                }
                Err(err) => {
                    // A broken extension cannot prevent the others from starting.
                    tracing::warn!(%extension, %err, "an extension's bridge page could not be opened");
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
                let scale = safe_scale(monitor.scale_factor());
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
        let browser = self.browser_window_for_extensions();
        let around = browser.map(|win| bounds_of(&win.window));
        let owner = browser.map(|win| win.window.id());
        let bounds = rules::place(asked.placement, around, &screens);
        let title = self
            .core
            .extensions_installed
            .iter()
            .find(|extension| extension.id == asked.extension)
            .map(|extension| extension.name.clone())
            .unwrap_or_else(|| crate::PRODUCT_NAME.to_string());
        let appearance = self.core.appearance();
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
            if self.page_focus_trace.len() < 32 {
                self.page_focus_trace
                    .push("not given: another window of an extension is open".into());
            }
            return;
        }
        let Some(id) = self
            .browser_window_for_extensions()
            .map(|win| win.window.id())
        else {
            if self.page_focus_trace.len() < 32 {
                self.page_focus_trace
                    .push("not given: no browser window".into());
            }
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
                    self.forget_extension_context(&context);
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
            ViewEvent::NewWindow {
                url, user_gesture, ..
            } => {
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

    // A replacement may reuse call numbers. Do not deliver old requests
    // to it. Recreate on demand or at housekeeping, never in a crash loop.
    fn retire_bridge(&mut self, index: usize) {
        let failed = self.extension_windows.bridges.remove(index);
        self.extension_windows
            .asked
            .retain(|ask| ask.context != failed.context || ask.extension != failed.extension);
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
                    if let Some(action) = bridge.pending_click.take() {
                        bridge.dispatch(action);
                    }
                    return;
                }
                let (context, extension) = (bridge.context.clone(), bridge.extension.clone());
                self.extension_windows.calls += 1;
                super::watchdog::note(&format!("an extension's call: {}", call.method));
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
                let answer = if call.method.starts_with("action.") {
                    Some(self.handle_extension_action(
                        &context,
                        &extension,
                        &call.method,
                        &call.args,
                    ))
                } else {
                    match Request::parse(&call.method, &call.args, &call.from) {
                        Ok(request) => {
                            self.extension_window_call(&context, &extension, call.id, request)
                        }
                        Err(err) => Some(Err(err)),
                    }
                };
                if let Some(answer) = answer {
                    self.extension_windows
                        .answer(&context, &extension, call.id, answer);
                }
            }
            ViewEvent::NavResult {
                success: false,
                superseded: false,
                ..
            } => {
                // An extension taken away (or turned off) takes its pages
                // with it, the bridge's too: that is no failure.
                let wanted = self
                    .core
                    .extensions_wanted
                    .iter()
                    .any(|wanted| wanted.id == bridge.extension && wanted.enabled);
                if wanted {
                    tracing::warn!(extension = %bridge.extension, "an extension's bridge page did not load");
                } else {
                    tracing::debug!(extension = %bridge.extension, "the bridge page of an extension that went closed with it");
                }
                self.retire_bridge(index);
            }
            ViewEvent::ProcessFailed { kind } if kind == "renderer" => {
                self.retire_bridge(index);
            }
            _ => {}
        }
    }

    fn handle_extension_action(
        &mut self,
        context: &str,
        extension: &str,
        method: &str,
        args: &[Value],
    ) -> Result<Value, String> {
        let details = args.first().unwrap_or(&Value::Null);
        let actions = self
            .extension_windows
            .actions
            .entry(context.to_owned())
            .or_default();
        let entry = actions.entry(extension.to_string()).or_default();
        let before = entry.clone();
        // A tab named (`tabId`): the address of its page, as the
        // extension's side found it.
        let page = details
            .get("__velocityPage")
            .and_then(Value::as_str)
            .filter(|url| !url.is_empty() && url.len() <= 4096);
        let rpc = method.strip_prefix("action.").unwrap_or(method);
        if !entry.apply(rpc, details, page) {
            return Err(format!("unknown action method: {method}"));
        }
        // The same badge set again (as extensions do on every event they
        // hear) changes nothing on the toolbar: it is not redrawn for it.
        if *entry == before {
            if entry.is_empty() {
                actions.remove(extension);
            }
            return Ok(Value::Null);
        }
        if entry.is_empty() {
            actions.remove(extension);
        }
        self.send_extension_actions(context);
        Ok(Value::Null)
    }

    pub(super) fn forget_extension_context(&mut self, context: &str) {
        self.core.windowed_extensions.remove(context);
        self.extension_windows.forget_context(context);
        if self.extension_windows.actions.remove(context).is_some() {
            self.send_extension_actions(context);
        }
    }

    fn send_extension_actions(&self, context: &str) {
        let actions = self
            .extension_windows
            .actions
            .get(context)
            .map(crate::extensions::toolbar::actions_json);
        let payload = serde_json::json!({"context":context, "actions":actions});
        for win in self.windows.values() {
            if !win.private {
                win.chrome_event("extension_actions", &payload);
            }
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
        let belongs = |own: &OwnWindow| own.extension == extension && own.context == context;
        let own = |id: i64| {
            windows
                .windows
                .iter()
                .find(|own| own.id == id && belongs(own))
        };
        // Someone else's window: no business of this extension's.
        let others = |id: i64| {
            windows
                .windows
                .iter()
                .any(|own| own.id == id && !belongs(own))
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
                            call: Some(call),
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
                        .filter(|own| belongs(own) && wanted(own.kind))
                        .map(|own| rules::window_json(&own.facts(), populate)),
                );
                Ok(Value::Array(all))
            }
            Request::GetCurrent { populate, from } => {
                let caller = windows.windows.iter().find(|own| {
                    belongs(own) && without_fragment(&own.view.url()) == without_fragment(&from)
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
                    if placement.left.is_some() || placement.top.is_some() {
                        let now = bounds_of(&own.window);
                        let left = placement.left.filter(|v| v.is_finite()).unwrap_or(now.left);
                        let top = placement.top.filter(|v| v.is_finite()).unwrap_or(now.top);
                        own.window
                            .set_outer_position(LogicalPosition::new(left, top));
                    }
                    if placement.width.is_some() || placement.height.is_some() {
                        let scale = safe_scale(own.window.scale_factor());
                        let inner = own.window.inner_size().to_logical::<f64>(scale);
                        let width = placement
                            .width
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(inner.width);
                        let height = placement
                            .height
                            .filter(|v| v.is_finite() && *v > 0.0)
                            .unwrap_or(inner.height);
                        own.window.set_inner_size(LogicalSize::new(width, height));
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
            Request::GetTab { id } => {
                let Some(own) = windows
                    .windows
                    .iter()
                    .find(|own| own.tab == id && belongs(own))
                else {
                    return Some(Err(format!("No tab with id: {id}.")));
                };
                Ok(own
                    .facts()
                    .tab
                    .map(|tab| rules::tab_json(&tab))
                    .unwrap_or(Value::Null))
            }
            Request::UpdateTab { id, active } => {
                let Some(own) = windows
                    .windows
                    .iter()
                    .find(|own| own.tab == id && belongs(own))
                else {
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
                let Some(window) = windows
                    .windows
                    .iter()
                    .find(|own| own.tab == id && belongs(own))
                    .map(|own| own.id)
                else {
                    return Some(Err(format!("No tab with id: {id}.")));
                };
                self.extension_windows
                    .close(window, "its extension closed its tab");
                Ok(Value::Null)
            }
            Request::ActiveTab { from } => {
                // A page of one of its windows: that window is its current
                // one, and the engine's answer (the page itself) stands.
                let in_own_window = windows.windows.iter().any(|own| {
                    belongs(own) && without_fragment(&own.view.url()) == without_fragment(&from)
                });
                if in_own_window {
                    return Some(Ok(Value::Null));
                }
                let tab = self
                    .browser_window_for_extensions()
                    .and_then(|win| win.strip.active())
                    .filter(|tab| tab.context == context)
                    .filter(|tab| {
                        tab.url.starts_with("http://") || tab.url.starts_with("https://")
                    });
                Ok(tab
                    .map(|tab| json!({ "url": tab.url, "title": tab.title }))
                    .unwrap_or(Value::Null))
            }
            Request::Tabs { query } => {
                let mine: Vec<&OwnWindow> =
                    windows.windows.iter().filter(|own| belongs(own)).collect();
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

/// Makes an extension's view in `window`.
#[cfg(windows)]
fn make_view(
    window: &Window,
    context: &mut crate::webview::host::NetContext,
    spec: ExtensionPopupSpec,
    sink: crate::webview::host::ViewSink,
) -> Result<ExtensionPopupView, String> {
    let parent = crate::webview::host::Parent { window };
    create_extension_popup_view(&parent, context, spec, sink).map_err(|err| err.to_string())
}

/// Only Windows (CEF) runs extensions: elsewhere no bridge or window is wanted.
#[cfg(not(windows))]
fn make_view(
    _window: &Window,
    _context: &mut crate::webview::host::NetContext,
    _spec: ExtensionPopupSpec,
    _sink: crate::webview::host::ViewSink,
) -> Result<ExtensionPopupView, String> {
    let _ = create_extension_popup_view;
    Err("extensions need the Windows CEF engine".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_fragment_strips_only_hash_portion() {
        assert_eq!(
            without_fragment("https://example.com/a?b=1#section"),
            "https://example.com/a?b=1"
        );
        assert_eq!(
            without_fragment("https://example.com/a#one#two"),
            "https://example.com/a"
        );
        assert_eq!(
            without_fragment("https://example.com/plain"),
            "https://example.com/plain"
        );
        assert_eq!(without_fragment(""), "");
    }

    #[test]
    fn extension_windows_default_state_is_empty_and_safe() {
        let mut ew = ExtensionWindows::default();
        assert!(ew.open_windows().is_empty());
        assert!(ew.bridges().is_empty());
        assert!(!ew.bridge_ready("default", "ext"));
        assert!(!ew.take_refocus());
        assert!(ew.take_closed_focus().is_empty());
        ew.forget_context("default");
        ew.expire_clicks(Instant::now());
    }

    #[test]
    fn forget_context_clears_last_present_only_for_that_context() {
        let mut ew = ExtensionWindows::default();
        ew.last_present
            .insert("default".into(), vec![("a".into(), true)]);
        ew.last_present
            .insert("proxy:1".into(), vec![("b".into(), true)]);
        ew.forget_context("proxy:1");
        assert!(ew.last_present.contains_key("default"));
        assert!(!ew.last_present.contains_key("proxy:1"));
    }

    #[test]
    fn without_fragment_handles_bare_hash_and_view_lookup_when_empty() {
        assert_eq!(without_fragment("#only"), "");
        assert_eq!(without_fragment("#"), "");
        assert_eq!(
            without_fragment("https://a.example/p#h"),
            "https://a.example/p"
        );
        let ew = ExtensionWindows::default();
        assert!(ew.view_by_id(1).is_none());
    }

    #[test]
    fn safe_scale_falls_back_to_one_for_degenerate_dpi_values() {
        for bad in [0.0, -1.5, f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            assert_eq!(safe_scale(bad), 1.0, "{bad}");
        }
        assert_eq!(safe_scale(1.5), 1.5);
        assert_eq!(safe_scale(2.0), 2.0);
    }
}
