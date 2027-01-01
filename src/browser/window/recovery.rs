//! Getting a window back on its feet when the web engine behind it fails.
//!
//! A WebView2 environment is one engine browser process with its renderers
//! and its GPU process. When that browser process ends (it crashed, the
//! system killed it, a driver reset took it down), every WebView of the
//! environment is gone at once: the toolbar, the popup document and the
//! pages of every tab of that network context. Nothing comes back by
//! itself - the window shows only its own background, black or graphite,
//! until the browser is started again. And the environment is dead with
//! it: a WebView asked of it is never created.
//!
//! So the browser does what the user would do by restarting it: it drops
//! the environment (a new one is created with the next WebView), builds the
//! toolbar anew and loads the tab on screen again; the other tabs of that
//! context load when they are next shown. Only when the engine keeps
//! failing are pages no longer loaded by themselves, and the user is
//! offered a restart instead.

use std::time::{Duration, Instant};

use serde_json::json;

use super::{create_chrome_view, BrowserWindow, ViewRole};
use crate::{
    app::shell::Core,
    browser::infobars::InfobarAction,
    tabs::{TabId, TabState, DEFAULT_CONTEXT},
    webview::events::ViewId,
};

/// How far back engine failures count towards [`MAX_CALM_RESTARTS`].
pub const RESTART_SPAN: Duration = Duration::from_secs(120);

/// How many times within [`RESTART_SPAN`] the engine is started again and
/// the page on screen loaded again without asking. One more failure than
/// this means the engine is not getting better by itself (a page that
/// brings it down each time it loads, a driver it does not get along with).
pub const MAX_CALM_RESTARTS: usize = 3;

/// Info bar tag: the engine was started again after it failed.
pub const RESTARTED_TAG: &str = "engine-restarted";
/// Info bar tag: the engine keeps failing; a restart is offered.
pub const UNSTABLE_TAG: &str = "engine-unstable";

/// Notes an engine failure at `now` in `history` (the times of the earlier
/// ones) and tells whether the browser is still to recover from it by
/// itself, page on screen included: true while there were no more than
/// [`MAX_CALM_RESTARTS`] failures within [`RESTART_SPAN`].
pub fn restart_is_calm(history: &mut Vec<Instant>, now: Instant) -> bool {
    history.retain(|at| now.saturating_duration_since(*at) < RESTART_SPAN);
    history.push(now);
    history.len() <= MAX_CALM_RESTARTS
}

impl BrowserWindow {
    /// The network context a view of this window lives in. `None` for a
    /// view that is not this window's, or not one of its tabs, toolbar or
    /// popup document (a closed tab kept for a download, an extension's
    /// window): their own handlers deal with them, and every other view of
    /// the context reports the same failure anyway.
    pub fn context_of_view(&self, view: ViewId) -> Option<String> {
        match self.role_of(view)? {
            ViewRole::Chrome | ViewRole::Overlay => Some(DEFAULT_CONTEXT.to_string()),
            ViewRole::Tab(tab) => self.strip.get(tab).map(|tab| tab.context.clone()),
            ViewRole::Peek => self.peek_context(),
            ViewRole::Detached | ViewRole::ExtensionPopup => None,
        }
    }

    /// Whether an info bar about `tag` is up in this window.
    pub fn has_infobar(&self, tag: &str) -> bool {
        self.infobars.iter().any(|bar| bar.tag == tag)
    }

    /// Has the toolbar drawn anew (hidden and shown again), as it is laid
    /// out: what a GPU process that ended drew of it may still be on screen.
    pub fn redraw_chrome(&self) {
        let shown = self.layout_now().chrome().height > 0.0 && !self.minimized;
        self.chrome.set_visible(false);
        self.chrome.set_visible(shown);
    }

    /// Whether the window is minimized, as last followed.
    pub fn is_minimized(&self) -> bool {
        self.minimized
    }

    /// Has what the window shows drawn anew: the toolbar, the page on screen
    /// and an open popup. Nothing while the window is minimized.
    pub fn redraw(&self) {
        if self.minimized {
            return;
        }
        self.redraw_chrome();
        if let Some(view) = self.active_view() {
            view.set_visible(false);
            view.set_visible(true);
        }
        if self.overlay_is_shown() {
            if let Some(overlay) = &self.overlay {
                overlay.set_visible(false);
                overlay.set_visible(true);
            }
        }
    }

    /// Keep the renderer hidden until both the tray and taskbar release it.
    pub fn set_in_tray(&mut self, hidden: bool) {
        self.in_tray = hidden;
        if self.follow_minimized() {
            self.layout();
        }
    }

    /// Synchronize child views with the window's effective visibility.
    /// Returns true when the window just came back.
    pub fn follow_minimized(&mut self) -> bool {
        let minimized = self.in_tray || self.window.is_minimized();
        if minimized == self.minimized {
            return false;
        }
        self.minimized = minimized;
        tracing::debug!(minimized, "window minimized state changed");
        if minimized {
            self.focus_later.set(false);
            self.hide_covered_views();
            self.show_status("", false);
            self.chrome.set_visible(false);
            if let Some(view) = self.active_view() {
                view.set_visible(false);
            }
            return false;
        }
        // The toolbar is shown by the layout that follows.
        if let Some(view) = self.active_view() {
            view.set_visible(true);
        }
        true
    }

    /// Builds the toolbar WebView anew: the one there is dead. Returns
    /// false when no new one could be created (the engine does not start).
    pub fn rebuild_chrome(&mut self, core: &mut Core) -> bool {
        let bounds = self.layout_now().chrome();
        let created = {
            let parent = self.parent();
            create_chrome_view(core, &parent, self.id(), self.private, bounds)
        };
        match created {
            Ok(view) => {
                tracing::info!(view = view.id, "toolbar built anew");
                // The old view is dropped here. Nothing is sent to the new
                // document until it introduces itself; its first state then
                // carries everything, the bookmarks bar included.
                self.chrome = view;
                self.chrome_token = None;
                self.forget_toolbar_state();
                self.dirty = true;
                true
            }
            Err(err) => {
                tracing::error!(%err, "the toolbar could not be built anew");
                false
            }
        }
    }

    /// The toolbar document's renderer ended while the engine itself lives
    /// on: the engine replaces it with an error page of its own, so the
    /// toolbar document is loaded again.
    pub fn reload_chrome_document(&mut self, core: &mut Core) {
        tracing::info!("toolbar document loaded again after its renderer ended");
        self.chrome_token = None;
        self.forget_toolbar_state();
        let query = core.ui_query(self.private);
        self.chrome
            .load_document(core.flavor, &format!("chrome.html?{query}"));
        self.dirty = true;
    }

    /// Lets go of the popup WebView, which is dead: whatever popup it showed
    /// is closed, and a new one is created when a popup is next opened.
    pub fn drop_overlay(&mut self, core: &mut Core, why: &'static str) {
        self.dismiss_overlay(core, why);
        if self.overlay.take().is_some() {
            tracing::info!(why, "popup WebView dropped");
        }
        self.overlay_token = None;
        self.dirty = true;
    }

    /// The engine browser process of `context` ended: every WebView of this
    /// window in that context is dead (see the module comment). The views
    /// are dropped; the toolbar is built anew (it lives in the default
    /// context); the tab on screen, if its page was in that context, loads
    /// again when `reload`, and is otherwise left crashed for the user to
    /// reload. The caller has already dropped the context's environment.
    ///
    /// Returns false when the window could not get its toolbar back.
    pub fn recover_from_engine_exit(
        &mut self,
        core: &mut Core,
        context: &str,
        reload: bool,
    ) -> bool {
        let default = context == DEFAULT_CONTEXT;
        let dead: Vec<(TabId, ViewId)> = self
            .views
            .iter()
            .filter(|(tab, _)| self.strip.get(**tab).is_some_and(|t| t.context == context))
            .map(|(tab, view)| (*tab, view.id))
            .collect();
        if dead.is_empty() && !default {
            return true;
        }
        tracing::warn!(
            context,
            tabs = dead.len(),
            reload,
            "recovering the window from an engine failure"
        );
        self.close_extension_popup("the engine process ended", false);
        // A link preview in that context died with it.
        if self.peek_context().as_deref() == Some(context) {
            self.close_peek(core, "the engine process ended");
        }
        if default {
            self.drop_overlay(core, "the engine process ended");
            self.spare = None;
        }
        let active = self.strip.active_id();
        let mut active_dead = false;
        for (tab, view) in dead {
            // Their transfers can never finish now.
            self.fail_downloads_of(core, view);
            self.forget_tab_requests(tab);
            self.forget_page_token(tab);
            // Dropped, not parked like a closed tab's view: there is nothing
            // left in it to wait for.
            if let Some(view) = self.views.remove(&tab) {
                self.view_tabs.remove(&view.id);
            }
            if !self.hide_later.is_empty() {
                self.hide_later.retain(|t| *t != tab);
            }
            if let Some(t) = self.strip.get_mut(tab) {
                t.state = TabState::Unloaded;
                t.loading = false;
                t.audible = false;
                t.capture = 0;
            }
            active_dead |= Some(tab) == active;
        }
        let mut ok = true;
        if default {
            ok = self.rebuild_chrome(core);
        }
        if let Some(active) = active.filter(|_| active_dead) {
            if reload {
                // Creates the tab's WebView in the new environment and shows it.
                self.activate_tab(core, active);
            } else if let Some(tab) = self.strip.get_mut(active) {
                tab.state = TabState::Crashed;
            }
        }
        if reload {
            self.add_infobar(
                "info",
                RESTARTED_TAG,
                "infobar.engine_restarted",
                json!({}),
                vec![],
            );
        } else {
            self.remove_infobars_tagged(RESTARTED_TAG);
            self.add_infobar(
                "warn",
                UNSTABLE_TAG,
                "infobar.engine_unstable",
                json!({}),
                vec![InfobarAction {
                    id: "restart".into(),
                    label_key: "common.restart_now".into(),
                    primary: true,
                }],
            );
        }
        self.layout();
        self.mark_dirty();
        self.session_dirty = true;
        ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_few_failures_are_recovered_from_by_themselves() {
        let start = Instant::now();
        let mut history = Vec::new();
        for i in 0..MAX_CALM_RESTARTS as u64 {
            assert!(restart_is_calm(
                &mut history,
                start + Duration::from_secs(i)
            ));
        }
    }

    #[test]
    fn one_failure_too_many_in_a_short_time_is_not() {
        let start = Instant::now();
        let mut history = Vec::new();
        for i in 0..MAX_CALM_RESTARTS as u64 {
            restart_is_calm(&mut history, start + Duration::from_secs(i));
        }
        assert!(!restart_is_calm(
            &mut history,
            start + Duration::from_secs(10)
        ));
    }

    #[test]
    fn failures_long_ago_no_longer_count() {
        let start = Instant::now();
        let mut history = Vec::new();
        for i in 0..MAX_CALM_RESTARTS as u64 {
            restart_is_calm(&mut history, start + Duration::from_secs(i));
        }
        let later = start + RESTART_SPAN + Duration::from_secs(MAX_CALM_RESTARTS as u64);
        assert!(restart_is_calm(&mut history, later));
        assert_eq!(history.len(), 1);
    }

    #[test]
    fn backwards_clock_keeps_recent_failures_counted() {
        let base = Instant::now() + Duration::from_secs(60);
        let mut history = Vec::new();
        for i in 0..MAX_CALM_RESTARTS as u64 {
            assert!(restart_is_calm(&mut history, base + Duration::from_secs(i)));
        }
        // Earlier timestamp must not expire existing entries or allow unbounded restarts.
        assert!(!restart_is_calm(
            &mut history,
            base - Duration::from_secs(10)
        ));
        assert_eq!(history.len(), MAX_CALM_RESTARTS + 1);
    }

    #[test]
    fn restart_is_calm_at_exact_span_boundary() {
        let start = Instant::now();
        let mut history = vec![start];
        let still_inside = start + RESTART_SPAN - Duration::from_millis(1);
        assert!(restart_is_calm(&mut history, still_inside));
        assert_eq!(history.len(), 2);

        let exact = start + RESTART_SPAN;
        assert!(restart_is_calm(&mut history, exact));
        // Entry from `start` expired at exact RESTART_SPAN; only `still_inside` and `exact` remain.
        assert_eq!(history.len(), 2);
    }
}
