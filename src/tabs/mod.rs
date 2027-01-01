//! Tab model: the tab strip of one window, independent of any WebView.
//!
//! [`TabStrip`] is the single source of truth for which tabs exist, their
//! order, which one is active and what was recently closed. WebViews are
//! attached to tabs by the shell; a tab without a WebView is "unloaded"
//! (restored lazily, or discarded to save memory).

pub mod lifecycle;
#[cfg(any(shell, test))]
pub(crate) mod maintenance;
pub mod session;

use std::collections::VecDeque;

use serde::{Deserialize, Serialize};

use crate::navigation::Security;

pub type TabId = u64;

/// Network context of tabs that use the profile's default routing.
pub const DEFAULT_CONTEXT: &str = "default";

/// Maximum number of remembered closed tabs.
pub const CLOSED_TABS_LIMIT: usize = 25;

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TabState {
    /// No WebView exists; `url` is loaded when the tab is activated.
    Unloaded,
    /// A WebView exists and runs normally.
    Live,
    /// The WebView is suspended (scripts paused, memory trimmed).
    Sleeping,
    /// The renderer process crashed.
    Crashed,
}

/// What the page of a background tab was found to hold when it was last
/// about to be put to sleep or unloaded (see [`lifecycle`]): text the user
/// typed and has not sent is lost when the page is loaded again, so a tab
/// that holds some is never unloaded on a timer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum InputCheck {
    /// Not asked since the tab was last the active one.
    #[default]
    Unchecked,
    /// Asked at `since_ms` (Unix ms); no answer yet.
    Pending { since_ms: i64 },
    /// Nothing typed that a reload would lose.
    Clean,
    /// Typed input not yet sent - or the page could not be asked.
    Unsaved,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Tab {
    pub id: TabId,
    /// Display URL (internal pages as `velocity://...`).
    pub url: String,
    pub title: String,
    /// Favicon as a `data:` URL.
    pub favicon: Option<std::sync::Arc<str>>,
    pub loading: bool,
    pub can_go_back: bool,
    pub can_go_forward: bool,
    pub pinned: bool,
    pub muted: bool,
    pub audible: bool,
    /// Live CEF source types only (audio = 1, video = 2). Never restored.
    pub capture: u8,
    /// Zoom factor (1.0 = 100 %).
    pub zoom: f64,
    /// Volume in percent of what the page plays (see `browser::volume`);
    /// 100 unless the user made the tab louder.
    pub volume: u16,
    pub state: TabState,
    /// Network context: [`DEFAULT_CONTEXT`] or `proxy:<id>` for a tab bound
    /// to its own proxy container.
    pub context: String,
    /// When the tab was last the active tab (Unix ms).
    pub last_active_ms: i64,
    /// Requests blocked on the current page.
    pub blocked: u32,
    /// When the tab last played sound or stopped playing it (Unix ms): a
    /// tab between two tracks, or in the quiet of a call, is not idle.
    #[serde(skip)]
    pub last_audible_ms: i64,
    /// Whether its page holds typed input, as found the last time the tab
    /// was about to sleep or be unloaded; reset whenever it is activated.
    #[serde(skip)]
    pub input_check: InputCheck,
    /// When the engine was last asked to suspend the page (ms, 0 if never):
    /// its answer counts only for that request.
    #[serde(skip)]
    pub sleep_asked_ms: i64,
    /// The view must still be resumed on activation, but cannot be safely
    /// unloaded until the renderer confirms that scripts have stopped.
    #[serde(skip)]
    pub sleep_pending: bool,
    pub security: Security,
    /// Error code when the tab shows the error page.
    pub error: Option<String>,
    /// Tab this one was opened from.
    pub opener: Option<TabId>,
}

impl Tab {
    pub fn new(id: TabId, url: impl Into<String>) -> Tab {
        let url = url.into();
        let (title, security) = crate::navigation::fallback_title_and_security(&url);
        Tab {
            id,
            title,
            security,
            url,
            favicon: None,
            loading: false,
            can_go_back: false,
            can_go_forward: false,
            pinned: false,
            muted: false,
            audible: false,
            capture: 0,
            zoom: 1.0,
            volume: 100,
            state: TabState::Unloaded,
            context: DEFAULT_CONTEXT.to_string(),
            last_active_ms: 0,
            blocked: 0,
            last_audible_ms: 0,
            input_check: InputCheck::Unchecked,
            sleep_asked_ms: 0,
            sleep_pending: false,
            error: None,
            opener: None,
        }
    }

    /// Proxy profile id for tabs bound to a proxy container.
    pub fn proxy_id(&self) -> Option<i64> {
        let rest = self.context.strip_prefix("proxy:")?;
        if rest.is_empty() || !rest.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        rest.parse().ok().filter(|&id| id > 0)
    }
}

/// A closed tab that can be reopened.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct ClosedTab {
    pub url: String,
    pub title: String,
    pub pinned: bool,
    pub context: String,
    pub index: usize,
    pub closed_at_ms: i64,
}

/// Where a new tab goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InsertAt {
    End,
    /// Directly right of the active tab.
    AfterActive,
    /// Right of the opener and of tabs already opened from it.
    AfterOpener(TabId),
    Index(usize),
}

#[derive(Debug, PartialEq)]
pub struct CloseOutcome {
    pub closed: Tab,
    pub index: usize,
    /// Tab that became active because the active tab was closed.
    pub activated: Option<TabId>,
}

#[derive(Debug, Default)]
pub struct TabStrip {
    tabs: Vec<Tab>,
    active: Option<TabId>,
    /// Activation order, most recent last.
    mru: Vec<TabId>,
    // Window-local identities live only as long as this strip. Restored
    // sessions get new ones, leaving the on-disk ClosedTab format unchanged.
    closed: VecDeque<(u64, ClosedTab)>,
    last_closed_id: u64,
    next_id: TabId,
}

impl TabStrip {
    pub fn new() -> TabStrip {
        TabStrip {
            next_id: 1,
            ..Default::default()
        }
    }

    /// Allocates a tab id unique within the process: a tab keeps its id
    /// when it moves to another window, and no tab of that window has it.
    pub fn allocate_id(&mut self) -> TabId {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let floor = self.next_id.max(1);
        let mut cur = NEXT.load(Ordering::Relaxed);
        let id = loop {
            let candidate = cur.max(floor);
            match NEXT.compare_exchange_weak(
                cur,
                candidate + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => break candidate,
                Err(observed) => cur = observed,
            }
        };
        self.next_id = id + 1;
        id
    }

    pub fn len(&self) -> usize {
        self.tabs.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tabs.is_empty()
    }

    /// The disk cache may arrive after session restore. Never replace an
    /// image that the live page has already supplied.
    pub fn fill_missing_favicons(
        &mut self,
        mut lookup: impl FnMut(&str) -> Option<std::sync::Arc<str>>,
    ) -> bool {
        let mut changed = false;
        for tab in &mut self.tabs {
            if tab.favicon.is_none()
                && (tab.url.starts_with("https://") || tab.url.starts_with("http://"))
            {
                tab.favicon = lookup(&tab.url);
                changed |= tab.favicon.is_some();
            }
        }
        changed
    }

    pub fn tabs(&self) -> &[Tab] {
        &self.tabs
    }

    pub fn ids(&self) -> Vec<TabId> {
        self.tabs.iter().map(|t| t.id).collect()
    }

    pub fn get(&self, id: TabId) -> Option<&Tab> {
        self.tabs.iter().find(|t| t.id == id)
    }

    pub fn get_mut(&mut self, id: TabId) -> Option<&mut Tab> {
        self.tabs.iter_mut().find(|t| t.id == id)
    }

    pub fn index_of(&self, id: TabId) -> Option<usize> {
        self.tabs.iter().position(|t| t.id == id)
    }

    pub fn active_id(&self) -> Option<TabId> {
        self.active
    }

    pub fn active(&self) -> Option<&Tab> {
        self.active.and_then(|id| self.get(id))
    }

    pub fn active_mut(&mut self) -> Option<&mut Tab> {
        let id = self.active?;
        self.get_mut(id)
    }

    fn pinned_count(&self) -> usize {
        self.tabs.iter().take_while(|t| t.pinned).count()
    }

    /// Clamps an index into the region (pinned or unpinned) a tab belongs to.
    fn clamp_index(&self, index: usize, pinned: bool, len_after: usize) -> usize {
        let pinned_count = self.pinned_count();
        if pinned {
            index.min(pinned_count)
        } else {
            index.clamp(pinned_count, len_after)
        }
    }

    /// Inserts `tab` and returns its index. Pinned tabs always stay in front.
    pub fn insert(&mut self, tab: Tab, at: InsertAt, activate: bool) -> usize {
        let wanted = match at {
            InsertAt::End => self.tabs.len(),
            InsertAt::Index(i) => i,
            InsertAt::AfterActive => self
                .active
                .and_then(|id| self.index_of(id))
                .map_or(self.tabs.len(), |i| i + 1),
            InsertAt::AfterOpener(opener) => match self.index_of(opener) {
                Some(i) => {
                    // Keep children grouped right of the opener, in open order.
                    let mut end = i + 1;
                    while end < self.tabs.len() && self.tabs[end].opener == Some(opener) {
                        end += 1;
                    }
                    end
                }
                None => self.tabs.len(),
            },
        };
        let len = self.tabs.len();
        // Appending an ordinary tab never crosses the pinned boundary.
        // Appending to the pinned-only prefix during restore also needs no scan.
        let index = if wanted == len && (!tab.pinned || self.tabs.last().is_some_and(|t| t.pinned))
        {
            len
        } else {
            self.clamp_index(wanted, tab.pinned, len)
        };
        let id = tab.id;
        self.next_id = self.next_id.max(id + 1);
        self.tabs.insert(index, tab);
        if activate || self.active.is_none() {
            self.active = Some(id);
            self.push_mru(id);
        }
        index
    }

    fn push_mru(&mut self, id: TabId) {
        if self.mru.last() != Some(&id) {
            self.mru.retain(|t| *t != id);
            self.mru.push(id);
        }
    }

    /// Makes `id` the active tab. Returns false if it does not exist.
    pub fn activate(&mut self, id: TabId) -> bool {
        if self.index_of(id).is_none() {
            return false;
        }
        self.active = Some(id);
        self.push_mru(id);
        true
    }

    /// Activate a tab in a running window. Restoring strip order alone
    /// must not rewrite persisted timestamps or invalidate input checks.
    pub fn activate_at(&mut self, id: TabId, now_ms: i64) -> bool {
        let Some(new_index) = self.index_of(id) else {
            return false;
        };
        let previous = self.active;
        self.active = Some(id);
        self.push_mru(id);
        // Time spent in the foreground never counts towards either
        // inactivity threshold, even if the page was open for hours.
        if let Some(old) = previous.filter(|&old| old != id) {
            if let Some(left) = self.get_mut(old) {
                left.last_active_ms = now_ms;
            }
        }
        let tab = &mut self.tabs[new_index];
        tab.last_active_ms = now_ms;
        // The user can type again, invalidating any earlier probe.
        tab.input_check = InputCheck::Unchecked;
        true
    }

    /// Removes a tab. If it was active, picks the next active tab: the opener
    /// when the user came straight from it, otherwise the right neighbor,
    /// otherwise the left one.
    pub fn close(&mut self, id: TabId, now_ms: i64) -> Option<CloseOutcome> {
        let outcome = self.take(id)?;
        let closed = &outcome.closed;
        if is_restorable(&closed.url) {
            self.push_closed(ClosedTab {
                url: closed.url.clone(),
                title: closed.title.clone(),
                pinned: closed.pinned,
                context: closed.context.clone(),
                index: outcome.index,
                closed_at_ms: now_ms,
            });
        }
        Some(outcome)
    }

    /// Detach without pushing to the bounded list, even temporarily.
    pub fn take(&mut self, id: TabId) -> Option<CloseOutcome> {
        let index = self.index_of(id)?;
        let was_active = self.active == Some(id);
        let previous_active = self.mru.iter().rev().find(|t| **t != id).copied();
        let closed = self.tabs.remove(index);
        self.mru.retain(|t| *t != id);
        for tab in &mut self.tabs {
            if tab.opener == Some(id) {
                tab.opener = None;
            }
        }
        let mut activated = None;
        if was_active {
            self.active = None;
            let next = match closed.opener {
                Some(opener)
                    if previous_active == Some(opener) && self.index_of(opener).is_some() =>
                {
                    Some(opener)
                }
                _ => self
                    .tabs
                    .get(index)
                    .or_else(|| index.checked_sub(1).and_then(|i| self.tabs.get(i)))
                    .map(|t| t.id),
            };
            if let Some(next) = next {
                self.active = Some(next);
                self.push_mru(next);
                activated = Some(next);
            }
        }
        Some(CloseOutcome {
            closed,
            index,
            activated,
        })
    }

    pub fn push_closed(&mut self, tab: ClosedTab) {
        self.last_closed_id += 1;
        self.closed.push_back((self.last_closed_id, tab));
        while self.closed.len() > CLOSED_TABS_LIMIT {
            self.closed.pop_front();
        }
    }

    /// Most recently closed tab, removed from the list.
    pub fn pop_closed(&mut self) -> Option<ClosedTab> {
        self.closed.pop_back().map(|(_, tab)| tab)
    }

    /// Takes the closed tab `nth` from the one closed last (0 is that one).
    pub fn take_closed(&mut self, nth: usize) -> Option<ClosedTab> {
        let index = self.closed.len().checked_sub(nth.checked_add(1)?)?;
        self.closed.remove(index).map(|(_, tab)| tab)
    }

    pub fn closed(&self) -> impl Iterator<Item = &ClosedTab> {
        self.closed_entries().map(|(_, tab)| tab)
    }

    pub fn closed_entries(&self) -> impl Iterator<Item = (u64, &ClosedTab)> {
        self.closed.iter().rev().map(|(id, tab)| (*id, tab))
    }

    pub fn closed_position(&self, id: u64) -> Option<usize> {
        self.closed_entries().position(|(key, _)| key == id)
    }

    pub fn clear_closed(&mut self) {
        self.closed.clear();
    }

    /// Moves a tab to `to` (an index in the resulting order), staying within
    /// its pinned/unpinned region. Returns the final index.
    pub fn move_tab(&mut self, id: TabId, to: usize) -> Option<usize> {
        let from = self.index_of(id)?;
        let pinned_count = self.pinned_count();
        let target = if self.tabs[from].pinned {
            to.min(pinned_count.saturating_sub(1))
        } else {
            to.clamp(pinned_count, self.tabs.len() - 1)
        };
        if target == from {
            return Some(from);
        }
        if from < target {
            self.tabs[from..=target].rotate_left(1);
        } else {
            self.tabs[target..=from].rotate_right(1);
        }
        Some(target)
    }

    /// Pins or unpins a tab, moving it to the boundary of the pinned region.
    pub fn set_pinned(&mut self, id: TabId, pinned: bool) -> Option<usize> {
        let from = self.index_of(id)?;
        if self.tabs[from].pinned == pinned {
            return Some(from);
        }
        let pinned_count = self.pinned_count();
        self.tabs[from].pinned = pinned;
        let target = if pinned {
            pinned_count
        } else {
            pinned_count - 1
        };
        if from < target {
            self.tabs[from..=target].rotate_left(1);
        } else if from > target {
            self.tabs[target..=from].rotate_right(1);
        }
        Some(target)
    }

    /// Neighbor of the active tab in strip order, wrapping around.
    pub fn neighbor(&self, forward: bool) -> Option<TabId> {
        let index = self.index_of(self.active?)?;
        let len = self.tabs.len();
        let next = if forward {
            (index + 1) % len
        } else {
            (index + len - 1) % len
        };
        Some(self.tabs[next].id)
    }

    /// Tab for Ctrl+1..Ctrl+9 (9 selects the last tab).
    pub fn by_number(&self, number: u8) -> Option<TabId> {
        match number {
            1..=8 => self.tabs.get(number as usize - 1).map(|t| t.id),
            9 => self.tabs.last().map(|t| t.id),
            _ => None,
        }
    }

    /// Missing targets are stale menu actions, never "close everything".
    pub fn others(&self, keep: TabId) -> Vec<TabId> {
        self.get(keep)
            .map(|tab| self.other_ids(tab).collect())
            .unwrap_or_default()
    }

    pub(crate) fn other_ids(&self, keep: &Tab) -> impl Iterator<Item = TabId> + '_ {
        let id = keep.id;
        self.tabs
            .iter()
            .filter(move |t| t.id != id && !t.pinned)
            .map(|t| t.id)
    }

    /// Unpinned tabs right of `id`.
    pub fn right_of(&self, id: TabId) -> Vec<TabId> {
        self.index_of(id)
            .map(|index| self.right_ids(index).collect())
            .unwrap_or_default()
    }

    pub(crate) fn right_ids(&self, index: usize) -> impl Iterator<Item = TabId> + '_ {
        self.tabs[index + 1..]
            .iter()
            .filter(|t| !t.pinned)
            .map(|t| t.id)
    }

    pub fn duplicates(&self, keep: TabId) -> Vec<TabId> {
        if self.tabs.len() < 2 {
            return Vec::new();
        }
        self.get(keep)
            .map(|tab| self.duplicate_ids(tab).collect())
            .unwrap_or_default()
    }

    /// The menu counts the same iterator the command collects. Visit the
    /// active tab and the menu target first. The remaining strip already
    /// has pinned tabs first. Preserve this order for reopening closed tabs.
    pub(crate) fn duplicate_ids<'a>(&'a self, keep: &'a Tab) -> impl Iterator<Item = TabId> + 'a {
        let active = self.active_id();
        let mut seen = std::collections::HashSet::with_capacity(self.len());
        self.active()
            .into_iter()
            .chain((Some(keep.id) != active).then_some(keep))
            .chain(
                self.tabs
                    .iter()
                    .filter(move |tab| Some(tab.id) != active && tab.id != keep.id),
            )
            .filter_map(move |tab| {
                // Ordinary anchors still share a page. Hash routers, mail
                // folders and spreadsheet sheet ids identify separate work.
                let key = match tab.url.split_once('#') {
                    Some((url, fragment)) => {
                        if !is_restorable(url) {
                            return None;
                        }
                        if fragment.contains(['/', '!', '?', '=', '&', '@', ':'])
                            || fragment.starts_with('-')
                        {
                            tab.url.as_str()
                        } else {
                            url
                        }
                    }
                    None => tab.url.as_str(),
                };
                let protected = tab.pinned
                    || tab.audible
                    || tab.capture != 0
                    || tab.loading
                    || matches!(
                        tab.input_check,
                        InputCheck::Unsaved | InputCheck::Pending { .. }
                    );
                (is_restorable(key) && !seen.insert((tab.context.as_str(), key)) && !protected)
                    .then_some(tab.id)
            })
    }

    /// Most recently used tab other than the active one (Ctrl+Tab target in
    /// MRU order is not used; this is for diagnostics and tests).
    pub fn mru(&self) -> &[TabId] {
        &self.mru
    }
}

/// Should a closed/saved tab with this URL be restorable?
pub fn is_restorable(url: &str) -> bool {
    !(url.is_empty() || url == "about:blank" || url == "velocity://newtab")
}

#[cfg(test)]
mod tests {
    #[test]
    fn late_cache_only_fills_missing_web_icons() {
        let mut strip = TabStrip::new();
        for url in [
            "https://first.example",
            "https://second.example",
            "velocity://newtab",
        ] {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, url);
            if url.contains("first") {
                tab.favicon = Some("live".into());
            }
            strip.insert(tab, InsertAt::End, false);
        }
        assert!(strip.fill_missing_favicons(|url| {
            assert_eq!(url, "https://second.example");
            Some("disk".into())
        }));
        assert!(!strip.fill_missing_favicons(|_| unreachable!()));
        assert_eq!(strip.tabs()[0].favicon.as_deref(), Some("live"));
        assert_eq!(strip.tabs()[1].favicon.as_deref(), Some("disk"));
        assert_eq!(strip.tabs()[2].favicon, None);
    }

    #[test]
    fn duplicates_are_the_repeats_of_a_page_the_tab_in_front_and_pinned_ones_stay() {
        let mut strip = TabStrip::new();
        let add = |strip: &mut TabStrip, url: &str, pinned: bool| {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, url);
            tab.pinned = pinned;
            strip.insert(tab, InsertAt::End, false);
            id
        };
        let a1 = add(&mut strip, "https://a.example/x", false);
        let b = add(&mut strip, "https://b.example/", false);
        let a2 = add(&mut strip, "https://a.example/x#top", false);
        let a3 = add(&mut strip, "https://a.example/x", true);
        let n1 = add(&mut strip, "velocity://newtab", false);
        let n2 = add(&mut strip, "velocity://newtab", false);
        let a4 = add(&mut strip, "https://a.example/x", false);
        strip.activate(a2);
        // The tab in front stays; the pinned one too; the others go.
        let mut gone = strip.duplicates(b);
        gone.sort();
        let mut want = vec![a1, a4];
        want.sort();
        assert_eq!(gone, want);
        let _ = (a3, n1, n2);
        // Without a tab of the set in front, the one asked for stays.
        strip.activate(b);
        let mut gone = strip.duplicates(a4);
        gone.sort();
        let mut want = vec![a1, a2];
        want.sort();
        assert_eq!(gone, want);
    }

    use super::*;

    #[test]
    fn a_tab_taken_to_another_window_keeps_its_id_and_is_not_a_closed_tab() {
        let mut first = TabStrip::new();
        let mut second = TabStrip::new();
        let a = first.allocate_id();
        let b = second.allocate_id();
        assert_ne!(a, b, "ids are unique across windows");
        first.insert(Tab::new(a, "https://example.com/"), InsertAt::End, true);
        let c = first.allocate_id();
        first.insert(Tab::new(c, "https://example.org/"), InsertAt::End, true);
        let taken = first.take(c).unwrap();
        assert_eq!(taken.closed.id, c);
        assert_eq!(first.active_id(), Some(a));
        assert_eq!(first.closed().count(), 0);
        second.insert(taken.closed, InsertAt::End, true);
        assert_eq!(second.active_id(), Some(c));
        assert_ne!(second.allocate_id(), c);
    }

    fn strip_with(n: usize) -> (TabStrip, Vec<TabId>) {
        let mut strip = TabStrip::new();
        let mut ids = Vec::new();
        for i in 0..n {
            let id = strip.allocate_id();
            strip.insert(
                Tab::new(id, format!("https://site{i}.example/")),
                InsertAt::End,
                i == 0,
            );
            ids.push(id);
        }
        (strip, ids)
    }

    #[test]
    fn idle_time_starts_when_leaving_a_long_running_foreground_tab() {
        use lifecycle::{
            decide, under_pressure, LifecycleAction::*, LifecyclePolicy, TabActivity,
            PRESSURE_IDLE_MS,
        };

        let (mut strip, ids) = strip_with(3);
        strip.get_mut(ids[0]).unwrap().state = TabState::Live;
        strip.get_mut(ids[1]).unwrap().input_check = InputCheck::Pending { since_ms: 500 };
        let untouched = strip.get(ids[2]).unwrap().last_active_ms;
        assert!(strip.activate_at(ids[0], 1000));
        assert!(!strip.activate_at(999, 2000));
        assert_eq!(strip.get(ids[0]).unwrap().last_active_ms, 1000);
        let left = 3 * 60 * 60_000;
        assert!(strip.activate_at(ids[1], left));
        assert_eq!(
            strip.get(ids[1]).unwrap().input_check,
            InputCheck::Unchecked
        );
        assert_eq!(strip.get(ids[2]).unwrap().last_active_ms, untouched);

        let tab = strip.get(ids[0]).unwrap();
        let policy = LifecyclePolicy {
            sleep_minutes: 15,
            discard_minutes: 120,
            can_suspend: true,
        };
        let idle = TabActivity::default();
        assert_eq!(decide(policy, tab, idle, left + 15 * 60_000 - 1), Keep);
        assert_eq!(decide(policy, tab, idle, left + 15 * 60_000), CheckInput);
        assert_eq!(
            under_pressure(policy, tab, idle, left + PRESSURE_IDLE_MS - 1),
            Keep
        );
        assert_eq!(
            under_pressure(policy, tab, idle, left + PRESSURE_IDLE_MS),
            CheckInput
        );
    }

    #[test]
    fn stale_menu_cannot_close_unrelated_tabs() {
        let (mut strip, ids) = strip_with(4);
        strip.get_mut(ids[1]).unwrap().url = strip.get(ids[0]).unwrap().url.clone();
        strip.close(ids[2], 400).unwrap();
        assert_eq!(strip.duplicates(ids[0]), vec![ids[1]]);
        assert!(strip.others(ids[2]).is_empty());
        assert!(strip.right_of(ids[2]).is_empty());
        assert!(strip.duplicates(ids[2]).is_empty());
    }

    #[test]
    fn duplicate_cleanup_preserves_distinct_work_and_network_contexts() {
        let (mut strip, ids) = strip_with(10);
        strip.activate(ids[0]);
        for tab in &mut strip.tabs {
            tab.url = "https://app.example/".into();
        }
        strip.get_mut(ids[1]).unwrap().context = "proxy:11".into();
        strip.get_mut(ids[2]).unwrap().url.push_str("#/inbox");
        strip.get_mut(ids[3]).unwrap().url.push_str("#/sent");
        strip.get_mut(ids[4]).unwrap().url.push_str("#gid=42");
        strip.get_mut(ids[5]).unwrap().input_check = InputCheck::Unsaved;
        strip.get_mut(ids[6]).unwrap().audible = true;
        strip.get_mut(ids[7]).unwrap().input_check = InputCheck::Pending { since_ms: 10 };
        strip.get_mut(ids[8]).unwrap().url.push_str("#/inbox");
        assert_eq!(strip.duplicates(ids[0]), [ids[8], ids[9]]);
    }

    #[test]
    fn duplicate_matching_skips_placeholder_pages_even_with_fragments() {
        let (mut strip, ids) = strip_with(6);
        for (tab, url) in strip.tabs.iter_mut().zip([
            "about:blank#1",
            "about:blank#2",
            "velocity://newtab#1",
            "velocity://newtab#2",
            "https://example.org/a#1",
            "https://example.org/a#2",
        ]) {
            tab.url = url.into();
        }
        assert_eq!(strip.duplicates(ids[0]), vec![ids[5]]);
    }

    #[test]
    fn duplicate_matching_keeps_the_active_and_pinned_copy() {
        let (mut strip, ids) = strip_with(4);
        strip.set_pinned(ids[1], true);
        let url = strip.get(ids[0]).unwrap().url.clone();
        strip.get_mut(ids[1]).unwrap().url = url.clone();
        assert!(strip.duplicates(ids[0]).is_empty());
        strip.get_mut(ids[2]).unwrap().url = format!("{url}#fragment");
        assert_eq!(strip.duplicates(ids[2]), vec![ids[2]]);
        strip.activate(ids[3]);
        assert_eq!(strip.duplicates(ids[2]), vec![ids[0]]);
    }

    #[test]
    fn measure_duplicate_selection() {
        for n in [1, 10, 20, 50, 100, 500] {
            let (mut strip, ids) = strip_with(n);
            for (i, tab) in strip.tabs.iter_mut().enumerate() {
                tab.url = format!("https://example.org/{}#{i}", i / 2);
            }
            strip.activate(ids[n / 2]);
            let iterations = if n < 100 { 200 } else { 20 };
            let started = std::time::Instant::now();
            for _ in 0..iterations {
                let found = std::hint::black_box(&strip).duplicates(ids[n - 1]);
                assert_eq!(found.len(), n / 2);
            }
            eprintln!(
                "{n} tabs: {} ns/selection",
                started.elapsed().as_nanos() / iterations
            );
        }
    }

    #[test]
    fn first_tab_becomes_active() {
        let mut strip = TabStrip::new();
        let id = strip.allocate_id();
        strip.insert(Tab::new(id, "https://a.example/"), InsertAt::End, false);
        assert_eq!(strip.active_id(), Some(id));
    }

    #[test]
    fn insert_positions() {
        let (mut strip, ids) = strip_with(3);
        strip.activate(ids[0]);
        let a = strip.allocate_id();
        strip.insert(
            Tab::new(a, "https://a.example/"),
            InsertAt::AfterActive,
            false,
        );
        assert_eq!(strip.ids(), vec![ids[0], a, ids[1], ids[2]]);
        let b = strip.allocate_id();
        strip.insert(Tab::new(b, "https://b.example/"), InsertAt::Index(99), true);
        assert_eq!(strip.ids().last(), Some(&b));
        assert_eq!(strip.active_id(), Some(b));
    }

    #[test]
    fn children_group_after_opener_in_open_order() {
        let (mut strip, ids) = strip_with(3);
        let mut children = Vec::new();
        for _ in 0..3 {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, "https://child.example/");
            tab.opener = Some(ids[0]);
            strip.insert(tab, InsertAt::AfterOpener(ids[0]), false);
            children.push(id);
        }
        assert_eq!(
            strip.ids(),
            vec![
                ids[0],
                children[0],
                children[1],
                children[2],
                ids[1],
                ids[2]
            ]
        );
    }

    #[test]
    fn closing_active_tab_selects_right_then_left() {
        let (mut strip, ids) = strip_with(3);
        strip.activate(ids[1]);
        let outcome = strip.close(ids[1], 1).unwrap();
        assert_eq!(outcome.activated, Some(ids[2]));
        let outcome = strip.close(ids[2], 2).unwrap();
        assert_eq!(outcome.activated, Some(ids[0]));
        let outcome = strip.close(ids[0], 3).unwrap();
        assert_eq!(outcome.activated, None);
        assert!(strip.is_empty());
        assert_eq!(strip.active_id(), None);
    }

    #[test]
    fn closing_child_returns_to_opener() {
        let (mut strip, ids) = strip_with(3);
        strip.activate(ids[0]);
        let child = strip.allocate_id();
        let mut tab = Tab::new(child, "https://child.example/");
        tab.opener = Some(ids[0]);
        strip.insert(tab, InsertAt::End, true);
        let outcome = strip.close(child, 1).unwrap();
        assert_eq!(outcome.activated, Some(ids[0]));
    }

    #[test]
    fn closing_inactive_tab_keeps_active() {
        let (mut strip, ids) = strip_with(3);
        strip.activate(ids[0]);
        let outcome = strip.close(ids[2], 1).unwrap();
        assert_eq!(outcome.activated, None);
        assert_eq!(strip.active_id(), Some(ids[0]));
        assert!(strip.close(9999, 1).is_none());
    }

    #[test]
    fn append_in_empty_pinned_and_mixed_strips_keeps_the_boundary() {
        let mut strip = TabStrip::new();
        let mut append = |pinned| {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, "https://example.com");
            tab.pinned = pinned;
            (id, strip.insert(tab, InsertAt::End, false))
        };
        let (first, index) = append(true);
        assert_eq!(index, 0);
        let (second, index) = append(true);
        assert_eq!(index, 1);
        let (plain, index) = append(false);
        assert_eq!(index, 2);
        let (third, index) = append(true);
        assert_eq!(index, 2);
        let (last, index) = append(false);
        assert_eq!(index, 4);
        assert_eq!(strip.ids(), [first, second, third, plain, last]);
        assert_eq!(strip.active_id(), Some(first));
    }

    #[test]
    fn pinned_tabs_stay_in_front() {
        let (mut strip, ids) = strip_with(4);
        assert_eq!(strip.set_pinned(ids[2], true), Some(0));
        assert_eq!(strip.ids(), vec![ids[2], ids[0], ids[1], ids[3]]);
        // Unpinned tab cannot be moved in front of a pinned one.
        assert_eq!(strip.move_tab(ids[3], 0), Some(1));
        assert_eq!(strip.ids(), vec![ids[2], ids[3], ids[0], ids[1]]);
        // Pinned tab cannot leave the pinned region.
        assert_eq!(strip.move_tab(ids[2], 3), Some(0));
        // A new unpinned tab inserted at index 0 lands after the pinned ones.
        let n = strip.allocate_id();
        assert_eq!(
            strip.insert(Tab::new(n, "https://n.example/"), InsertAt::Index(0), false),
            1
        );
        // Unpinning moves the tab to the start of the unpinned region.
        assert_eq!(strip.set_pinned(ids[2], false), Some(0));
        assert!(strip.tabs().iter().all(|t| !t.pinned));
    }

    #[test]
    fn move_tab_reorders() {
        let (mut strip, ids) = strip_with(4);
        assert_eq!(strip.move_tab(ids[0], 2), Some(2));
        assert_eq!(strip.ids(), vec![ids[1], ids[2], ids[0], ids[3]]);
        assert_eq!(strip.move_tab(ids[3], 0), Some(0));
        assert_eq!(strip.ids(), vec![ids[3], ids[1], ids[2], ids[0]]);
        assert_eq!(strip.move_tab(ids[1], 99), Some(3));
    }

    #[test]
    fn neighbors_wrap() {
        let (mut strip, ids) = strip_with(3);
        strip.activate(ids[2]);
        assert_eq!(strip.neighbor(true), Some(ids[0]));
        strip.activate(ids[0]);
        assert_eq!(strip.neighbor(false), Some(ids[2]));
        assert_eq!(strip.neighbor(true), Some(ids[1]));
    }

    #[test]
    fn number_shortcuts() {
        let (strip, ids) = strip_with(10);
        assert_eq!(strip.by_number(1), Some(ids[0]));
        assert_eq!(strip.by_number(8), Some(ids[7]));
        assert_eq!(strip.by_number(9), Some(ids[9]));
        assert_eq!(strip.by_number(0), None);
        let (strip, _) = strip_with(2);
        assert_eq!(strip.by_number(5), None);
    }

    #[test]
    fn closed_selection_tracks_identical_urls_after_another_close() {
        let (mut strip, ids) = strip_with(3);
        strip.get_mut(ids[1]).unwrap().url = strip.get(ids[0]).unwrap().url.clone();
        strip.close(ids[0], 42).unwrap();
        let key = strip.closed_entries().next().unwrap().0;
        strip.close(ids[1], 42).unwrap();
        assert_eq!(strip.closed_position(key), Some(1));
        strip.take_closed(1).unwrap();
        assert_eq!(strip.closed_position(key), None);
        strip.clear_closed();
        strip.close(ids[2], 42).unwrap();
        assert_eq!(strip.closed_position(key), None);
    }

    #[test]
    fn moving_a_tab_preserves_even_a_full_closed_list() {
        let (mut strip, ids) = strip_with(CLOSED_TABS_LIMIT + 2);
        for id in &ids[..CLOSED_TABS_LIMIT] {
            strip.close(*id, 1).unwrap();
        }
        let previous: Vec<_> = strip.closed().cloned().collect();
        strip.take(ids[CLOSED_TABS_LIMIT]).unwrap();
        assert_eq!(strip.closed().cloned().collect::<Vec<_>>(), previous);
    }

    #[test]
    fn closed_tabs_are_remembered_and_capped() {
        let (mut strip, ids) = strip_with(CLOSED_TABS_LIMIT + 10);
        for (i, id) in ids.iter().enumerate().skip(1) {
            strip.close(*id, i as i64);
        }
        assert_eq!(strip.closed().count(), CLOSED_TABS_LIMIT);
        let last = strip.pop_closed().unwrap();
        assert_eq!(last.url, format!("https://site{}.example/", ids.len() - 1));
        assert_eq!(strip.closed().count(), CLOSED_TABS_LIMIT - 1);
        // One chosen from the list: the second closed last.
        let second = strip.closed().nth(1).unwrap().url.clone();
        assert_eq!(strip.take_closed(1).unwrap().url, second);
        assert_eq!(strip.closed().count(), CLOSED_TABS_LIMIT - 2);
        assert!(strip.take_closed(CLOSED_TABS_LIMIT).is_none());
    }

    #[test]
    fn blank_and_newtab_are_not_remembered() {
        let mut strip = TabStrip::new();
        for url in ["velocity://newtab", "about:blank", ""] {
            let id = strip.allocate_id();
            strip.insert(Tab::new(id, url), InsertAt::End, true);
            strip.close(id, 1);
        }
        assert_eq!(strip.closed().count(), 0);
    }

    #[test]
    fn close_others_and_right_skip_pinned() {
        let (mut strip, ids) = strip_with(5);
        strip.set_pinned(ids[4], true);
        // order: [4*, 0, 1, 2, 3]
        assert_eq!(strip.others(ids[1]), vec![ids[0], ids[2], ids[3]]);
        assert_eq!(strip.right_of(ids[1]), vec![ids[2], ids[3]]);
        assert_eq!(strip.right_of(ids[4]), vec![ids[0], ids[1], ids[2], ids[3]]);
    }

    #[test]
    fn closing_opener_clears_children_links() {
        let (mut strip, ids) = strip_with(2);
        strip.get_mut(ids[1]).unwrap().opener = Some(ids[0]);
        strip.close(ids[0], 1);
        assert_eq!(strip.get(ids[1]).unwrap().opener, None);
    }

    #[test]
    fn proxy_context_parsing() {
        let mut tab = Tab::new(1, "https://a.example/");
        assert_eq!(tab.proxy_id(), None);
        tab.context = "proxy:42".into();
        assert_eq!(tab.proxy_id(), Some(42));
        for invalid in ["proxy:", "proxy:0", "proxy:+42", "proxy:-1", "proxy:x"] {
            tab.context = invalid.into();
            assert_eq!(tab.proxy_id(), None, "{invalid}");
        }
    }

    #[test]
    fn ids_never_repeat() {
        let mut strip = TabStrip::new();
        let a = strip.allocate_id();
        strip.insert(Tab::new(a, "https://a.example/"), InsertAt::End, true);
        strip.close(a, 1);
        let b = strip.allocate_id();
        assert_ne!(a, b);
        // Inserting a tab with an externally chosen id bumps the allocator.
        strip.insert(Tab::new(100, "https://x.example/"), InsertAt::End, true);
        assert!(strip.allocate_id() > 100);
    }

    #[test]
    fn allocate_id_is_unique_across_threads() {
        let handles: Vec<_> = (0..4)
            .map(|_| {
                std::thread::spawn(|| {
                    let mut strip = TabStrip::new();
                    (0..250).map(|_| strip.allocate_id()).collect::<Vec<_>>()
                })
            })
            .collect();
        let mut all = std::collections::HashSet::with_capacity(1000);
        for handle in handles {
            for id in handle.join().unwrap() {
                assert!(all.insert(id), "duplicate tab id {id}");
            }
        }
        assert_eq!(all.len(), 1000);
    }

    #[test]
    fn two_hundred_tab_strip_preserves_invariants_across_pin_move_and_close() {
        let (mut strip, ids) = strip_with(200);
        // Pin 20 tabs scattered across the strip, keeping boundary invariant.
        for i in (0..200).step_by(10) {
            let idx = strip.set_pinned(ids[i], true).unwrap();
            assert_eq!(idx, i / 10);
        }
        assert_eq!(strip.pinned_count(), 20);
        assert!(strip.tabs()[..20].iter().all(|t| t.pinned));
        assert!(strip.tabs()[20..].iter().all(|t| !t.pinned));

        // No-op moves and pinned/unpinned clamping.
        assert_eq!(strip.move_tab(ids[0], 0), Some(0));
        assert_eq!(strip.move_tab(ids[0], 199), Some(19));
        assert_eq!(strip.move_tab(ids[1], 0), Some(20));
        assert_eq!(strip.move_tab(ids[1], 20), Some(20));

        // Already-at-boundary pin/unpin flips in place without shifting.
        let last_pinned = strip.tabs()[19].id;
        assert_eq!(strip.set_pinned(last_pinned, false), Some(19));
        assert_eq!(strip.pinned_count(), 19);
        assert_eq!(strip.set_pinned(last_pinned, true), Some(19));
        assert_eq!(strip.pinned_count(), 20);

        // Close others skips all 20 pinned tabs and the kept tab.
        let keep = ids[51];
        let others = strip.others(keep);
        assert_eq!(others.len(), 179);
        assert!(!others.contains(&keep));

        // Unpin every pinned tab and verify order stays strictly consistent.
        for i in (0..200).step_by(10) {
            assert!(strip.set_pinned(ids[i], false).is_some());
        }
        assert_eq!(strip.pinned_count(), 0);
        assert_eq!(strip.len(), 200);

        // Closing 100 tabs caps closed history at CLOSED_TABS_LIMIT.
        for id in ids.iter().take(100) {
            strip.close(*id, 1000 + *id as i64).unwrap();
        }
        assert_eq!(strip.len(), 100);
        assert_eq!(strip.closed().count(), CLOSED_TABS_LIMIT);
        assert_eq!(strip.duplicates(999_999).len(), 0);
    }

    #[test]
    fn duplicate_detection_at_two_hundred_tabs_respects_containers_and_protection() {
        let (mut strip, ids) = strip_with(200);
        for (i, tab) in strip.tabs.iter_mut().enumerate() {
            let group = i % 20;
            tab.url = format!("https://group{group}.example/page");
            if i >= 100 {
                tab.url.push_str("#section");
            }
            if i % 40 == 0 {
                tab.pinned = true;
            }
            if i % 40 == 1 {
                tab.context = "proxy:7".into();
            }
            if i % 40 == 2 {
                tab.input_check = InputCheck::Unsaved;
            }
            if i % 40 == 3 {
                tab.loading = true;
            }
        }
        strip.activate(ids[4]);
        let dups = strip.duplicates(ids[4]);
        assert!(!dups.is_empty());
        assert!(!dups.contains(&ids[4]));
        for id in &dups {
            let tab = strip.get(*id).unwrap();
            assert!(!tab.pinned && !tab.loading && tab.input_check != InputCheck::Unsaved);
        }
    }

    #[test]
    fn two_hundred_fifty_six_tab_activate_close_and_mru_invariants() {
        let (mut strip, ids) = strip_with(256);
        // Visit every 4th tab and verify MRU has no duplicates and tracks timestamps.
        for (step, &id) in ids.iter().step_by(4).enumerate() {
            let now = 10_000 + step as i64 * 100;
            strip.get_mut(id).unwrap().input_check = InputCheck::Clean;
            assert!(strip.activate_at(id, now));
            assert_eq!(strip.get(id).unwrap().last_active_ms, now);
            assert_eq!(strip.get(id).unwrap().input_check, InputCheck::Unchecked);
        }
        let mru_set: std::collections::HashSet<TabId> = strip.mru().iter().copied().collect();
        assert_eq!(mru_set.len(), strip.mru().len());

        // Closing active tab returns to its opener when opener was the previous MRU tab.
        let opener = ids[12];
        assert!(strip.activate_at(opener, 50_000));
        let child_id = strip.allocate_id();
        let mut child = Tab::new(child_id, "https://child.example/");
        child.opener = Some(opener);
        strip.insert(child, InsertAt::AfterOpener(opener), true);
        assert_eq!(strip.active_id(), Some(child_id));
        let outcome = strip.close(child_id, 51_000).unwrap();
        assert_eq!(outcome.activated, Some(opener));
        assert!(!strip.mru().contains(&child_id));

        // Closing 100 tabs from the front never leaves stale IDs in MRU.
        for &id in &ids[..100] {
            strip.close(id, 60_000).unwrap();
        }
        assert_eq!(strip.len(), 156);
        for &id in strip.mru() {
            assert!(strip.get(id).is_some(), "stale MRU id {id}");
        }
        assert_eq!(strip.closed().count(), CLOSED_TABS_LIMIT);
    }
}
