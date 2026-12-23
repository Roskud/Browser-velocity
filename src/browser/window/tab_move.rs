//! Moving a tab to another window: dragged out of its window (a new window
//! where it is dropped), onto another window's tabs, or "Move to new
//! window" in its menu.
//!
//! The tab goes as it is: its page is not loaded again. Its WebView is
//! given to the other window (`ContentView::reparent`), with what the
//! window kept of it - its navigation, the bridge token of an internal
//! page, its running downloads. What its page was asking the user in the
//! old window (a permission, a password to save) is answered "no", as when
//! a tab closes: the question was asked over that window. A tab moves only
//! between windows of the same kind: a private tab's engine is another one,
//! and its data must not reach an ordinary window.

use std::{collections::VecDeque, path::PathBuf};

use super::BrowserWindow;
use crate::{
    app::shell::{state::AppAction, Core},
    tabs::{InsertAt, TabId},
    webview::events::ViewId,
};

type SaveQueue = VecDeque<(ViewId, u64, PathBuf)>;

fn transfer_saves(source: &mut SaveQueue, destination: &mut SaveQueue, view: ViewId) {
    let mut i = 0;
    while i < source.len() {
        if source[i].0 == view {
            if let Some(entry) = source.remove(i) {
                destination.push_back(entry);
            }
        } else {
            i += 1;
        }
    }
}

impl BrowserWindow {
    /// Keep ownership and pending prompts until Windows accepts the new
    /// parent. A loading view may not have its native window yet.
    pub(crate) fn move_tab_to(
        &mut self,
        core: &mut Core,
        id: TabId,
        destination: &mut BrowserWindow,
        at: InsertAt,
    ) -> bool {
        if self.private != destination.private
            || self.strip.get(id).is_none()
            || destination.strip.get(id).is_some()
        {
            return false;
        }
        if let Some(view) = self.views.get(&id) {
            if !view.reparent(&destination.parent()) {
                tracing::warn!(id, "could not move the tab's native window");
                return false;
            }
        }
        let before_active = self.strip.active_id();
        // What its page was asking in this window goes, answered "no".
        self.forget_tab_requests(id);
        self.forget_tab_logins(id);
        let Some(outcome) = self.strip.take(id) else {
            return false;
        };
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

        destination.strip.insert(outcome.closed, at, false);
        if let Some(view) = view {
            // Its events go to this window from now on.
            core.view_windows.insert(view.id, destination.id());
            transfer_saves(&mut self.save_queue, &mut destination.save_queue, view.id);
            destination.view_tabs.insert(view.id, id);
            destination.views.insert(id, view);
        }
        if let Some(nav) = self.nav.remove(&id) {
            destination.nav.insert(id, nav);
        }
        if let Some(token) = self.page_tokens.remove(&id) {
            destination.page_tokens.insert(id, token);
        }
        if let Some(times) = self.popup_times.remove(&id) {
            destination.popup_times.insert(id, times);
        }
        destination.downloads.extend(downloads);
        destination.layout();
        destination.activate_tab(core, id);
        destination.session_dirty = true;
        destination.tab_changed();
        true
    }

    /// Where a new tab would go if dropped at `x` (logical pixels from the
    /// window's left): before the first tab whose middle is right of it.
    pub fn tab_index_at(&self, x: f64) -> usize {
        let count = self.strip.len();
        // Where the toolbar said the tabs are, while it still names the
        // strip's tabs in their order (O(1) per slot instead of O(N) index_of).
        let tabs = self.strip.tabs();
        let told = self.tab_middles.len() == count
            && self
                .tab_middles
                .iter()
                .zip(tabs.iter())
                .all(|((id, _), tab)| tab.id == *id);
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_saves_follow_only_the_moved_view_in_fifo_order() {
        let entry = |view, request| (view, request, PathBuf::from("файл.txt"));
        let mut source = SaveQueue::from([entry(1, 1), entry(2, 1), entry(1, 2)]);
        let mut destination = SaveQueue::from([entry(3, 1)]);
        transfer_saves(&mut source, &mut destination, 1);
        assert_eq!(source, [entry(2, 1)]);
        assert_eq!(destination, [entry(3, 1), entry(1, 1), entry(1, 2)]);
    }
}
