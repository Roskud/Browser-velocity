//! The GUI application: event loop, windows, session handling, timers.

pub mod data;
mod diagnose;
mod extension_windows;
pub(crate) mod jump_list;
pub mod platform;
mod preload;
#[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
mod recovery_probe;
mod selftest;
pub mod services;
pub mod state;
mod subscriptions;
mod tab_lifecycle;
mod tray;
mod waker;
pub mod watchdog;

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use serde_json::{json, Value};
use tao::{
    event::{Event, StartCause, WindowEvent},
    event_loop::{ControlFlow, EventLoopBuilder, EventLoopWindowTarget},
    window::WindowId,
};

use state::AppAction;
pub use state::Core;

use crate::{
    app::{
        args::Args,
        instance::{self, Acquired, InstanceGuard, InstanceRequest},
        logging,
        paths::AppPaths,
    },
    bookmarks,
    browser::window::{BrowserWindow, InfobarAction, InitialTabs, ViewRole, WindowOptions},
    downloads,
    performance::Metrics,
    profiles::{self, Profile},
    settings::{Settings, StartupMode},
    storage::{now_ms, Db, GLOBAL_SCHEMA, PROFILE_SCHEMA},
    tabs::{
        maintenance::Maintenance,
        session::{self, Session},
        InsertAt, TabId, DEFAULT_CONTEXT,
    },
    ui::ipc::{reply_script, CmdResult},
    webview::events::{ViewEvent, ViewId},
};

/// Events posted to the UI thread.
pub enum UserEvent {
    /// Something a WebView reported.
    View {
        window: WindowId,
        view: ViewId,
        event: ViewEvent,
    },
    /// The (possibly deferred) answer to an IPC request.
    Reply {
        window: WindowId,
        view: ViewId,
        token: String,
        id: u64,
        result: CmdResult,
    },
    /// Work to run on the UI thread (continuations of background work).
    Task(Box<dyn FnOnce(&mut App) + Send>),
    /// A later launch of the browser handed us its request.
    Instance(InstanceRequest),
    /// The user clicked the browser's icon in the notification area.
    Tray(tray::TrayCommand),
    /// A deadline of the application has been reached (see `waker`).
    Wake,
    /// CEF asks for a turn of its work after this delay.
    #[cfg(feature = "cef-engine")]
    Engine(Duration),
    /// The shell's engine waker reached CEF's next deadline (fallback or
    /// maintenance turn) without triggering a shell sweep.
    #[cfg(feature = "cef-engine")]
    EnginePump,
}

/// How often background tabs are checked against the sleep/discard policy.
const HOUSEKEEPING_INTERVAL: Duration = Duration::from_secs(30);
/// How often the memory of the system is looked at, and again while it is
/// short (one tab is unloaded each time: see `App::relieve_memory`).
const MEMORY_CHECK_INTERVAL: Duration = Duration::from_secs(20);
const MEMORY_SHORT_CHECK_INTERVAL: Duration = Duration::from_secs(5);
/// The least time between two warnings in the log that the system is short
/// of memory.
const MEMORY_WARNING_GAP: Duration = Duration::from_secs(600);
/// How often a translated page is asked for text added since (a chat's new
/// messages, more of an endless list): only while one is shown.
const TRANSLATE_FOLLOW_GAP: Duration = Duration::from_secs(2);
/// Delay before the popup WebView is created in the background.
const WARMUP_DELAY: Duration = Duration::from_millis(350);
/// The warm-up waits for a toolbar to be ready - the engine's processes the
/// popup and the spare view start would slow the toolbar's down - but no
/// longer than this after the start.
const WARMUP_LATEST: Duration = Duration::from_secs(2);
/// Request filters are registered with the engine in portions: this many
/// calls (about a millisecond each) per turn, this far apart.
const FILTER_CALLS_PER_TURN: usize = 16;
const FILTER_TURN_GAP: Duration = Duration::from_millis(12);
/// How long after a tab switch the previous tab's view, by then covered by
/// the new one, is told to hide. Long enough for the new view to have been
/// put on screen first.
const HIDE_COVERED_DELAY: Duration = Duration::from_millis(60);
/// How long after the engine's GPU process came back, or the window came
/// back from the taskbar, what is on screen is drawn anew once more: the
/// first redraw can come before the engine is ready to draw.
const REDRAW_DELAY: Duration = Duration::from_millis(1500);
/// How long after a tab was shown it is given the keyboard focus.
const FOCUS_SHOWN_DELAY: Duration = Duration::from_millis(4);
const SPARE_VIEW_STARTUP_DELAY: Duration = Duration::from_millis(2500);

pub struct App {
    pub core: Core,
    pub windows: HashMap<WindowId, BrowserWindow>,
    /// Windows in focus order, most recent last.
    focus_order: Vec<WindowId>,
    /// A window following the pointer with a tab torn off another one,
    /// while the button is down (`follow_torn_off_tab`).
    torn_off: Option<WindowId>,
    _instance: Option<InstanceGuard>,
    exit_code: Option<i32>,
    session_save: session::SaveSchedule,
    next_housekeeping: Instant,
    tab_work: Maintenance<(WindowId, TabId)>,
    /// When to look at the memory of the system again.
    next_memory_check: Instant,
    /// When to look again for VPN subscriptions that are due an update.
    next_subscription_check: Instant,
    warmup_due: Option<Instant>,
    /// When the warm-up starts at the latest (see [`WARMUP_LATEST`]).
    warmup_latest: Instant,
    /// Which part of the warm-up is next: the popup views first, the rest a
    /// moment later (each turn of the loop has its own stall to answer for).
    warmup_stage: u8,
    /// When to prepare the spare WebView of the window in use.
    spare: preload::Preload,
    /// When to register the next portion of request filters.
    filters_due: Option<Instant>,
    /// When to ask translated pages for text added since (see
    /// `BrowserWindow::follow_translation`); `None` while no page is.
    translate_follow_due: Option<Instant>,
    /// When to hide the views a tab switch left covered.
    hide_due: Option<Instant>,
    redraw_due: Option<Instant>,
    /// When to give the keyboard focus to a tab that was just shown.
    focus_due: Option<Instant>,
    /// Wakes the event loop at the nearest deadline.
    waker: Option<waker::Waker>,
    /// Session of the previous run, offered for restore after a crash.
    previous_session: Option<Session>,
    /// Closed tabs loaded at startup while no normal window exists yet (for
    /// example after a `--private` launch), preserved until a normal window
    /// opens so private-only runs never overwrite SQLite `closed_tabs` with `[]`.
    pending_closed_tabs: Vec<crate::tabs::ClosedTab>,
    /// The previous run did not end as it should: an error report is
    /// offered once the browser has started (see `offer_crash_report`).
    previous_run_unclean: bool,
    /// True when startup quarantined a corrupted profile database and opened a
    /// fresh one, so the user is shown `infobar.db_recovered` once.
    db_recovered: bool,
    self_test: Option<selftest::SelfTest>,
    #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
    recovery_probe: Option<recovery_probe::Probe>,
    #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
    recovery_save: session::SaveSchedule,
    /// The icon in the notification area, while "Keep running in the
    /// tray" is on (see `sync_tray`).
    tray: Option<tray::Tray>,
    /// The window that closing hid in the tray instead of closing; it
    /// comes back with a click on the icon or a later launch.
    in_tray: Option<WindowId>,
    /// The windows extensions open of their own, and their bridge pages.
    pub extension_windows: extension_windows::ExtensionWindows,
    /// The language the taskbar's tasks were last written in.
    jump_list_language: Option<String>,
    /// The browser's window given the focus back from an extension's
    /// window, when, and which of the tries (`PAGE_FOCUS_TRIES_MS`) is next:
    /// its page is given the focus again while the system settles which
    /// window is active (`refocus_after_extension_window`).
    pub(crate) page_focus_pending: Option<(WindowId, std::time::Instant, usize)>,
    /// What the tries to give the page the focus back found (the
    /// self-test's report).
    pub(crate) page_focus_trace: Vec<String>,
}

impl App {
    fn new(core: Core, instance: InstanceGuard, previous_session: Option<Session>) -> App {
        App {
            core,
            windows: HashMap::new(),
            focus_order: Vec::new(),
            torn_off: None,
            _instance: Some(instance),
            exit_code: None,
            session_save: Default::default(),
            next_housekeeping: Instant::now() + HOUSEKEEPING_INTERVAL,
            tab_work: Maintenance::new(),
            next_memory_check: Instant::now() + MEMORY_CHECK_INTERVAL,
            next_subscription_check: Instant::now() + subscriptions::CHECK_EVERY,
            warmup_due: Some(Instant::now() + WARMUP_DELAY),
            warmup_latest: Instant::now() + WARMUP_LATEST,
            warmup_stage: 0,
            spare: preload::Preload::new(Instant::now() + SPARE_VIEW_STARTUP_DELAY),
            filters_due: None,
            translate_follow_due: None,
            hide_due: None,
            redraw_due: None,
            focus_due: None,
            waker: None,
            previous_run_unclean: previous_session.as_ref().is_some_and(|s| !s.clean_exit),
            db_recovered: false,
            previous_session,
            pending_closed_tabs: Vec::new(),
            self_test: None,
            #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
            recovery_probe: None,
            #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
            recovery_save: Default::default(),
            tray: None,
            in_tray: None,
            extension_windows: extension_windows::ExtensionWindows::default(),
            jump_list_language: None,
            page_focus_pending: None,
            page_focus_trace: Vec::new(),
        }
    }

    /// What extensions opened as Chrome windows of the engine's own, as tabs
    /// of the last window used that is not private.
    #[cfg(all(windows, feature = "cef-engine"))]
    fn open_stray_urls(&mut self) {
        let pages = crate::webview::host::stray_pages();
        if pages.is_empty() {
            return;
        }
        let window = self
            .focus_order
            .iter()
            .rev()
            .chain(self.windows.keys())
            .find(|id| self.windows.get(id).is_some_and(|win| !win.private))
            .copied();
        for (url, context) in pages {
            // In the context (and so through the proxy) of the extension's
            // window it was to open in.
            if crate::navigation::is_web_url(&url) {
                if let Some(win) = window.and_then(|id| self.windows.get_mut(&id)) {
                    win.open_tab(&mut self.core, &url, InsertAt::End, true, None, &context);
                }
            } else {
                tracing::info!(
                    "an extension's window for an address not opened as a tab was dropped"
                );
            }
        }
    }

    pub fn current_window_id(&self) -> Option<WindowId> {
        self.focus_order
            .iter()
            .rev()
            .find(|id| self.windows.contains_key(id))
            .copied()
            .or_else(|| self.windows.keys().next().copied())
    }

    fn touch_focus(&mut self, id: WindowId) {
        if self.focus_order.last() != Some(&id) {
            self.focus_order.retain(|other| *other != id);
            self.focus_order.push(id);
        }
    }

    pub fn open_window(
        &mut self,
        target: &EventLoopWindowTarget<UserEvent>,
        options: WindowOptions<'_>,
    ) -> Option<WindowId> {
        let is_private = options.private;
        match BrowserWindow::open(&mut self.core, target, options) {
            Ok(mut window) => {
                if !is_private && !self.pending_closed_tabs.is_empty() {
                    for tab in std::mem::take(&mut self.pending_closed_tabs) {
                        window.strip.push_closed(tab);
                    }
                }
                let id = window.id();
                self.windows.insert(id, window);
                self.touch_focus(id);
                Some(id)
            }
            Err(err) => {
                tracing::error!(%err, "failed to open a browser window");
                None
            }
        }
    }

    /// Moves tab `tab` of window `from` to `to` (see `browser::window::
    /// tab_move`). A point on the screen where a dragged tab was dropped
    /// that is over the tabs of another window of the same kind puts it
    /// there; elsewhere it gets a new window there - or, if it was its
    /// window's only tab, that window goes there instead.
    fn move_tab(
        &mut self,
        target: &EventLoopWindowTarget<UserEvent>,
        from: WindowId,
        tab: TabId,
        to: state::TabDestination,
    ) {
        use state::TabDestination;
        let Some(source) = self.windows.get(&from) else {
            return;
        };
        if source.strip.get(tab).is_none() {
            return;
        }
        let private = source.private;
        let to = match to {
            TabDestination::NewWindow { at: Some(point) } => self
                .window_with_tabs_at(point, from, private)
                .unwrap_or(TabDestination::NewWindow { at: Some(point) }),
            other => other,
        };
        let only_tab = source.strip.len() <= 1;
        let placement = {
            let size = source.window.outer_size();
            let position = source
                .window
                .outer_position()
                .unwrap_or(tao::dpi::PhysicalPosition::new(0, 0));
            let (x, y) = match &to {
                TabDestination::NewWindow { at: Some((x, y)) } => (*x - 120, *y - 16),
                _ => (position.x + 40, position.y + 40),
            };
            crate::tabs::session::WindowPlacement {
                x,
                y,
                width: size.width,
                height: size.height,
                maximized: false,
            }
        };
        match &to {
            TabDestination::NewWindow { at } if only_tab => {
                // Its only tab dragged out: the window itself moves there.
                if let (Some(_), Some(win)) = (at, self.windows.get(&from)) {
                    win.window.set_maximized(false);
                    win.window
                        .set_outer_position(tao::dpi::PhysicalPosition::new(
                            placement.x,
                            placement.y,
                        ));
                }
                return;
            }
            // Only into a window of its own kind - checked before the tab
            // leaves its window, which closes if it was its last.
            TabDestination::Window { id, .. }
                if *id == from
                    || self
                        .windows
                        .get(id)
                        .is_none_or(|win| win.private != private) =>
            {
                return;
            }
            _ => {}
        }
        let core = &mut self.core;
        let id = match to {
            TabDestination::NewWindow { .. } => {
                let Some(source) = self.windows.get_mut(&from) else {
                    return;
                };
                let options = WindowOptions {
                    private,
                    placement: Some(placement).filter(|p| p.is_sane()),
                    tabs: InitialTabs::AwaitingMove,
                };
                let mut dest = match BrowserWindow::open(core, target, options) {
                    Ok(window) => window,
                    Err(err) => {
                        tracing::error!(%err, "could not open a window for the tab");
                        return;
                    }
                };
                let moved = source.move_tab_to(core, tab, &mut dest, crate::tabs::InsertAt::End);
                watchdog::stage("window_open");
                if !moved {
                    return;
                }
                let id = dest.id();
                dest.window.set_visible(true);
                dest.window.set_focus();
                dest.next_save_dialog(core);
                self.windows.insert(id, dest);
                id
            }
            TabDestination::Window { id, index } => {
                let [Some(source), Some(dest)] = self.windows.get_disjoint_mut([&from, &id]) else {
                    return;
                };
                if !source.move_tab_to(core, tab, dest, crate::tabs::InsertAt::Index(index)) {
                    return;
                }
                dest.window.set_focus();
                dest.next_save_dialog(core);
                id
            }
        };
        self.touch_focus(id);
        tracing::debug!(tab, "a tab moved to another window");
    }

    /// Keeps the list of windows a tab's menu offers to move it to: while
    /// there is only one window, none. Checks existing entries in place first
    /// so steady-state `pump()` turns allocate and sort nothing.
    fn list_windows(&mut self) {
        if self.windows.len() < 2 {
            if !self.core.window_list.is_empty() {
                self.core.window_list.clear();
            }
            return;
        }
        let open_count = self.windows.values().filter(|win| !win.closing).count();
        if open_count < 2 {
            if !self.core.window_list.is_empty() {
                self.core.window_list.clear();
            }
            return;
        }
        let unchanged = self.core.window_list.len() == open_count
            && self.core.window_list.iter().all(|entry| {
                self.windows.get(&entry.id).is_some_and(|win| {
                    !win.closing
                        && win.serial == entry.serial
                        && win.private == entry.private
                        && win.strip.len() == entry.tabs
                        && entry.title.as_str()
                            == win.strip.active().map_or("", |tab| tab.title.as_str())
                })
            });
        if unchanged {
            return;
        }
        let list = &mut self.core.window_list;
        list.clear();
        list.extend(self.windows.values().filter(|win| !win.closing).map(|win| {
            super::shell::state::WindowEntry {
                serial: win.serial,
                id: win.id(),
                private: win.private,
                title: win
                    .strip
                    .active()
                    .map(|tab| tab.title.clone())
                    .unwrap_or_default(),
                tabs: win.strip.len(),
            }
        }));
        list.sort_by_key(|entry| entry.serial);
    }

    /// Tab `tab` pulled off window `from`'s strip, the button still down at
    /// `at`: in a window of its own from now on (the window itself, for its
    /// only tab), which Windows moves with the pointer.
    fn tear_off_tab(
        &mut self,
        target: &EventLoopWindowTarget<UserEvent>,
        from: WindowId,
        tab: TabId,
        at: (i32, i32),
    ) {
        let Some(source) = self.windows.get(&from) else {
            return;
        };
        let window = if source.strip.len() <= 1 {
            Some(from)
        } else {
            let before: std::collections::HashSet<WindowId> =
                self.windows.keys().copied().collect();
            self.move_tab(
                target,
                from,
                tab,
                state::TabDestination::NewWindow { at: Some(at) },
            );
            self.windows.keys().find(|id| !before.contains(id)).copied()
        };
        let Some(win) = window.and_then(|id| self.windows.get(&id)) else {
            return;
        };
        if win.window.is_maximized() {
            win.window.set_maximized(false);
        }
        // Held by its tab: the pointer stays over the window's tabs.
        let scale = win.window.scale_factor();
        win.window
            .set_outer_position(tao::dpi::PhysicalPosition::new(
                at.0 - (120.0 * scale) as i32,
                at.1 - (16.0 * scale) as i32,
            ));
        win.window.set_focus();
        // Only while the button is still down: let go already, Windows would
        // move the window with the pointer until the next click.
        if pointer_state().is_some_and(|(down, _)| down) {
            let _ = win.window.drag_window();
            self.torn_off = window;
        }
    }

    /// While a torn-off tab's window follows the pointer, the window whose
    /// tabs are under it shows where the tab would go; let go there, the tab
    /// goes into it.
    fn follow_torn_off_tab(&mut self) {
        let Some(id) = self.torn_off else {
            return;
        };
        let Some((down, point)) = pointer_state() else {
            self.torn_off = None;
            self.show_tab_drop_hint(id, None);
            return;
        };
        if down {
            self.show_tab_drop_hint(id, Some(point));
            return;
        }
        self.torn_off = None;
        self.show_tab_drop_hint(id, None);
        let Some(win) = self.windows.get(&id) else {
            return;
        };
        let (private, only) = (win.private, win.strip.len() == 1);
        let tab = win.strip.active_id();
        if let (true, Some(tab)) = (only, tab) {
            if let Some(to) = self.window_with_tabs_at(point, id, private) {
                self.core.queue(AppAction::MoveTab { from: id, tab, to });
            }
        }
    }

    /// Shows in the window whose tabs are at `at` (physical pixels) where a
    /// tab dragged from window `from` would go; the other windows show none.
    fn show_tab_drop_hint(&mut self, from: WindowId, at: Option<(i32, i32)>) {
        let private = self.windows.get(&from).is_some_and(|win| win.private);
        let hint = at.and_then(|point| self.window_with_tabs_at(point, from, private));
        for (id, win) in &mut self.windows {
            let index = match &hint {
                Some(state::TabDestination::Window { id: there, index }) if there == id => {
                    Some(*index)
                }
                _ => None,
            };
            if win.drop_hint != index {
                win.drop_hint = index;
                win.chrome_event("tabs.drop_hint", &json!({ "index": index }));
            }
        }
    }

    /// The window of the same kind (private or not) whose tabs are at
    /// `point` (physical pixels of the screen), other than `except`, and
    /// where among its tabs.
    fn window_with_tabs_at(
        &self,
        (x, y): (i32, i32),
        except: WindowId,
        private: bool,
    ) -> Option<state::TabDestination> {
        // The top of a window, where its tabs are, in logical pixels.
        const TAB_BAND: f64 = 48.0;
        self.focus_order
            .iter()
            .rev()
            .filter(|id| **id != except)
            .filter_map(|id| self.windows.get(id).map(|win| (*id, win)))
            .filter(|(_, win)| win.private == private && !win.window.is_minimized())
            .find_map(|(id, win)| {
                let position = win.window.inner_position().ok()?;
                let size = win.window.inner_size();
                let scale = win.window.scale_factor();
                let (left, top) = (position.x, position.y);
                let band = (TAB_BAND * scale) as i32;
                let inside = x >= left
                    && x < left + size.width as i32
                    && y >= top - band / 2
                    && y < top + band;
                inside.then(|| state::TabDestination::Window {
                    id,
                    index: win.tab_index_at(f64::from(x - left) / scale),
                })
            })
    }

    /// Opens the windows the browser starts with.
    fn open_startup_windows(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        let args = self.core.args.clone();
        let supervisor_restored = crate::app::supervisor::restored();
        let restore_requested = args.restart_of.is_some()
            || supervisor_restored
            || self.core.settings.startup_mode == StartupMode::RestoreSession;
        let last = self.previous_session.as_ref();
        let crashed = last.is_some_and(|s| !s.clean_exit && !s.is_empty());
        let placement = last
            .and_then(|s| s.windows.first())
            .and_then(|w| w.placement);
        self.clear_after_unclean_exit(should_clear_after_unclean_exit(
            last.is_some_and(|s| !s.clean_exit),
            supervisor_restored,
        ));

        let mut opened = Vec::new();
        if restore_requested && (!args.private || supervisor_restored) {
            if let Some(mut session) = self.previous_session.take() {
                opened = session.restore_windows(|window| {
                    self.open_window(
                        target,
                        WindowOptions {
                            private: false,
                            placement: window.placement,
                            tabs: InitialTabs::Restore(window),
                        },
                    )
                });
                // focus_order runs from least recent to most recent. Restore
                // the entire order, including the second and third windows.
                for &id in opened.iter().rev() {
                    self.touch_focus(id);
                }
                if !session.is_empty() {
                    self.previous_session = Some(session);
                }
            }
        }
        if opened.is_empty() {
            let tabs = if !args.urls.is_empty() {
                InitialTabs::Urls(args.urls.clone())
            } else if self.core.settings.startup_mode == StartupMode::Homepage && !args.private {
                InitialTabs::Urls(vec![self.core.settings.homepage.clone()])
            } else {
                InitialTabs::NewTab
            };
            let id = self.open_window(
                target,
                WindowOptions {
                    private: args.private,
                    placement,
                    tabs,
                },
            );
            opened.extend(id);
            if crashed && !args.private && !restore_requested {
                if let Some(win) = id.and_then(|id| self.windows.get_mut(&id)) {
                    win.add_infobar(
                        "info",
                        "restore-session",
                        "infobar.restore_session",
                        json!({}),
                        vec![InfobarAction {
                            id: "restore".into(),
                            label_key: "infobar.restore".into(),
                            primary: true,
                        }],
                    );
                }
            }
        } else if !args.urls.is_empty() {
            if let Some(win) = opened.first().and_then(|id| self.windows.get_mut(id)) {
                for url in &args.urls {
                    if let Some(display) = win.resolve_to_display(&mut self.core, url) {
                        win.open_tab(
                            &mut self.core,
                            &display,
                            InsertAt::End,
                            true,
                            None,
                            DEFAULT_CONTEXT,
                        );
                    }
                }
            }
        }
        // If a native window could not be created, keep its tabs lazy in
        // the first available normal window, preserving the active selection.
        if restore_requested {
            if let Some(win) = opened
                .first()
                .and_then(|id| self.windows.get_mut(id))
                .filter(|win| !win.private)
            {
                if let Some(failed) = self.previous_session.take() {
                    for saved in &failed.windows {
                        win.append_saved_session(&mut self.core, saved, false);
                    }
                }
            }
        }
        if opened.is_empty() {
            tracing::error!("no window could be opened; exiting");
            // Do not overwrite the stored session or run clear_on_exit when
            // startup could not open a single window (for example a transient
            // OS/CEF failure), so recovery state and user data stay intact.
            self.begin_exit_inner(4, false);
        }
    }

    // ---------------------------------------------------------------- events --

    /// Handles a window event. Returns `true` when the shell should run
    /// `pump()` / `flush_windows()` / `cef::pump()` on this turn. High-rate
    /// events like `Moved` (fired on every pixel of window drag) and ignored
    /// input events return `false` so dragging stays smooth.
    fn on_window_event(&mut self, id: WindowId, event: WindowEvent<'_>) -> bool {
        if self.extension_windows.owns(id) {
            self.on_extension_window_event(id, event);
            return true;
        }
        match event {
            WindowEvent::CloseRequested => {
                self.close_window(id, false);
                true
            }
            WindowEvent::Focused(false) if self.torn_off == Some(id) => {
                // A system surface can interrupt the native window move
                // before we observe a mouse release. Keep the detached tab
                // in its window and discard the pending drop.
                self.torn_off = None;
                self.show_tab_drop_hint(id, None);
                true
            }
            WindowEvent::Focused(true) => {
                // Made active again after an extension's window closed: the
                // system gives the focus to the window itself, so the page
                // is given it now, as before that window opened.
                if let Some((pending, _, _)) = self.page_focus_pending {
                    if pending == id {
                        if let Some(win) = self.windows.get(&id) {
                            win.focus_content();
                        }
                    }
                }
                if self.current_window_id() != Some(id) {
                    // The spare view follows the window in use.
                    self.core.spare_wanted = true;
                }
                self.touch_focus(id);
                true
            }
            // The look of the window changed. With the "system" theme that
            // is the system switching between light and dark, and the window
            // follows. With a theme of the user's choice it is only the echo
            // of that choice and says nothing about the system.
            WindowEvent::ThemeChanged(theme)
                if self.core.settings.theme == crate::settings::Theme::System =>
            {
                self.core.system_dark = theme == tao::window::Theme::Dark;
                let appearance = self.core.appearance();
                tracing::debug!(dark = appearance.dark, "the system's look changed");
                if let Some(win) = self.windows.get_mut(&id) {
                    win.apply_appearance(appearance);
                }
                true
            }
            WindowEvent::ThemeChanged(_) => false,
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(win) = self.windows.get_mut(&id) {
                    win.dismiss_overlay(&mut self.core, "the window was resized");
                    win.close_extension_popup("the window was resized", false);
                    if win.follow_minimized() {
                        // Back from the taskbar: drawn anew once more in a
                        // moment, as after a GPU failure.
                        self.core.redraw_wanted = true;
                    }
                    win.layout();
                    win.mark_dirty();
                    win.session_dirty = true;
                }
                true
            }
            WindowEvent::Moved(_) => {
                if let Some(win) = self.windows.get_mut(&id) {
                    win.session_dirty = true;
                }
                false
            }
            _ => false,
        }
    }

    fn on_user_event(&mut self, event: UserEvent) {
        // What the UI thread is about to do, in a few words, for the report
        // of a stall (the commands name themselves in `handlers`).
        match &event {
            UserEvent::View { event, .. } => {
                watchdog::note_static(watchdog::view_event_label(event))
            }
            UserEvent::Reply { .. } => watchdog::note_static("an answer to a page"),
            UserEvent::Task(_) => watchdog::note_static("work finished in the background"),
            UserEvent::Instance(_) => watchdog::note_static("a later launch of the browser"),
            UserEvent::Tray(_) => watchdog::note_static("the tray icon"),
            UserEvent::Wake => watchdog::note_static("a deadline"),
            #[cfg(feature = "cef-engine")]
            UserEvent::Engine(_) | UserEvent::EnginePump => {}
        }
        match event {
            // A tab moved to another window posts its events under the
            // window it was made in: they go where the tab is now.
            UserEvent::View {
                window,
                view,
                event,
            } => {
                let window = self.core.view_windows.get(&view).copied().unwrap_or(window);
                if self.extension_windows.owns(window) {
                    self.on_extension_windows_view_event(window, view, event);
                    return;
                }
                if matches!(
                    event,
                    ViewEvent::Ipc { .. } | ViewEvent::Focused { .. } | ViewEvent::Command(_)
                ) {
                    self.touch_focus(window);
                }
                // The user clicked somewhere, used a shortcut or the toolbar:
                // the page is not given the focus back over that.
                let user_acted = matches!(
                    event,
                    ViewEvent::Focused { by_browser: false } | ViewEvent::Command(_)
                ) || (matches!(event, ViewEvent::Ipc { .. })
                    && self
                        .windows
                        .get(&window)
                        .is_some_and(|win| win.chrome_view().id == view));
                if user_acted && self.page_focus_pending.is_some() {
                    self.page_focus_pending = None;
                    self.page_focus_trace.push("stopped: the user acted".into());
                }
                if let ViewEvent::ProcessFailed { kind } = &event {
                    if kind == "browser" {
                        let context = self
                            .windows
                            .get(&window)
                            .and_then(|win| win.context_of_view(view));
                        if let Some(context) = context {
                            self.on_engine_exit(&context);
                            return;
                        }
                    }
                }
                if let Some(win) = self.windows.get_mut(&window) {
                    win.on_view_event(&mut self.core, view, event);
                } else if let ViewEvent::PopupAttached { token, .. } = event {
                    drop(crate::webview::host::take_pending_popup(token));
                }
            }
            UserEvent::Reply {
                window,
                view,
                token,
                id,
                result,
            } => {
                let window = self.core.view_windows.get(&view).copied().unwrap_or(window);
                let Some(win) = self.windows.get(&window) else {
                    return;
                };
                let Some(role) = win.role_of(view) else {
                    return;
                };
                // A tab's document may have changed since the request; the
                // token-addressed reply is then a no-op in the new document.
                if matches!(role, ViewRole::Tab(_)) && win.token_of(role) != Some(token.as_str()) {
                    return;
                }
                if let Some(script) = reply_script(&token, id, &result) {
                    win.eval_in(role, &script);
                }
            }
            UserEvent::Task(task) => task(self),
            // Nothing to do here: `pump` runs after every event and does
            // whatever has become due.
            UserEvent::Wake => {
                if let Some(waker) = &self.waker {
                    waker.fired();
                }
            }
            UserEvent::Instance(request) => self.on_instance_request(request),
            UserEvent::Tray(tray::TrayCommand::Show) => self.show_from_tray(),
            UserEvent::Tray(tray::TrayCommand::Quit) => self.core.queue(AppAction::Quit),
            UserEvent::Tray(tray::TrayCommand::Shutdown) => self.begin_exit(0),
            #[cfg(feature = "cef-engine")]
            UserEvent::Engine(delay) => crate::webview::cef::schedule(delay),
            #[cfg(feature = "cef-engine")]
            UserEvent::EnginePump => {}
        }
    }

    /// The engine browser process of network context `context` ended, and
    /// every WebView in it with it - in every window (see
    /// `browser::window::recovery`). Its environment is dropped, so that the
    /// next WebView of the context starts a new one, and each window is put
    /// back on its feet. Reported by each of those views: the first report
    /// does the work, the others come from views that are gone by then.
    fn on_engine_exit(&mut self, context: &str) {
        if self.exit_code.is_some() {
            // The browser is closing: its engine going is no failure.
            return;
        }
        let calm = crate::browser::window::recovery::restart_is_calm(
            &mut self.core.engine_exits,
            Instant::now(),
        );
        tracing::error!(
            context,
            calm,
            recent = self.core.engine_exits.len(),
            "the engine's browser process ended; starting it again"
        );
        self.core.contexts.remove(context);
        // The bridges and windows of extensions in it went with it; the
        // bridges are opened again once it runs (`check_extension_bridges`).
        self.forget_extension_context(context);
        if context == DEFAULT_CONTEXT {
            self.core.spare_wanted = true;
        }
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        let mut ok = true;
        for id in ids {
            if let Some(win) = self.windows.get_mut(&id) {
                ok &= win.recover_from_engine_exit(&mut self.core, context, calm);
            }
        }
        if !ok && self.core.args.self_test.is_none() {
            // Not even the toolbar could be created again: the window would
            // stay blank. Restarting the browser (the session is saved and
            // brought back) is what the user would have to do anyway.
            tracing::error!("the engine did not start again: restarting the browser");
            self.restart(&[]);
        }
    }

    fn on_instance_request(&mut self, request: InstanceRequest) {
        if !(request.new_window || request.private) {
            // A launch while the browser waits in the tray brings its
            // window back, with whatever the launch asked to open.
            self.restore_from_tray();
        }
        if request.new_window || request.private || self.windows.is_empty() {
            self.core.queue(AppAction::NewWindow {
                private: request.private,
                urls: request.urls,
            });
            return;
        }
        let Some(id) = self.current_window_id() else {
            return;
        };
        if let Some(win) = self.windows.get_mut(&id) {
            if request.urls.is_empty() {
                win.open_tab(
                    &mut self.core,
                    "velocity://newtab",
                    InsertAt::End,
                    true,
                    None,
                    DEFAULT_CONTEXT,
                );
            }
            for url in &request.urls {
                if let Some(display) = win.resolve_to_display(&mut self.core, url) {
                    win.open_tab(
                        &mut self.core,
                        &display,
                        InsertAt::End,
                        true,
                        None,
                        DEFAULT_CONTEXT,
                    );
                }
            }
            win.window.set_minimized(false);
            win.window.set_focus();
        }
    }

    // --------------------------------------------------------------- actions --

    fn process_actions(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        // Handling an action can queue more; bound the rounds defensively.
        for _ in 0..8 {
            if self.exit_code.is_some() {
                self.core.actions.clear();
                return;
            }
            let actions = std::mem::take(&mut self.core.actions);
            if actions.is_empty() {
                return;
            }
            for action in actions {
                if self.exit_code.is_some() {
                    self.core.actions.clear();
                    return;
                }
                self.apply_action(target, action);
            }
        }
        if !self.core.actions.is_empty() {
            tracing::warn!(
                remaining = self.core.actions.len(),
                "action queue stayed busy after 8 rounds; deferring remaining actions"
            );
        }
    }

    fn apply_action(&mut self, target: &EventLoopWindowTarget<UserEvent>, action: AppAction) {
        match action {
            AppAction::NewWindow { private, urls } => {
                let tabs = if urls.is_empty() {
                    InitialTabs::NewTab
                } else {
                    InitialTabs::Urls(urls)
                };
                self.open_window(
                    target,
                    WindowOptions {
                        private,
                        placement: None,
                        tabs,
                    },
                );
            }
            AppAction::CloseWindow(id) => self.close_window(id, false),
            AppAction::ForceCloseWindow(id) => self.close_window(id, true),
            AppAction::OpenProfile(profile) => {
                let mut args = vec!["--profile".to_string(), profile];
                if let Some(dir) = &self.core.args.user_data_dir {
                    args.push("--user-data-dir".into());
                    args.push(dir.to_string_lossy().into_owned());
                }
                if let Err(err) = platform::spawn_self(&args) {
                    tracing::error!(%err, "cannot start another profile");
                }
            }
            AppAction::Restart => self.restart(&[]),
            AppAction::Quit => self.quit_with_confirmation(),
            AppAction::ForceQuit => self.begin_exit(0),
            AppAction::SettingsChanged { keys } => self.on_settings_changed(&keys),
            AppAction::BookmarksChanged => self.refresh_bookmarks(),
            AppAction::HistoryChanged => {
                for win in self.windows.values_mut().filter(|w| !w.private) {
                    win.broadcast_page_event("history.changed", &json!({}));
                }
            }
            AppAction::DownloadsChanged { private } => {
                for win in self.windows.values_mut().filter(|w| w.private == private) {
                    win.download_event("downloads.changed", &Value::Null);
                }
            }
            AppAction::DownloadProgress(id) => {
                if let Some(item) = self.core.downloads_live.get(&id) {
                    let bytes =
                        json!({"id":id, "received_bytes":item.received, "total_bytes":item.total});
                    for win in self
                        .windows
                        .values_mut()
                        .filter(|w| w.private == item.private)
                    {
                        win.download_event("downloads.progress", &bytes);
                    }
                }
            }
            AppAction::FilterDomainsAdded(domains) => {
                for win in self.windows.values() {
                    for (_, view) in win.views() {
                        view.watch_domains(&domains);
                    }
                }
                self.core.filter_work = true;
                self.renew_spare_views();
            }
            AppAction::ControlDownload { row, action } => {
                for win in self.windows.values() {
                    let route = win
                        .downloads
                        .iter()
                        .find(|(_, (candidate, _))| *candidate == row)
                        .map(|(key, _)| *key);
                    if let Some((view, key)) = route {
                        if let Some(view) = win.view_by_id(view) {
                            view.control_download(key, action);
                        } else if let Some(popup) = win.extension_popup_view_by_id(view) {
                            popup.control_download(key, action);
                        } else if let Some(own) = self.extension_windows.view_by_id(view) {
                            own.control_download(key, action);
                        }
                        break;
                    }
                }
            }
            AppAction::ExtensionWindows => self.extension_windows_work(target),
            AppAction::TabDragHint { from, at } => self.show_tab_drop_hint(from, at),
            AppAction::TearOffTab { from, tab, at } => self.tear_off_tab(target, from, tab, at),
            AppAction::MoveTab { from, tab, to } => self.move_tab(target, from, tab, to),
            AppAction::RestorePreviousSession(id) => self.restore_previous_session(target, id),
        }
    }

    fn restore_previous_session(
        &mut self,
        target: &EventLoopWindowTarget<UserEvent>,
        id: WindowId,
    ) {
        if self.windows.get(&id).is_none_or(|win| win.private) {
            return;
        }
        let Some(session) = self.previous_session.take() else {
            return;
        };
        let mut saved = session.windows.iter().filter(|w| !w.tabs.is_empty());
        // The window that asked to restore takes the first saved window's
        // tabs; it already exists and has to keep whatever it was showing
        // folded in alongside them.
        if let Some(first) = saved.next() {
            if let Some(win) = self.windows.get_mut(&id) {
                win.append_saved_session(&mut self.core, first, true);
            }
        }
        // Every other saved window gets a window of its own, the same way
        // the automatic restore at startup already does - instead of
        // folding its tabs into the one window that asked to restore.
        for window in saved {
            let opened = self.open_window(
                target,
                WindowOptions {
                    private: false,
                    placement: window.placement,
                    tabs: InitialTabs::Restore(window),
                },
            );
            if opened.is_none() {
                if let Some(win) = self.windows.get_mut(&id) {
                    win.append_saved_session(&mut self.core, window, false);
                }
            }
        }
        // Each open_window call above just pushed its new window to the
        // tail of focus_order, which current_window_id() reads as "most
        // recent" - demoting `id`, the window the user actually clicked
        // Restore in, below windows it never touched. Restore its place.
        self.touch_focus(id);
    }

    fn on_settings_changed(&mut self, keys: &[String]) {
        // The first-run setup was finished (or skipped) in one tab: the
        // others that show it close it too.
        if keys.iter().any(|k| k == "onboarding_completed")
            && self.core.settings.onboarding_completed
        {
            for win in self.windows.values() {
                win.broadcast_page_event("onboarding.completed", &json!({}));
            }
        }
        let appearance = keys.iter().any(|k| is_appearance_setting(k));
        if keys.iter().any(|k| k == "language") {
            let language = state::resolve_language(&self.core.settings.language);
            if language != self.core.language {
                self.core.language = language;
                for win in self.windows.values_mut() {
                    win.reload_ui_documents(&mut self.core);
                }
            }
        }
        // The content filter and the engine's tracking prevention follow
        // their settings at once; no restart is involved.
        let adblock = keys.iter().any(|k| k == "adblock_enabled");
        if adblock {
            self.core
                .filter
                .set_enabled(self.core.settings.adblock_enabled);
        }
        #[cfg(windows)]
        if adblock {
            self.refresh_cosmetics();
        }
        if adblock && self.core.settings.adblock_enabled {
            // Views created while blocking was off never registered the list.
            for win in self.windows.values() {
                for (_, view) in win.views() {
                    view.start_filters();
                }
            }
            self.core.filter_work = true;
        }
        let tracking = keys.iter().any(|k| k == "tracking_prevention");
        let theme = keys.iter().any(|k| k == "theme");
        let website_theme = keys.iter().any(|k| k == "website_theme");
        if theme {
            // The "system" theme comes out as the system looks now.
            self.core.system_dark = platform::system_prefers_dark();
        }
        let look = (theme || website_theme).then(|| self.core.appearance());
        let config = appearance.then(|| self.core.ui_config());
        let dir = keys
            .iter()
            .any(|k| k == "download_dir")
            .then(|| self.core.download_dir());
        let file_urls = keys.iter().any(|k| k == "file_urls_enabled");
        let ask = keys.iter().any(|k| k == "ask_download_location");
        let widgets = keys.iter().any(|k| {
            matches!(
                k.as_str(),
                "newtab_widgets" | "newtab_currency" | "newtab_weather_city"
            )
        });
        let changes = json!({ "keys": keys });
        for win in self.windows.values_mut() {
            win.mark_dirty();
            if let Some(look) = look {
                win.apply_appearance(look);
            }
            if tracking {
                // The level belongs to the profile, so one view per context
                // is enough; setting it on each is simply idempotent.
                for (_, view) in win.views() {
                    view.set_tracking_prevention(self.core.settings.tracking_prevention);
                }
            }
            if let Some(config) = &config {
                win.chrome_event("ui.config", config);
                win.overlay_event("ui.config", config);
                win.broadcast_page_event("ui.config", config);
            }
            win.broadcast_page_event("settings.changed", &changes);
            if widgets && !win.private {
                win.broadcast_page_event("newtab.widgets_changed", &Value::Null);
            }
            if file_urls || dir.is_some() || ask {
                for (_, view) in win.views() {
                    if file_urls {
                        view.set_file_urls_enabled(self.core.settings.file_urls_enabled);
                    }
                    if let Some(dir) = &dir {
                        view.set_download_dir(dir.clone());
                    }
                    if ask {
                        view.set_ask_download_location(self.core.settings.ask_download_location);
                    }
                }
            }
        }
        if keys.iter().any(|k| k.starts_with("proxy_")) {
            self.core.apply_proxy_settings();
        }
        self.sync_restart_notice();
        if spare_view_follows(keys) {
            self.renew_spare_views();
        }
        if keys
            .iter()
            .any(|k| k == "minimize_to_tray" || k == "language")
        {
            self.sync_tray();
            self.sync_jump_list();
        }
    }

    /// Reloads the bookmarks bar and the "bookmarked" state of active tabs.
    pub fn refresh_bookmarks(&mut self) {
        self.core.db_then(
            |conn| {
                let invalid =
                    |e: bookmarks::BookmarkError| crate::storage::Error::Invalid(e.to_string());
                let (bar, other) = bookmarks::view::toolbar(conn).map_err(invalid)?;
                let icons = crate::history::favicons_of(conn, &bar.hosts())?;
                Ok((bar, other, icons))
            },
            |app, result| {
                let (bar, other, icons) = match result {
                    Ok(value) => value,
                    Err(err) => {
                        tracing::warn!(%err, "cannot refresh the bookmarks bar");
                        return;
                    }
                };
                for (host, data) in icons {
                    app.core.remember_loaded_favicon(host, data);
                }
                let private_only = !app.windows.values().any(|win| !win.private);
                if app.core.settings.may_prefetch_site_icons(private_only) {
                    let mut seen_hosts = std::collections::HashSet::new();
                    let mut missing_urls = Vec::new();
                    for item in &bar.items {
                        if !item.host.is_empty()
                            && app.core.favicon_for_host(&item.host).is_none()
                            && seen_hosts.insert(item.host.as_str())
                        {
                            if let Some(url) = item.url.as_deref() {
                                missing_urls.push(url.to_string());
                            }
                        }
                    }
                    if !missing_urls.is_empty() {
                        app.core.prefetch_missing_favicons(missing_urls);
                    }
                }
                app.core.bookmarks_other = other;
                app.core.bookmarks_loaded = true;
                // The sites' icons go apart from the items (see
                // `Core::bookmark_icons`).
                app.core.bookmarks_more = bar.next_offset.is_some();
                app.core.bookmarks_bar = bar.items;
                app.core.bookmarks_rev += 1;
                let ids: Vec<WindowId> = app.windows.keys().copied().collect();
                for id in ids {
                    if let Some(win) = app.windows.get_mut(&id) {
                        win.mark_dirty();
                        if let Some(tab) = win.strip.active_id() {
                            win.refresh_bookmarked(&mut app.core, tab);
                        }
                        win.broadcast_page_event("bookmarks.changed", &Value::Null);
                    }
                }
            },
        );
    }

    /// The proxy machinery changed route or lost its proxy.
    /// Proxies or rules were changed: refresh indicators, and note whether
    /// the change needs a restart (the first rule, for instance, moves the
    /// default route onto the gateway).
    pub fn proxy_configuration_changed(&mut self) {
        for win in self.windows.values_mut() {
            win.mark_dirty();
            win.proxy_page_event("proxy.changed", &Value::Null);
        }
        self.sync_restart_notice();
    }

    /// Brings what the windows show in line with whether a restart is called
    /// for: the notice that offers it, and - when the settings forbid direct
    /// connections but the engine of this run is not behind the gateway -
    /// ordinary tabs, which are emptied and stay so until the restart.
    fn sync_restart_notice(&mut self) {
        let paused = self.core.proxy.route_paused(&self.core.settings);
        let newly_paused = paused && !self.core.route_paused;
        let extensions_follow = paused != self.core.route_paused && self.core.extensions_allowed;
        self.core.route_paused = paused;
        let wanted = self.core.restart_wanted();
        for win in self.windows.values_mut() {
            if newly_paused {
                win.pause_default_tabs(&mut self.core);
            }
            let (kind, key) = if paused {
                ("warn", "infobar.restart_paused")
            } else {
                ("info", "infobar.restart_required")
            };
            let same = wanted
                && win
                    .infobars
                    .iter()
                    .find(|bar| bar.tag == "restart-required")
                    .is_some_and(|bar| bar.text_key == key);
            if same {
                continue;
            }
            win.remove_infobars_tagged("restart-required");
            if wanted {
                win.add_infobar(
                    kind,
                    "restart-required",
                    key,
                    json!({}),
                    vec![InfobarAction {
                        id: "restart".into(),
                        label_key: "common.restart_now".into(),
                        primary: true,
                    }],
                );
            }
        }
        if extensions_follow {
            // The extensions of ordinary tabs' engine stop with its pages
            // and start again with them (see `Core::extensions_held`).
            self.sync_extensions(Box::new(|app, _| {
                for win in app.windows.values() {
                    win.broadcast_page_event("extensions.changed", &Value::Null);
                }
            }));
        }
    }

    /// Shows a one-time notice when startup had to quarantine a corrupted
    /// profile database and start with a fresh one.
    fn offer_db_recovered(&mut self) {
        if !should_offer_db_recovered(self.db_recovered, self.core.args.cef_recovery_probe) {
            return;
        }
        let Some(id) = self
            .focus_order
            .iter()
            .rev()
            .copied()
            .find(|id| self.windows.get(id).is_some_and(|win| !win.private))
            .or_else(|| self.current_window_id())
        else {
            return;
        };
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        self.db_recovered = false;
        win.add_infobar(
            "warn",
            "db-recovered",
            "infobar.db_recovered",
            json!({}),
            Vec::new(),
        );
    }

    /// The previous run did not end as it should: a bar in the window in use
    /// (an ordinary one) offers to look at the error report and send it,
    /// with a box not to be asked again. Closing the bar sends nothing.
    fn offer_crash_report(&mut self) {
        let Some(id) = self
            .focus_order
            .iter()
            .rev()
            .copied()
            .find(|id| self.windows.get(id).is_some_and(|win| !win.private))
        else {
            return;
        };
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        win.add_infobar_with_checkbox(
            "warn",
            "crash-report",
            "infobar.crash_report",
            vec![InfobarAction {
                id: "review".into(),
                label_key: "infobar.crash_report_review".into(),
                primary: true,
            }],
            crate::browser::infobars::InfobarCheckbox {
                id: "never".into(),
                label_key: "infobar.crash_report_never".into(),
                checked: false,
            },
        );
    }

    /// Velocity is not the default browser: a bar in the window in use (an
    /// ordinary one, never a private window) offers to make it so, or not
    /// to ask again. Once per run at most; closing the bar only puts the
    /// question off until the next start.
    fn offer_default_browser(&mut self) {
        if !self.core.settings.default_browser_prompt {
            return;
        }
        let Some(id) = self
            .focus_order
            .iter()
            .rev()
            .copied()
            .find(|id| self.windows.get(id).is_some_and(|win| !win.private))
        else {
            return;
        };
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        win.add_infobar(
            "info",
            "default-browser",
            "infobar.default_browser",
            json!({}),
            vec![
                InfobarAction {
                    id: "make_default".into(),
                    label_key: "infobar.default_browser_make".into(),
                    primary: true,
                },
                InfobarAction {
                    id: "never".into(),
                    label_key: "infobar.default_browser_never".into(),
                    primary: false,
                },
            ],
        );
    }

    /// Puts a dismissible "a newer version is available" bar at the top of
    /// every window, with a button that opens Settings.
    pub(crate) fn raise_update_notice(&mut self, status: &crate::update::UpdateStatus) {
        let version = status.latest.clone().unwrap_or_default();
        for win in self.windows.values_mut() {
            win.add_infobar(
                "info",
                "update-available",
                "infobar.update_available",
                json!({ "version": version }),
                vec![InfobarAction {
                    id: "update".into(),
                    label_key: "infobar.update_open".into(),
                    primary: true,
                }],
            );
        }
    }

    pub fn on_proxy_event(&mut self, event: crate::proxy::service::ProxyEvent) {
        use crate::proxy::service::ProxyEvent;
        let checked = if let ProxyEvent::Checked { proxy_id, result } = &event {
            self.core.proxy.on_checked(*proxy_id, result);
            self.core
                .proxy
                .finish_country_check(&self.core.settings, *proxy_id);
            Some(self.core.proxy.check_event(*proxy_id, result))
        } else {
            None
        };
        let current = self.current_window_id();
        for (id, win) in self.windows.iter_mut() {
            win.mark_dirty();
            if let Some(payload) = &checked {
                win.proxy_page_event("proxy.checked", payload);
                continue;
            }
            win.proxy_page_event("proxy.changed", &Value::Null);
            match &event {
                ProxyEvent::RouteChanged { reason, from, to } => {
                    win.remove_infobars_tagged("proxy-down");
                    if Some(*id) == current {
                        let (key, params) = match (reason.as_str(), from, to) {
                            ("failover", Some(from), Some(to)) => {
                                ("toast.proxy_failover", json!({ "from": from, "to": to }))
                            }
                            ("recovered", _, Some(to)) => {
                                ("toast.proxy_restored", json!({ "name": to }))
                            }
                            ("rotation", _, Some(to)) => {
                                ("toast.proxy_rotated", json!({ "name": to }))
                            }
                            (_, _, Some(to)) => ("toast.proxy_switched", json!({ "name": to })),
                            _ => continue,
                        };
                        win.toast("info", key, params);
                    }
                }
                ProxyEvent::Down { name, direct } => {
                    // Notices about a proxy that stopped can be turned off;
                    // that traffic now goes out directly is said always.
                    if !self.core.settings.notify_proxy_issues && !*direct {
                        continue;
                    }
                    // The two outcomes must never be confused: either
                    // traffic is blocked, or it is going out directly.
                    let key = if *direct {
                        "infobar.proxy_down_direct"
                    } else {
                        "infobar.proxy_down"
                    };
                    win.remove_infobars_tagged("proxy-down");
                    win.add_infobar(
                        if *direct { "warn" } else { "danger" },
                        "proxy-down",
                        key,
                        json!({ "name": name }),
                        vec![InfobarAction {
                            id: "open_proxy".into(),
                            label_key: "infobar.open_proxy".into(),
                            primary: true,
                        }],
                    );
                }
                ProxyEvent::Changed | ProxyEvent::Checked { .. } => {}
            }
        }
    }

    // ------------------------------------------------------------- lifecycle --

    /// `AppAction::Quit`: exits unless some window has downloads running,
    /// in which case a warning is shown instead - the same guarantee
    /// closing the last window already gives, extended to the other way
    /// the whole application can be made to quit (installing an update).
    fn quit_with_confirmation(&mut self) {
        let Some(win) = self
            .windows
            .values_mut()
            .find(|win| win.has_active_downloads())
        else {
            self.begin_exit(0);
            return;
        };
        let id = win.id();
        // "Exit" in the tray menu while that window waits in the tray: the
        // warning has to be seen to be answered.
        if self.in_tray == Some(id) {
            self.restore_from_tray();
        }
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        win.add_infobar(
            "warn",
            "quit-with-downloads",
            "infobar.downloads_running",
            json!({}),
            vec![InfobarAction {
                id: "quit_anyway".into(),
                label_key: "infobar.close_anyway".into(),
                primary: false,
            }],
        );
    }

    fn close_window(&mut self, id: WindowId, force: bool) {
        let last = self.windows.len() == 1;
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        if last && !win.private && self.tray.is_some() && self.exit_code.is_none() {
            // "Keep running in the tray": the last window is hidden, not
            // closed. Nothing ends with it - its tabs, its downloads, the
            // proxy service - so neither warning (downloads running, several
            // tabs) has anything to warn of. A private window still closes:
            // what it holds must not outlive it.
            win.closing = false;
            win.remove_infobars_tagged("close-with-downloads");
            win.remove_infobars_tagged("close-multiple-tabs");
            win.hide_overlay(&mut self.core, "hidden to tray");
            win.close_extension_popup("hidden to tray", false);
            win.set_in_tray(true);
            win.window.set_visible(false);
            self.in_tray = Some(id);
            self.save_session(false);
            return;
        }
        if !force && win.has_active_downloads() {
            // Closing a window cancels the transfers running in it: its
            // WebViews go with it. (For the last one, so does the browser.)
            win.closing = false;
            win.add_infobar(
                "warn",
                "close-with-downloads",
                if last {
                    "infobar.downloads_running"
                } else {
                    "infobar.window_downloads_running"
                },
                json!({}),
                vec![InfobarAction {
                    id: "close_anyway".into(),
                    label_key: "infobar.close_anyway".into(),
                    primary: false,
                }],
            );
            if win.strip.is_empty() {
                win.open_tab(
                    &mut self.core,
                    "velocity://downloads",
                    InsertAt::End,
                    true,
                    None,
                    DEFAULT_CONTEXT,
                );
            }
            return;
        }
        if !force && self.core.settings.confirm_close_multiple && win.strip.len() > 1 {
            win.closing = false;
            let count = win.strip.len();
            win.add_infobar(
                "info",
                "close-multiple-tabs",
                "infobar.confirm_close_multiple",
                json!({ "count": count }),
                vec![InfobarAction {
                    id: "close_anyway".into(),
                    label_key: "infobar.close_anyway".into(),
                    primary: true,
                }],
            );
            return;
        }
        if last {
            // `begin_exit` also forgets what was downloaded in private
            // windows: this one may well be the only private one.
            self.begin_exit(0);
            return;
        }
        let Some(win) = self.windows.get_mut(&id) else {
            return;
        };
        // What it was still downloading ("Close anyway") is cancelled and
        // recorded as interrupted before its views go.
        win.abandon_downloads(&mut self.core);
        let was_private = win.private;
        self.extension_windows.close_owned_by(id);
        self.windows.remove(&id);
        self.focus_order.retain(|other| *other != id);
        if self.torn_off == Some(id) {
            self.torn_off = None;
        }
        if self.in_tray == Some(id) {
            self.in_tray = None;
        }
        if self
            .page_focus_pending
            .is_some_and(|(pending, _, _)| pending == id)
        {
            self.page_focus_pending = None;
        }
        if was_private && !self.windows.values().any(|win| win.private) {
            // The last private window is gone: so is the record of what was
            // downloaded in private windows (the files stay). Its own
            // transfers were just ended above, so none is left running.
            self.core.db.execute("forget private downloads", |conn| {
                downloads::forget_private(conn, false).map(|_| ())
            });
            self.core
                .queue(AppAction::DownloadsChanged { private: true });
        }
        self.save_session(false);
    }

    /// Shows or removes the tray icon as "Keep running in the tray" says,
    /// in the browser's language. Turned off while a window waits in the
    /// tray, that window comes back: nothing else would reach it.
    /// Writes the taskbar's tasks (`jump_list`) when the browser starts and
    /// when its language changes. Not in the self-test: its profile is a
    /// folder of the moment, which the tasks would name. Not from another
    /// profile than the default one either: every profile runs the same
    /// program, whose one list of tasks is Windows' - the tasks open their
    /// windows in the default profile, whichever profile was started last.
    fn sync_jump_list(&mut self) {
        let other_profile = self
            .core
            .args
            .profile
            .as_deref()
            .is_some_and(|profile| profile != crate::profiles::DEFAULT_PROFILE_ID);
        if self.self_test.is_some()
            || self.core.args.self_test.is_some()
            || self.core.args.cef_recovery_probe
            || other_profile
            || self.jump_list_language.as_deref() == Some(self.core.language.as_str())
        {
            return;
        }
        self.jump_list_language = Some(self.core.language.clone());
        jump_list::write(
            &self.core.language,
            None,
            self.core.args.user_data_dir.as_deref(),
        );
    }

    fn sync_tray(&mut self) {
        let wanted = self.core.settings.minimize_to_tray
            && self.exit_code.is_none()
            // The self-test drives windows itself and leaves no icon behind.
            && self.self_test.is_none()
            && !self.core.args.cef_recovery_probe;
        let labels = tray::labels(&self.core.language);
        match (&self.tray, wanted) {
            (Some(tray), true) => tray.set_labels(labels),
            (None, true) => {
                let events = self.core.events.clone();
                self.tray = tray::Tray::create("Velocity", labels, move |command| {
                    let _ = events.send_event(UserEvent::Tray(command));
                });
            }
            (Some(_), false) => {
                self.tray = None;
                self.restore_from_tray();
            }
            (None, false) => {}
        }
    }

    /// Brings back the window waiting in the tray, if one is. A window
    /// hidden after its last tab closed gets a new tab.
    fn restore_from_tray(&mut self) -> bool {
        let Some(id) = self.in_tray.take() else {
            return false;
        };
        let Some(win) = self.windows.get_mut(&id) else {
            return false;
        };
        if win.strip.is_empty() {
            win.open_tab(
                &mut self.core,
                "velocity://newtab",
                InsertAt::End,
                true,
                None,
                DEFAULT_CONTEXT,
            );
        }
        win.window.set_visible(true);
        win.window.set_minimized(false);
        win.set_in_tray(false);
        win.window.set_focus();
        win.mark_dirty();
        self.core.redraw_wanted = true;
        self.touch_focus(id);
        true
    }

    /// A click on the tray icon (or "Open" in its menu): the hidden window
    /// comes back, or else the window in use comes to the front.
    fn show_from_tray(&mut self) {
        if self.exit_code.is_some() || self.restore_from_tray() {
            return;
        }
        match self
            .current_window_id()
            .and_then(|id| self.windows.get(&id))
        {
            Some(win) => {
                win.window.set_minimized(false);
                win.window.set_focus();
            }
            None => self.core.queue(AppAction::NewWindow {
                private: false,
                urls: Vec::new(),
            }),
        }
    }

    /// The whole history was cleared in the database. What the running
    /// browser still holds of it is dropped as well: the closed tabs of
    /// every window, the previous run's session and the offer to restore it,
    /// and the icons of sites that are neither open nor bookmarked.
    fn on_history_cleared(&mut self) {
        self.previous_session = None;
        self.pending_closed_tabs.clear();
        // The zoom kept for sites names sites that were visited, as the
        // history did: it goes with it - and so do the sites found to have
        // no HTTPS.
        self.core.site_zoom.clear();
        self.core.site_volume.clear();
        self.core.site_muted.clear();
        self.core.http_only_hosts.clear();
        for win in self.windows.values_mut() {
            win.strip.clear_closed();
            win.broadcast_page_event("history.cleared", &json!({}));
            if win.overlay_kind() == Some("tab_search") {
                win.dismiss_overlay(&mut self.core, "history cleared");
            }
            win.remove_infobars_tagged("restore-session");
            win.mark_dirty();
        }
        // Asked of the database when the clearing queued before it is done:
        // the window does not wait for that meanwhile.
        self.core.db_then(
            |conn| crate::history::bookmarked_hosts(conn),
            move |app, bookmarked| {
                let bookmarked = match bookmarked {
                    Ok(hosts) => hosts,
                    Err(err) => {
                        tracing::warn!(
                            %err,
                            "cannot read bookmarked hosts after clearing history; keeping cached favicons"
                        );
                        return;
                    }
                };
                // Computed now, when the callback actually runs, not
                // captured before the asynchronous query even started: a
                // tab that navigated to a new host in the meantime must
                // keep its favicon, not lose it to a clearing that query
                // was already on its way before that host ever opened.
                let open_hosts: std::collections::HashSet<_> = app
                    .windows
                    .values()
                    .flat_map(|win| win.strip.tabs())
                    .map(|tab| crate::navigation::host_of(&tab.url))
                    .collect();
                app.core.forget_favicons_except(|host| {
                    open_hosts.contains(host) || bookmarked.contains(host)
                });
            },
        );
        self.save_session(false);
    }

    fn session_snapshot(&self, clean_exit: bool) -> Session {
        // Private windows are never written to disk.
        let windows: Vec<_> = self
            .focus_order
            .iter()
            .rev()
            .filter_map(|id| self.windows.get(id))
            .filter(|win| !win.private)
            .map(|win| win.session_snapshot())
            .filter(|window| !window.tabs.is_empty())
            .collect();
        Session {
            version: session::SESSION_VERSION,
            windows,
            saved_at_ms: now_ms(),
            clean_exit,
        }
    }

    pub(super) fn save_session(&mut self, clean_exit: bool) {
        let serial = self.session_save.begin();
        for win in self.windows.values_mut() {
            win.session_dirty = false;
        }
        let snapshot = self.session_snapshot(clean_exit);
        // Merge closed tabs across every normal window (most recently focused
        // first) so switching focus to another window never overwrites another
        // window's closed-tab history. If no normal window has been opened yet
        // (e.g. a `--private` launch), preserve persisted `closed_tabs` rows.
        let mut seen_windows = std::collections::HashSet::new();
        let mut normal_windows = self
            .focus_order
            .iter()
            .rev()
            .chain(self.windows.keys())
            .filter(|id| seen_windows.insert(**id))
            .filter_map(|id| self.windows.get(id))
            .filter(|win| !win.private)
            .peekable();
        let epoch = self.core.history_epoch.clone();
        let save_closed = should_persist_closed_tabs(
            epoch.stale(),
            !self.pending_closed_tabs.is_empty(),
            normal_windows.peek().is_some(),
        );
        let closed: Vec<_> = if save_closed {
            session::merge_closed_tabs(normal_windows.map(|win| win.strip.closed()))
        } else {
            Vec::new()
        };
        let write = move |conn: &mut rusqlite::Connection| {
            // Re-check epoch on the DB worker thread so a concurrent history
            // clear queued ahead of this save cannot have old closed tabs
            // written back.
            if !save_closed || epoch.stale() {
                session::save(conn, "current", &snapshot)
            } else {
                session::save_current_with_closed_tabs(conn, &snapshot, &closed)
            }
        };
        if clean_exit {
            // The event loop is stopping. Drain the final write before close.
            self.core.db.execute("save final session", write);
        } else {
            self.core.db_then(write, move |app, result| {
                app.session_save
                    .finish(serial, result.is_ok(), Instant::now());
                if let Err(error) = result {
                    tracing::error!(%error, "could not save session, will retry latest state");
                }
            });
        }
    }

    /// "Clear on exit" does not run when the browser is killed or crashes.
    /// SQLite cleanup already ran before reading closed tabs. Schedule
    /// cleanup of the engine stores before creating the first tab.
    fn clear_after_unclean_exit(&mut self, unclean: bool) {
        let clear = self.core.settings.clear_on_exit.clone();
        if !unclean {
            return;
        }
        if clear.cookies || clear.cache {
            self.core.pending_exit_clear = Some(crate::webview::host::DataKinds {
                cookies: clear.cookies,
                cache: clear.cache,
                site_storage: clear.cookies,
                ..Default::default()
            });
        }
    }

    /// Orderly shutdown: persist, then leave the event loop.
    fn begin_exit(&mut self, code: i32) {
        self.begin_exit_inner(code, true);
    }

    fn begin_exit_inner(&mut self, code: i32, persist_user_state: bool) {
        if self.exit_code.is_some() {
            return;
        }
        // Mark exiting before tearing down services, databases and windows so
        // any re-entrant event or timer callback sees shutdown in progress.
        self.exit_code = Some(code);
        self.torn_off = None;
        self.page_focus_pending = None;
        #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
        crate::app::supervisor::disarm();
        if persist_user_state {
            for (url, title) in BrowserWindow::flush_all_pending_titles() {
                self.core.db.execute("update history title", move |conn| {
                    crate::history::update_title(conn, &url, &title)
                });
            }
            self.save_session(true);
        }
        // The icon goes with the windows: one left behind would linger in
        // the notification area until the mouse passed over it.
        self.tray = None;
        self.in_tray = None;
        // What follows can take seconds (clearing data, the last writes):
        // the windows go first, so that none stands frozen on the screen.
        for win in self.windows.values() {
            win.window.set_visible(false);
        }
        if persist_user_state {
            // Private windows end with the run, and so does the record of what
            // was downloaded in them (the files stay) - now, not at the next
            // start: the last window closed may well be the only private one.
            if self.windows.values().any(|win| win.private) {
                self.core.db.execute("forget private downloads", |conn| {
                    downloads::forget_private(conn, true).map(|_| ())
                });
            }
            let clear = self.core.settings.clear_on_exit.clone();
            if clear.history || clear.downloads {
                self.core.db.execute("clear on exit", move |conn| {
                    crate::history::clear_on_exit(conn, &clear)
                });
            }
            self.core.before_exit(&self.windows);
        } else {
            self.core.proxy.shutdown();
        }
        // Everything queued is written and the files are closed before the
        // process ends, so nothing is left half-way in a write-ahead log.
        if !self.core.db.close(Duration::from_secs(5)) {
            tracing::error!("profile database did not finish closing within 5s");
        }
        if !self.core.global_db.close(Duration::from_secs(2)) {
            tracing::error!("global database did not finish closing within 2s");
        }
        // Dropping the windows closes their WebViews - and the extensions'
        // bridges and windows theirs: the engine stops only once every page
        // of its has closed, and waited for these in vain.
        self.windows.clear();
        self.extension_windows = extension_windows::ExtensionWindows::default();
    }

    fn restart(&mut self, extra: &[&str]) {
        match self.spawn_restart(extra) {
            Ok(()) => self.begin_exit(0),
            Err(err) => tracing::error!(%err, "cannot relaunch"),
        }
    }

    pub(crate) fn spawn_restart(&self, extra: &[&str]) -> std::io::Result<()> {
        if self.exit_code.is_some() {
            return Err(std::io::Error::other("browser is already closing"));
        }
        let mut args: Vec<String> = extra.iter().map(|arg| arg.to_string()).collect();
        args.extend([
            "--restart-of".to_string(),
            std::process::id().to_string(),
            "--profile".to_string(),
            self.core.profile.id.clone(),
        ]);
        if let Some(dir) = &self.core.args.user_data_dir {
            args.push("--user-data-dir".into());
            args.push(dir.to_string_lossy().into_owned());
        }
        if self.core.args.native_frame {
            args.push("--native-frame".into());
        }
        if self.core.extension_state().restart_needed {
            args.push("--allow-extensions".into());
        }
        // The instance lock is released when this process exits; the new
        // process waits for that before it starts.
        platform::spawn_self(&args)
    }

    /// Runs after each batch of events.
    /// Deferred work: queued actions, timers, the self-test.
    ///
    /// Runs after ordinary events (`NewEvents`, window and user events), and
    /// deliberately *not* in `MainEventsCleared`: on Windows that event is
    /// delivered from inside a `WM_PAINT` handler of the windowing library,
    /// and a WebView created there never finishes initializing (verified on
    /// Windows with `--diagnose`; see docs/ARCHITECTURE.md). Anything that
    /// may create or destroy a WebView belongs here.
    fn pump(&mut self, target: &EventLoopWindowTarget<UserEvent>) {
        if self.exit_code.is_some() {
            return;
        }
        watchdog::note_static("queued actions");
        self.process_actions(target);
        watchdog::note_static("windows after the actions");
        self.refocus_after_extension_window();
        #[cfg(all(windows, feature = "cef-engine"))]
        self.open_stray_urls();
        self.follow_torn_off_tab();
        watchdog::note_static("the list of windows");
        self.list_windows();
        let now = Instant::now();
        for (window, tab) in BrowserWindow::take_due_aborts(now) {
            if let Some(win) = self.windows.get_mut(&window) {
                win.resolve_aborted_navigation(&mut self.core, tab);
            }
        }
        let due_titles = BrowserWindow::take_due_titles(now);
        if !due_titles.is_empty() {
            for win in self.windows.values_mut().filter(|win| !win.private) {
                win.session_dirty = true;
            }
            for (url, title) in due_titles {
                self.core.db.execute("update history title", move |conn| {
                    crate::history::update_title(conn, &url, &title)
                });
            }
        }

        let toolbar_waited_for = self.warmup_stage == 0
            && now < self.warmup_latest
            && !self.windows.values().any(BrowserWindow::chrome_ready);
        if toolbar_waited_for && self.warmup_due.is_some_and(|due| now >= due) {
            self.warmup_due = Some(now + Duration::from_millis(50));
        } else if self.warmup_due.map(|due| now >= due).unwrap_or(false) {
            self.warmup_due = None;
            watchdog::note_static("warming up");
            if self.warmup_stage == 0 {
                self.core.metrics.mark("warmup_started");
                // Only the foreground window may need a popup soon. Others
                // create theirs on demand through open_overlay.
                if let Some(id) = self.idle_window() {
                    if let Some(win) = self.windows.get_mut(&id) {
                        win.ensure_overlay(&mut self.core);
                    }
                }
                // The rest in a turn of its own: making a popup's view waits
                // for the engine, and the two together made a long stall.
                self.warmup_stage = 1;
                self.warmup_due = Some(Instant::now() + Duration::from_millis(100));
            } else {
                // The site icons first: the database does its work in order, and
                // the bookmarks bar takes its icons from them.
                self.core.load_startup_caches();
                self.refresh_bookmarks();
                // VPN subscriptions bring their current keys at every start.
                self.refresh_due_subscriptions(true);
                self.core.metrics.mark("warmup_done");
                // Once per run, quietly ask whether a newer version was published.
                if self.core.settings.update_notifications_enabled
                    && !self.core.update_checked
                    && !self.core.args.cef_recovery_probe
                {
                    crate::update::commands::begin_check(&mut self.core, None);
                }
                // After a run that did not end as it should, an error report is
                // offered - not during the self-test either.
                if self.previous_run_unclean
                    && self.core.settings.crash_reports_ask
                    && self.core.args.self_test.is_none()
                    && !self.core.args.cef_recovery_probe
                {
                    self.offer_crash_report();
                }
                // And whether Velocity is the default browser - not during the
                // self-test, whose windows a bar of this kind would change.
                if self.core.settings.default_browser_prompt
                    && crate::app::default_browser::supported()
                    && self.core.args.self_test.is_none()
                    && !self.core.args.cef_recovery_probe
                {
                    let events = self.core.events.clone();
                    platform::ask_default_browser(move |is_default| {
                        if is_default == Some(false) {
                            let _ =
                                events.send_event(UserEvent::Task(Box::new(|app: &mut App| {
                                    app.offer_default_browser()
                                })));
                        }
                    });
                }
            }
        }

        watchdog::note_static("focus, hiding and redrawing views");
        if std::mem::take(&mut self.core.focus_pending) && self.focus_due.is_none() {
            self.focus_due = Some(now + FOCUS_SHOWN_DELAY);
        }
        if self.focus_due.is_some_and(|due| now >= due) {
            self.focus_due = None;
            for win in self.windows.values() {
                win.focus_shown_tab();
            }
        }
        if std::mem::take(&mut self.core.views_to_hide) {
            // Each switch pushes the moment back, so switching quickly back
            // and forth does not hide and show views for nothing.
            self.hide_due = Some(now + HIDE_COVERED_DELAY);
        }
        if self.hide_due.is_some_and(|due| now >= due) {
            self.hide_due = None;
            for win in self.windows.values_mut() {
                win.hide_covered_views();
            }
        }

        if std::mem::take(&mut self.core.redraw_wanted) {
            self.redraw_due = Some(now + REDRAW_DELAY);
        }
        if self.redraw_due.is_some_and(|due| now >= due) {
            self.redraw_due = None;
            for win in self.windows.values() {
                win.redraw();
            }
        }

        watchdog::note_static("the content filter");
        if std::mem::take(&mut self.core.filter_work) && self.filters_due.is_none() {
            self.filters_due = Some(now + FILTER_TURN_GAP);
        }
        if self.filters_due.is_some_and(|due| now >= due) {
            self.filters_due = None;
            let mut budget = FILTER_CALLS_PER_TURN;
            let mut more = false;
            for win in self.windows.values() {
                let (used, left) = win.pump_filters(budget);
                budget = budget.saturating_sub(used);
                more |= left;
            }
            if more {
                self.filters_due = Some(Instant::now() + FILTER_TURN_GAP);
            }
        }

        // Imported cookies, a portion at a time with the window's own work in
        // between.
        if self
            .core
            .cookie_job
            .as_ref()
            .is_some_and(|job| now >= job.due())
        {
            if let Some(job) = self.core.cookie_job.take() {
                crate::migration::commands::continue_cookies(self, job);
            }
        }

        let wanted = std::mem::take(&mut self.core.spare_wanted);
        let mut spare = self.spare;
        let ready = spare.take_turn(now, wanted, || self.idle_window().is_some());
        self.spare = spare;
        if ready {
            watchdog::note_static("making a spare view");
            self.prepare_spare_view();
        }

        if !self.windows.values().any(|win| win.shows_translation()) {
            self.translate_follow_due = None;
        } else if self.translate_follow_due.is_none() {
            self.translate_follow_due = Some(now + TRANSLATE_FOLLOW_GAP);
        } else if self.translate_follow_due.is_some_and(|due| now >= due) {
            self.translate_follow_due = Some(now + TRANSLATE_FOLLOW_GAP);
            for win in self.windows.values_mut() {
                win.follow_translation(&mut self.core);
            }
        }

        self.extension_windows.expire_clicks(now);
        if now >= self.next_memory_check {
            watchdog::note_static("looking at the memory");
            let short = self.relieve_memory();
            if short {
                // Memory relief has a stricter, process-wide unload limit.
                self.tab_work.cancel();
            }
            self.next_memory_check = now
                + if short {
                    MEMORY_SHORT_CHECK_INTERVAL
                } else {
                    MEMORY_CHECK_INTERVAL
                };
        }
        if now >= self.next_housekeeping {
            self.next_housekeeping = now + HOUSEKEEPING_INTERVAL;
            watchdog::note_static("housekeeping of tabs");
            self.housekeeping(now);
            self.core.tick();
        }
        if self.tab_work.deadline().is_some_and(|due| due <= now) {
            self.apply_tab_timers(now);
        }
        if now >= self.next_subscription_check {
            self.next_subscription_check = now + subscriptions::CHECK_EVERY;
            watchdog::note_static("checking the subscriptions");
            self.refresh_due_subscriptions(false);
        }

        let mut dirty = false;
        for win in self.windows.values_mut() {
            dirty |= !win.private && win.session_dirty;
            if win.extension_popup_due().is_some_and(|due| due <= now) {
                watchdog::note_static("extension popups");
                win.extension_popup_tick(&self.core, now);
            }
        }
        if self.session_save.ready(now, dirty) {
            watchdog::note_static("saving the session");
            self.save_session(false);
        }

        #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
        {
            if self.exit_code.is_none()
                && crate::app::supervisor::needs_ready()
                && self.recovery_save.can_start_now(now)
                && self.windows.values().any(BrowserWindow::chrome_ready)
            {
                // Checkpoint and profile I/O share the FIFO database worker
                // with normal saves. Never wait for SQLite on the UI thread.
                let serial = self.recovery_save.begin();
                let snapshot = self.session_snapshot(false);
                let profile = self.core.profile.id.clone();
                self.core.db_then(
                    move |conn| {
                        session::save(conn, "current", &snapshot)?;
                        crate::app::supervisor::identify_profile(&profile)?;
                        Ok(())
                    },
                    move |app, result| {
                        if app.exit_code.is_some() {
                            return;
                        }
                        let ready = result.and_then(|()| {
                            crate::app::supervisor::mark_ready().map_err(Into::into)
                        });
                        app.recovery_save.finish(serial, ready.is_ok(), Instant::now());
                        if let Err(error) = ready {
                            tracing::warn!(%error, "could not mark the browser ready for crash recovery");
                        } else if crate::app::supervisor::restored() {
                            for win in app.windows.values_mut() {
                                win.add_infobar(
                                    "info",
                                    crate::browser::window::recovery::RESTARTED_TAG,
                                    "infobar.engine_restarted",
                                    json!({}),
                                    vec![],
                                );
                            }
                        }
                    },
                );
            }
            if let Some(mut probe) = self.recovery_probe.take() {
                probe.poll(self);
                self.recovery_probe = Some(probe);
            }
        }

        if let Some(mut test) = self.self_test.take() {
            let code = test.poll(self);
            self.self_test = Some(test);
            if let Some(code) = code {
                self.begin_exit(code);
            }
        }

        self.process_actions(target);
    }

    fn idle_window(&self) -> Option<WindowId> {
        if self.in_tray.is_some() || self.exit_code.is_some() || self.core.memory_short {
            return None;
        }
        let id = self.current_window_id()?;
        let win = self.windows.get(&id)?;
        (!win.closing && win.chrome_ready() && !win.strip.active().is_some_and(|tab| tab.loading))
            .then_some(id)
    }

    /// Keeps one spare WebView: in the window in use. Other windows give
    /// theirs up, so the cost is one idle view for the whole application.
    fn prepare_spare_view(&mut self) {
        let current = self.current_window_id();
        for (id, win) in self.windows.iter_mut() {
            if Some(*id) == current {
                win.prepare_spare_view(&mut self.core);
            } else {
                win.drop_spare_view();
            }
        }
    }

    /// Spare views carry the settings they were created with: when those
    /// change, they are replaced.
    fn renew_spare_views(&mut self) {
        for win in self.windows.values_mut() {
            win.drop_spare_view();
        }
        self.core.spare_wanted = true;
    }

    /// Pushes pending state to the UI of every window. Cheap, and safe in
    /// any context: it only evaluates scripts.
    fn flush_windows(&mut self) {
        for win in self.windows.values_mut() {
            win.flush(&self.core);
        }
    }

    fn control_flow(&self) -> ControlFlow {
        if let Some(code) = self.exit_code {
            return ControlFlow::ExitWithCode(code);
        }
        let mut next = self.next_housekeeping.min(self.next_memory_check);
        let test_due = self
            .self_test
            .as_ref()
            .filter(|test| !test.is_finished())
            .map(|_| Instant::now() + selftest::POLL_INTERVAL);
        for win in self.windows.values() {
            if let Some(due) = win.extension_popup_due() {
                next = next.min(due);
            }
            if let Some(due) = win.flush_due(&self.core) {
                next = next.min(due);
            }
        }
        for due in [
            self.tab_work.deadline(),
            self.extension_windows.click_due,
            self.session_save.deadline(),
            #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
            self.recovery_save
                .deadline()
                .filter(|_| self.windows.values().any(BrowserWindow::chrome_ready)),
            self.warmup_due,
            self.spare.deadline(),
            self.filters_due,
            self.translate_follow_due,
            self.hide_due,
            self.redraw_due,
            self.focus_due,
            self.page_focus_due(),
            BrowserWindow::next_abort_deadline(),
            BrowserWindow::next_title_flush_deadline(),
            self.core.next_deadline(),
            test_due,
        ]
        .into_iter()
        .flatten()
        {
            next = next.min(due);
        }
        ControlFlow::WaitUntil(next)
    }
}

/// The settings the spare view depends on: whether there is to be one at all,
/// and those it is made with (see `Core::content_settings`).
const SPARE_SETTINGS: &[&str] = &[
    "preload_new_tab",
    "theme",
    "download_dir",
    "tracking_prevention",
    "adblock_enabled",
    "password_autosave",
    "general_autofill",
    "password_autofill",
    "password_offer_save",
    "password_suggest",
    "block_notification_requests",
    "devtools_enabled",
    "file_urls_enabled",
];

/// Is the spare view to be made again (or let go of) after a change of
/// `keys`? Only for the settings it depends on: making it again for others
/// is a view made for nothing, and the window waits while one is made.
fn is_appearance_setting(key: &str) -> bool {
    matches!(
        key,
        "theme"
            | "accent"
            | "density"
            | "language"
            | "ui_animations"
            | "floating_tabs"
            | "translucent_surfaces"
            | "tab_animations"
            | "popup_animations"
            | "page_animations"
            | "ui_font_size"
            | "corner_style"
            | "tinted_chrome"
            | "tab_close_buttons"
            | "thin_scrollbars"
            | "menu_icons"
            | "newtab_background"
            | "newtab_clock"
    )
}

fn spare_view_follows(keys: &[String]) -> bool {
    keys.iter()
        .any(|key| SPARE_SETTINGS.contains(&key.as_str()))
}

fn resolve_profile(global: &Db, requested: Option<String>) -> Result<Profile, String> {
    global
        .call(move |conn| {
            let profile = match requested {
                Some(id) => profiles::ensure_default(conn)
                    .map_err(|e| crate::storage::Error::Invalid(e.to_string()))?
                    .into_iter()
                    .find(|p| p.id == id)
                    .ok_or_else(|| {
                        crate::storage::Error::Invalid(format!("profile '{id}' does not exist"))
                    })?,
                // last_used already ensures and reads the profile registry.
                None => profiles::last_used(conn)
                    .map_err(|e| crate::storage::Error::Invalid(e.to_string()))?,
            };
            profiles::touch(conn, &profile.id)
                .map_err(|e| crate::storage::Error::Invalid(e.to_string()))?;
            Ok(profile)
        })
        .map_err(|err| err.to_string())
}

fn fatal(message: &str) -> i32 {
    tracing::error!("{message}");
    platform::message_box(crate::PRODUCT_NAME, message, false);
    1
}

/// Runs the browser. Returns only when start-up fails or another instance
/// took over; otherwise the event loop ends the process.
pub fn run(args: Args, metrics: Metrics) -> i32 {
    if args.diagnose {
        return diagnose::run(&args);
    }
    let paths = match AppPaths::resolve(args.user_data_dir.as_deref()) {
        Ok(paths) => paths,
        Err(err) => return fatal(&format!("Cannot determine the data folder: {err}")),
    };
    if args.self_test.is_some() && args.user_data_dir.is_none() {
        eprintln!("--self-test requires --user-data-dir (it must not run on a real profile)");
        return 2;
    }
    if args.cef_recovery_probe
        && !args.user_data_dir.as_deref().is_some_and(|root| {
            root.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("selftest-cef-recovery-"))
        })
    {
        eprintln!("--cef-recovery-probe requires a dedicated selftest-cef-recovery-* data folder");
        return 2;
    }
    let level = args
        .log_level
        .clone()
        .or_else(|| std::env::var("VELOCITY_LOG").ok())
        .and_then(|value| logging::parse_level(&value))
        .unwrap_or(tracing::Level::INFO);
    let log_to_stderr = cfg!(debug_assertions)
        || args.self_test.is_some()
        || std::env::var_os("VELOCITY_LOG").is_some();
    logging::init(Some(&paths.logs_dir()), level, log_to_stderr);
    tracing::info!(version = crate::VERSION, "starting");
    if let Some(report) = args.self_test.clone() {
        // The scenario has its own per-step timeouts, but they only run
        // while the event loop does. This covers everything else - above
        // all a web engine that never finishes starting.
        let marks = metrics.clone();
        watchdog::arm(selftest::WATCHDOG_LIMIT, move |stage, running| {
            selftest::write_stuck_report(&report, stage, running, &marks);
            std::process::exit(4);
        });
    }

    if let Some(pid) = args.restart_of {
        // A busy profile can need more than ten seconds to flush CEF and
        // release its lock. Do not forward the restart to the exiting process.
        platform::wait_for_process_exit(pid, Duration::from_secs(60));
    }
    // What an update by changed files left behind: recover any interrupted
    // swap immediately before loading the browser, then remove old files once
    // nothing uses them any more.
    if let Some(dir) = std::env::current_exe()
        .ok()
        .and_then(|exe| exe.parent().map(std::path::Path::to_path_buf))
    {
        if crate::update::delta::recover_interrupted(&dir) {
            tracing::warn!(
                dir = %dir.display(),
                "rolled back an interrupted delta update at startup"
            );
        }
        let _ = std::thread::Builder::new()
            .name("velocity-update-cleanup".into())
            .spawn(move || {
                std::thread::sleep(Duration::from_secs(30));
                crate::update::delta::cleanup(&dir);
            });
    }

    let global_db = match Db::open(&paths.global_db(), &GLOBAL_SCHEMA) {
        Ok(db) => db,
        Err(err) => return fatal(&format!("Cannot open the browser database: {err}")),
    };
    let profile = match resolve_profile(&global_db, args.profile.clone()) {
        Ok(profile) => profile,
        Err(err) => return fatal(&format!("Cannot open the profile: {err}")),
    };
    let Some(profile_paths) = paths.profile(&profile.id) else {
        return fatal("The profile has an invalid identifier.");
    };

    let event_loop = EventLoopBuilder::<UserEvent>::with_user_event().build();
    let proxy = event_loop.create_proxy();

    let instance = {
        let instance_proxy = proxy.clone();
        match instance::acquire(&profile_paths, move |request| {
            let _ = instance_proxy.send_event(UserEvent::Instance(request));
        }) {
            Ok(Acquired::Primary(guard)) => guard,
            Ok(Acquired::AlreadyRunning) => {
                let request = InstanceRequest {
                    urls: args.urls.clone(),
                    new_window: args.new_window,
                    private: args.private,
                };
                return match instance::forward(&profile_paths, &request) {
                    Ok(()) => 0,
                    Err(err) => fatal(&format!(
                        "Velocity is already running with this profile but did not respond ({err})."
                    )),
                };
            }
            Err(err) => return fatal(&format!("Cannot lock the profile: {err}")),
        }
    };

    #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
    if let Err(error) = crate::app::supervisor::identify_profile(&profile.id) {
        return fatal(&format!(
            "Cannot identify the profile for crash recovery: {error}"
        ));
    }
    let (db, db_recovered) = match Db::open_with_recovery(&profile_paths.db(), &PROFILE_SCHEMA) {
        Ok((db, Some(backup))) => {
            tracing::error!(
                backup = %backup.display(),
                "profile database was corrupted and quarantined; started with a fresh database"
            );
            (db, true)
        }
        Ok((db, None)) => (db, false),
        Err(err) => return fatal(&format!("Cannot open the profile database: {err}")),
    };
    // A copy of another browser's database that an import did not get to
    // remove (a crash, the power) does not stay.
    crate::migration::remove_leftover_copies(profile_paths.dir());
    let extensions_root = crate::extensions::store::root_of(profile_paths.dir());
    let startup = db.call(move |conn| {
        let mut settings = Settings::load(conn)?;
        // "Connect at start" off: this run starts without the proxy or VPN.
        if settings.start_disconnected_if_asked() {
            settings
                .save_key(conn, "proxy_mode")
                .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?;
        }
        let last_session = if crate::app::supervisor::supervised() {
            session::begin_supervised_run(conn, crate::app::supervisor::restored())?
        } else {
            session::rotate_at_startup(conn)?
        };
        downloads::mark_stale_interrupted(conn)?;
        // Private windows do not outlive a run; neither does the record of
        // what was downloaded in them (the files stay).
        downloads::forget_private(conn, true)?;
        let pending = should_clear_after_unclean_exit(
            last_session.as_ref().is_some_and(|s| !s.clean_exit),
            crate::app::supervisor::restored(),
        );
        let closed = session::startup_closed_tabs(conn, &settings.clear_on_exit, pending)?;
        // Extensions installed before Velocity gave extensions windows of
        // their own get them now, once (each in a copy of its own).
        match crate::extensions::store::equip_installed(conn, &extensions_root) {
            Ok(moved) if !moved.is_empty() => {
                tracing::info!(
                    extensions = moved.len(),
                    "installed extensions were given windows of their own"
                );
            }
            Ok(_) => {}
            Err(err) => {
                tracing::warn!(%err, "installed extensions could not be given windows of their own")
            }
        }
        let extensions = crate::extensions::store::installed_and_wanted(conn, &extensions_root)?;
        let last_download = downloads::max_id(conn)?;
        let services_data = services::load_startup_services(conn);
        Ok((
            settings,
            last_session,
            closed,
            extensions,
            last_download,
            services_data,
        ))
    });
    let (settings, last_session, closed_tabs, extensions, last_download, services_data) =
        match startup {
            Ok(values) => values,
            Err(err) => return fatal(&format!("Cannot read the profile: {err}")),
        };
    metrics.mark("storage_ready");

    let mut core = Core::new(
        proxy,
        args,
        paths,
        profile,
        profile_paths,
        db,
        global_db,
        settings,
        metrics,
    );
    // Decided once: the engine cannot be told later. Without an extension
    // that should run, the engine does not accept or load any.
    let (installed, wanted) = extensions;
    core.extensions_allowed =
        wanted.iter().any(|extension| extension.enabled) || core.args.allow_extensions;
    core.extensions_wanted = wanted;
    core.extensions_installed = installed;
    core.last_download_id = last_download;
    core.start_services_with(Some(services_data));
    core.metrics.mark("services_ready");
    core.sweep_proxy_stores();
    let mut app = App::new(core, instance, last_session);
    let wake = app.core.events.clone();
    app.waker = Some(waker::Waker::start(move || {
        let _ = wake.send_event(UserEvent::Wake);
    }));
    #[cfg(feature = "cef-engine")]
    let engine_waker = {
        let wake = app.core.events.clone();
        waker::Waker::start(move || {
            let _ = wake.send_event(UserEvent::EnginePump);
        })
    };
    #[cfg(feature = "cef-engine")]
    if let Err(err) = start_engine(&mut app.core) {
        return fatal(&format!("The web engine could not start: {err}"));
    }
    app.open_startup_windows(&event_loop);
    if let Some(win) = app
        .current_window_id()
        .and_then(|id| app.windows.get_mut(&id))
        .filter(|win| !win.private)
    {
        for tab in closed_tabs {
            win.strip.push_closed(tab);
        }
    } else if !closed_tabs.is_empty() {
        // Launched with `--private` (or no normal window yet): hold onto
        // closed tabs until a normal window opens instead of dropping them.
        app.pending_closed_tabs = closed_tabs;
    }
    app.db_recovered = db_recovered;
    app.offer_db_recovered();
    app.core.metrics.mark("startup_windows_open");
    if let Some(report) = app.core.args.self_test.clone() {
        match selftest::SelfTest::new(&app, report) {
            Ok(test) => {
                app.core.engine_net_log_dir = Some(test.net_log_dir().to_path_buf());
                app.self_test = Some(test)
            }
            Err(err) => return fatal(&format!("Cannot start the self-test: {err}")),
        }
    }
    #[cfg(all(windows, target_arch = "x86_64", feature = "cef-engine"))]
    if app.core.args.cef_recovery_probe {
        app.recovery_probe = Some(recovery_probe::Probe::new());
    }
    app.sync_tray();
    app.sync_jump_list();

    app.core.metrics.mark("event_loop_start");
    watchdog::stage("event_loop");
    watchdog::watch_stalls(Duration::from_secs(2));
    // Track whether the current turn touched shell/window state so CEF-only
    // message-pump wakeups do not sweep housekeeping, filters, window lists,
    // and toolbar flushes thousands of times per second while at rest.
    let mut flush_needed = false;
    event_loop.run(move |event, target, control_flow| {
        watchdog::busy();
        let mut pump_cef = false;
        match event {
            Event::NewEvents(cause) => {
                let next_due = match app.control_flow() {
                    ControlFlow::WaitUntil(due) => Some(due),
                    _ => None,
                };
                if should_pump_shell(&cause, next_due, Instant::now()) {
                    watchdog::note_static("housekeeping");
                    app.pump(target);
                    flush_needed = true;
                    pump_cef = true;
                }
            }
            Event::WindowEvent {
                window_id, event, ..
            } => {
                if app.on_window_event(window_id, event) {
                    watchdog::note_static("a window event");
                    app.pump(target);
                    flush_needed = true;
                    pump_cef = true;
                }
            }
            #[cfg(feature = "cef-engine")]
            Event::UserEvent(UserEvent::EnginePump) => {
                engine_waker.fired();
                pump_cef = true;
            }
            #[cfg(feature = "cef-engine")]
            Event::UserEvent(event @ UserEvent::Engine(_)) => {
                // This notification only schedules CEF work. The shell's
                // timers are serviced on NewEvents (when due), and events CEF
                // emits while pumping still go through their normal handlers.
                app.on_user_event(event);
                pump_cef = true;
            }
            Event::UserEvent(event) => {
                watchdog::note_static("an event of a page or of the browser");
                app.on_user_event(event);
                app.pump(target);
                flush_needed = true;
                pump_cef = true;
            }
            Event::MainEventsCleared => {
                if std::mem::take(&mut flush_needed) {
                    watchdog::note_static("sending the toolbar its state");
                    app.flush_windows();
                }
            }
            Event::LoopDestroyed => {
                // Not asked for by the browser: Windows ends the session
                // (shut down, restart, sign out) or Restart Manager closes
                // the browser for an update. The windowing library reports
                // `WM_ENDSESSION` so and ends the process as soon as this
                // returns. The browser closes in order first, as on any
                // exit: the session is saved as ended cleanly - the next
                // start then neither offers an error report nor treats the
                // run as a crash - and whatever is queued for the databases
                // is written. (A panic ends the process at once: it never
                // gets here.)
                if app.exit_code.is_none() {
                    tracing::info!("the Windows session is ending: the browser closes in order");
                    app.begin_exit(0);
                }
                tracing::info!("exiting");
                // CEF last, its pages gone with the windows.
                #[cfg(feature = "cef-engine")]
                if !crate::webview::cef::stop() {
                    std::process::exit(1);
                }
            }
            _ => {}
        }
        watchdog::idle();
        *control_flow = app.control_flow();
        // Arm the shell waker ONLY for the shell's own deadlines. CEF already
        // schedules its own `UserEvent::Engine(_)` wakeups via its pump timer;
        // arming `waker` with `engine_due` fired redundant `UserEvent::Wake`
        // sweeps ~36 times/sec while browsing/at rest.
        if let (ControlFlow::WaitUntil(deadline), Some(waker)) = (*control_flow, &app.waker) {
            waker.arm(deadline);
        }
        // CEF's work, on this thread, and when it wants to be back. Watched
        // as the browser's own work is: a turn of the engine's that keeps
        // the thread busy is a stall the user sees all the same.
        #[cfg(feature = "cef-engine")]
        if pump_cef && app.exit_code.is_none() {
            watchdog::busy();
            watchdog::note_static("the engine's work");
            let engine_due = crate::webview::cef::pump();
            watchdog::idle();
            watchdog::tally_turn(|| {
                let (requested, fallback) = crate::webview::cef::pump_counts();
                format!("the engine's turns so far: {requested} asked for, {fallback} fallback")
            });
            if let Some(engine_due) = engine_due {
                engine_waker.arm(engine_due);
                if let ControlFlow::WaitUntil(due) = *control_flow {
                    *control_flow = ControlFlow::WaitUntil(due.min(engine_due));
                } else if matches!(*control_flow, ControlFlow::Wait) {
                    *control_flow = ControlFlow::WaitUntil(engine_due);
                }
            }
        }
    })
}

/// Starts CEF in front of the default context's network, as WebView2's
/// environments are started (`webview::args`).
#[cfg(feature = "cef-engine")]
fn start_engine(core: &mut Core) -> Result<(), String> {
    // CEF has one proxy for all its pages. With the gateway in front of the
    // profile, that is the gateway's front door, which sends each page's
    // connections to the gateway of its network context (`proxy::front`).
    use crate::webview::args::NetworkMode;
    let default_route = match core.default_network.clone() {
        // Browsing directly, the gateway goes in front all the same (it
        // goes direct for the profile): tabs bound to a proxy have no other
        // way to their proxy, CEF's one proxy being the front door.
        NetworkMode::Direct => match core.proxy.context_network(crate::tabs::DEFAULT_CONTEXT) {
            NetworkMode::Gateway { port } => NetworkMode::Gateway { port },
            _ => NetworkMode::Direct,
        },
        other => other,
    };
    // CEF has one proxy for all its pages: with a gateway in front of the
    // profile, that is the gateway's front door, which sends each page's
    // connections to the gateway of its network context (`proxy::front`).
    let network = match default_route {
        NetworkMode::Gateway { port } => match core.proxy.start_front() {
            Some(front) => {
                crate::proxy::front::route(crate::tabs::DEFAULT_CONTEXT, port);
                NetworkMode::Gateway { port: front }
            }
            // Not startable: the gateway itself, as WebView2 has it; tabs
            // bound to a proxy are then refused the network (`host_cef`).
            None => NetworkMode::Gateway { port },
        },
        other => other,
    };
    let config = crate::webview::args::default_context_config(&core.settings, network);
    let mut switches = crate::webview::args::build_browser_args(&config)
        .map(|args| crate::webview::args::split_browser_args(&args))
        .map_err(|err| err.to_string())?;
    crate::webview::args::guard_cef_gateway_dns(&config, &mut switches);
    if core.args.self_test.is_some() {
        let dir = core.paths.root().join("selftest-netlog");
        std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
        let file = crate::webview::net_log::file_for(&dir, "cef");
        switches.push(format!("--log-net-log={}", file.display()));
    }
    let events = std::sync::Mutex::new(core.events.clone());
    let wake: crate::webview::cef::Wake = std::sync::Arc::new(move |delay| {
        if let Ok(events) = events.lock() {
            let _ = events.send_event(UserEvent::Engine(delay));
        }
    });
    let settings = crate::webview::cef::RuntimeSettings {
        data_dir: core.profile_paths.dir().join("engine"),
        // CEF's own pages and Accept-Language: the system's when "auto".
        locale: match core.settings.language.as_str() {
            "auto" => String::new(),
            language => language.to_string(),
        },
        switches,
    };
    core.metrics.mark("cef_runtime_start");
    crate::webview::cef::start(&settings, wake).map_err(|err| err.to_string())?;
    core.metrics.mark("cef_runtime_ready");
    Ok(())
}

/// Whether the main mouse button is down, and where the pointer is
/// (physical pixels of the screen).
#[cfg(windows)]
pub(crate) fn pointer_state() -> Option<(bool, (i32, i32))> {
    use windows::Win32::{
        Foundation::POINT,
        UI::{
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_RBUTTON},
            WindowsAndMessaging::{GetCursorPos, GetSystemMetrics, SM_SWAPBUTTON},
        },
    };
    let mut point = POINT::default();
    // SAFETY: plain queries of the pointer's state.
    unsafe {
        GetCursorPos(&mut point).ok()?;
        // The state is of the physical buttons: with them swapped (a
        // left-handed mouse), the main one is the right.
        let main = if GetSystemMetrics(SM_SWAPBUTTON) != 0 {
            VK_RBUTTON
        } else {
            VK_LBUTTON
        };
        let down = GetAsyncKeyState(i32::from(main.0)) as u16 & 0x8000 != 0;
        Some((down, (point.x, point.y)))
    }
}

#[cfg(not(windows))]
pub(crate) fn pointer_state() -> Option<(bool, (i32, i32))> {
    None
}

fn should_clear_after_unclean_exit(unclean: bool, supervisor_restored: bool) -> bool {
    unclean && !supervisor_restored
}

fn should_offer_db_recovered(recovered: bool, cef_recovery_probe: bool) -> bool {
    recovered && !cef_recovery_probe
}

fn should_persist_closed_tabs(
    epoch_stale: bool,
    has_pending_closed_tabs: bool,
    has_normal_window: bool,
) -> bool {
    !epoch_stale && !has_pending_closed_tabs && has_normal_window
}

/// Whether `Event::NewEvents` should run full shell housekeeping (`App::pump`).
/// `WaitCancelled` fires for every `UserEvent::Engine(_)` wakeup, so we skip
/// shell sweeps unless a shell deadline has actually arrived.
fn should_pump_on_wait_cancelled(next_deadline: Option<Instant>, now: Instant) -> bool {
    next_deadline.is_some_and(|due| now >= due)
}

fn should_pump_shell(cause: &StartCause, next_deadline: Option<Instant>, now: Instant) -> bool {
    match cause {
        StartCause::Init | StartCause::Poll | StartCause::ResumeTimeReached { .. } => true,
        StartCause::WaitCancelled { .. } => should_pump_on_wait_cancelled(next_deadline, now),
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::{
        should_clear_after_unclean_exit, should_offer_db_recovered, should_persist_closed_tabs,
        should_pump_on_wait_cancelled, should_pump_shell, spare_view_follows, Duration, Instant,
        StartCause, SPARE_SETTINGS,
    };

    fn follows(key: &str) -> bool {
        spare_view_follows(&[key.to_string()])
    }

    #[test]
    fn turning_the_spare_view_on_or_off_takes_effect_at_once() {
        // Off: the idle view goes. On: one is made, also when no tab has
        // used one yet and the window in use stays the same.
        assert!(follows("preload_new_tab"));
    }

    #[test]
    fn the_spare_view_is_made_again_for_what_it_is_made_with_only() {
        for key in [
            "theme",
            "download_dir",
            "tracking_prevention",
            "adblock_enabled",
            "password_autosave",
            "general_autofill",
            "block_notification_requests",
            "devtools_enabled",
            "file_urls_enabled",
        ] {
            assert!(follows(key), "{key}");
        }
        for key in [
            "accent",
            "density",
            "show_bookmarks_bar",
            "language",
            "homepage",
        ] {
            assert!(!follows(key), "{key}");
        }
        assert!(spare_view_follows(&["accent".into(), "theme".into()]));
        assert!(!spare_view_follows(&[]));
    }

    #[test]
    fn every_setting_named_for_the_spare_view_is_a_setting() {
        // A misspelt name would never match a change.
        let settings = serde_json::to_value(crate::settings::Settings::default()).unwrap();
        for key in SPARE_SETTINGS {
            assert!(settings.get(key).is_some(), "{key}");
        }
    }

    #[test]
    fn unclean_exit_data_clear_is_skipped_when_supervisor_restored() {
        assert!(should_clear_after_unclean_exit(true, false));
        assert!(!should_clear_after_unclean_exit(true, true));
        assert!(!should_clear_after_unclean_exit(false, false));
        assert!(!should_clear_after_unclean_exit(false, true));
    }

    #[test]
    fn closed_tabs_are_not_overwritten_while_pending_or_without_a_normal_window() {
        assert!(should_persist_closed_tabs(false, false, true));
        assert!(!should_persist_closed_tabs(true, false, true));
        assert!(!should_persist_closed_tabs(false, true, false));
        assert!(!should_persist_closed_tabs(false, true, true));
        assert!(!should_persist_closed_tabs(false, false, false));
    }

    #[test]
    fn db_recovered_notice_fires_only_when_recovered_outside_probe() {
        assert!(should_offer_db_recovered(true, false));
        assert!(!should_offer_db_recovered(false, false));
        assert!(!should_offer_db_recovered(true, true));
    }

    #[test]
    fn wait_cancelled_skips_shell_pump_until_deadline_is_due() {
        let now = Instant::now();
        let future = Some(now + Duration::from_secs(5));
        let due = Some(now);
        assert!(should_pump_shell(&StartCause::Init, future, now));
        assert!(should_pump_shell(&StartCause::Poll, future, now));
        assert!(!should_pump_on_wait_cancelled(future, now));
        assert!(!should_pump_on_wait_cancelled(None, now));
        assert!(should_pump_on_wait_cancelled(due, now));
    }

    #[test]
    fn appearance_settings_match_only_ui_config_keys() {
        let config = serde_json::json!({
            "theme": null, "accent": null, "density": null, "language": null,
            "ui_animations": null, "floating_tabs": null, "translucent_surfaces": null,
            "tab_animations": null, "popup_animations": null, "page_animations": null,
            "ui_font_size": null, "corner_style": null, "tinted_chrome": null,
            "tab_close_buttons": null, "thin_scrollbars": null, "menu_icons": null,
            "newtab_background": null, "newtab_clock": null,
        });
        for key in config.as_object().unwrap().keys() {
            assert!(super::is_appearance_setting(key), "{key}");
        }
        for key in [
            "homepage",
            "download_dir",
            "proxy_mode",
            "adblock_enabled",
            "onboarding_completed",
            "website_theme",
        ] {
            assert!(!super::is_appearance_setting(key), "{key}");
        }
    }
}
