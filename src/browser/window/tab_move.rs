//! Moving a tab to another window: dragged out of its window (a new window
//! where it is dropped), onto another window's tabs, or "Move to new
//! window" in its menu.
//!
//! The tab goes as it is: its page is not loaded again. Its WebView is
//! given to the other window (`ContentView::reparent`), with what the
//! window kept of it - its navigation, the bridge token of an internal
//! page, its running downloads. An engine that cannot do that (Servo) has
//! the page loaded again in the other window. What its page was asking the user in the
//! old window (a permission, a password to save) is answered "no", as when
//! a tab closes: the question was asked over that window. A tab moves only
//! between windows of the same kind: a private tab's engine is another one,
//! and its data must not reach an ordinary window.

use std::time::Instant;

use super::{BrowserWindow, NavMeta};
use crate::{
    app::shell::{state::AppAction, Core},
    tabs::{InsertAt, Tab, TabId},
    webview::{events::ViewId, host::ContentView},
};

/// A tab on its way to another window.
pub struct MovingTab {
    pub tab: Tab,
    view: Option<ContentView>,
    nav: Option<NavMeta>,
    token: Option<String>,
    popup_times: Option<Vec<Instant>>,
    downloads: Vec<((ViewId, u64), (i64, String))>,
    /// It comes from a private window.
    pub private: bool,
}

impl BrowserWindow {
    /// Takes tab `id` out of this window to move it to another one. The
    /// window closes if it was its last tab.
    pub fn take_tab_for_move(&mut self, core: &mut Core, id: TabId) -> Option<Box<MovingTab>> {
        let before_active = self.strip.active_id();
        // What its page was asking in this window goes, answered "no".
        self.forget_tab_requests(id);
        self.forget_tab_logins(id);
        self.forget_tab_forms(id);
        let outcome = self.strip.take(id)?;
        let view = self.views.remove(&id);
        if let Some(view) = &view {
            self.view_tabs.remove(&view.id);
            view.set_visible(false);
        }
        let downloads = match &view {
            Some(view) => {
                let keys: Vec<(ViewId, u64)> = self
                    .downloads
                    .keys()
                    .filter(|(owner, _)| *owner == view.id)
                    .copied()
                    .collect();
                keys.into_iter()
                    .filter_map(|key| self.downloads.remove(&key).map(|value| (key, value)))
                    .collect()
            }
            None => Vec::new(),
        };
        let moving = Box::new(MovingTab {
            tab: outcome.closed,
            view,
            nav: self.nav.remove(&id),
            token: self.page_tokens.remove(&id),
            popup_times: self.popup_times.remove(&id),
            downloads,
            private: self.private,
        });
        let next_active = self.strip.active_id();
        if before_active == Some(id) {
            self.close_extension_popup("its tab was closed", false);
            self.close_overlay(core, "the active tab was closed");
            if self.find.open {
                self.find = super::FindState::default();
            }
            self.set_page_fullscreen(false);
            if let Some(next) = next_active {
                self.activate_tab(core, next);
            }
        }
        if self.strip.is_empty() {
            self.closing = true;
            core.queue(AppAction::CloseWindow(self.id()));
        }
        self.tab_changed();
        Some(moving)
    }

    /// Takes in a tab another window gave up, at `at`, and shows it.
    /// Returns its id; `Err` gives the tab back if this window may not
    /// have it (another kind of window).
    pub fn adopt_tab(
        &mut self,
        core: &mut Core,
        moving: Box<MovingTab>,
        at: InsertAt,
    ) -> Result<TabId, Box<MovingTab>> {
        if moving.private != self.private {
            return Err(moving);
        }
        let MovingTab {
            tab,
            view,
            nav,
            token,
            popup_times,
            downloads,
            private: _,
        } = *moving;
        let id = tab.id;
        // Not made active here: `activate_tab` below switches to it from
        // the tab that was active, and hides that one's view.
        self.strip.insert(tab, at, false);
        // An engine that cannot give the view to this window (Servo's
        // draws into the window it was made for) lets it go: the tab gets a
        // view of this window when it is shown, and its page is loaded
        // again there.
        let view = view.filter(|view| {
            let moved = view.reparent(&self.parent());
            if !moved {
                tracing::info!(
                    "a moved tab's view cannot be given to its new window: its page is loaded again"
                );
            }
            moved
        });
        let kept = view.is_some();
        if let Some(view) = view {
            // Its events go to this window from now on.
            core.view_windows.insert(view.id, self.id());
            self.view_tabs.insert(view.id, id);
            view.set_tab(id);
            self.views.insert(id, view);
        }
        // What was kept of the view goes with it.
        if kept {
            if let Some(nav) = nav {
                self.nav.insert(id, nav);
            }
            if let Some(token) = token {
                self.page_tokens.insert(id, token);
            }
            self.downloads.extend(downloads);
        }
        if let Some(times) = popup_times {
            self.popup_times.insert(id, times);
        }
        self.layout();
        self.activate_tab(core, id);
        self.session_dirty = true;
        self.tab_changed();
        Ok(id)
    }

    /// Where a new tab would go if dropped at `x` (logical pixels from the
    /// window's left): before the first tab whose middle is right of it.
    pub fn tab_index_at(&self, x: f64) -> usize {
        let count = self.strip.len();
        // Where the toolbar said the tabs are, while it still names the
        // strip's tabs in their order.
        let told = self.tab_middles.len() == count
            && self
                .tab_middles
                .iter()
                .enumerate()
                .all(|(index, (id, _))| self.strip.index_of(*id) == Some(index));
        if told {
            return self
                .tab_middles
                .iter()
                .filter(|(_, middle)| *middle < x)
                .count();
        }
        let width = super::logical_size(&self.window).0;
        if count == 0 || width <= 0.0 {
            return count;
        }
        // The tabs share the strip's width (a fair guess of where they are
        // without asking the toolbar's document).
        let share = (width / count as f64).clamp(40.0, 240.0);
        ((x / share).round().max(0.0) as usize).min(count)
    }
}
