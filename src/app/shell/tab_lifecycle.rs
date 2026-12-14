//! Background tab maintenance and system memory pressure.
use std::time::Instant;

use super::{App, BrowserWindow, WindowId, MEMORY_WARNING_GAP};
use crate::{
    storage::now_ms,
    tabs::{
        lifecycle::{self, LifecycleAction, LifecyclePolicy, TabActivity},
        Tab, TabId, TabState,
    },
};

impl App {
    fn lifecycle_policy(&self) -> LifecyclePolicy {
        LifecyclePolicy {
            sleep_minutes: self.core.settings.tab_sleep_minutes,
            discard_minutes: self.core.settings.tab_discard_minutes,
            can_suspend: crate::webview::CAN_SUSPEND,
        }
    }

    /// What the lifecycle policy is to know of a tab of `win` beyond the
    /// tab itself.
    fn tab_activity(win: &BrowserWindow, tab: &Tab) -> TabActivity {
        TabActivity {
            is_active: win.strip.active_id() == Some(tab.id),
            has_active_download: win
                .view(tab.id)
                .map(|v| v.has_active_downloads())
                .unwrap_or(false),
            // Only active media access prevents unloading a background tab.
            is_capturing: win.nav.get(&tab.id).is_some_and(|meta| meta.media_capture),
        }
    }

    /// Applies the sleep/discard policy to background tabs.
    pub(super) fn housekeeping(&mut self) {
        self.check_extension_bridges();
        let policy = self.lifecycle_policy();
        let now = now_ms();
        // Reuse storage between windows. The common all-keep pass allocates nothing.
        let mut decisions = Vec::new();
        for win in self.windows.values_mut() {
            for tab in win.strip.tabs() {
                if !matches!(tab.state, TabState::Live | TabState::Sleeping) {
                    continue;
                }
                let decision = lifecycle::decide(policy, tab, Self::tab_activity(win, tab), now);
                if decision != LifecycleAction::Keep {
                    decisions.push((tab.id, decision));
                }
            }
            for (tab, decision) in decisions.drain(..) {
                match decision {
                    LifecycleAction::Keep => {}
                    LifecycleAction::CheckInput => {
                        win.check_input(&self.core, tab);
                    }
                    LifecycleAction::Sleep => {
                        win.sleep_tab(&mut self.core, tab);
                    }
                    LifecycleAction::Discard => {
                        win.discard_tab(&mut self.core, tab);
                    }
                }
            }
        }
        // Moved views can outlive their tabs while a download finishes.
        // Keep routing their callbacks until the detached view is gone too.
        self.core.view_windows.retain(|view, window| {
            self.windows
                .get(window)
                .and_then(|win| win.view_by_id(*view))
                .is_some()
        });
    }

    /// While the system is short of memory: background tabs left a while
    /// ago are put to sleep (each page is asked about typed input first),
    /// and of those asleep long enough, the one left the longest ago is
    /// unloaded - one each pass, the memory looked at again before the
    /// next. Sleep lets the system take a page's memory when it needs it;
    /// unloading gives it back at once (docs/PERFORMANCE.md). What may
    /// happen to a tab is `lifecycle::under_pressure`. Returns whether the
    /// memory is short.
    pub(crate) fn relieve_memory(&mut self) -> bool {
        let Some(memory) = self.core.system_memory() else {
            return false;
        };
        let short = if self.core.memory_short {
            crate::performance::memory::still_short(memory)
        } else {
            crate::performance::memory::is_short(memory)
        };
        if short != self.core.memory_short {
            self.core.memory_short = short;
            let warn = short
                && self
                    .core
                    .memory_warned_at
                    .is_none_or(|at| at.elapsed() >= MEMORY_WARNING_GAP);
            if warn {
                self.core.memory_warned_at = Some(Instant::now());
                tracing::warn!(
                    available_mb = memory.available_mb,
                    total_mb = memory.total_mb,
                    commit_available_mb = memory.commit_available_mb,
                    commit_limit_mb = memory.commit_limit_mb,
                    "the system is short of memory: background tabs are put to sleep and unloaded"
                );
            } else if short {
                tracing::info!(
                    available_mb = memory.available_mb,
                    total_mb = memory.total_mb,
                    "the system is short of memory again"
                );
            } else {
                tracing::info!(
                    available_mb = memory.available_mb,
                    total_mb = memory.total_mb,
                    "the system has memory again"
                );
            }
        }
        if !short {
            return false;
        }
        let policy = self.lifecycle_policy();
        let now = now_ms();
        // Limit how many background renderers are woken for input probes /
        // sleep in one pass so a 50-100 tab session on a 4-8 GB machine does
        // not cause a swap/IPC storm while relieving memory.
        const MAX_PRESSURE_ACTIONS_PER_PASS: usize = 8;
        // The tab to unload: left the longest ago, of all windows.
        let mut oldest: Option<(i64, WindowId, TabId)> = None;
        let mut pending: Vec<(i64, WindowId, TabId, bool)> = Vec::new();
        for (&window_id, win) in &self.windows {
            for tab in win.strip.tabs() {
                if !matches!(tab.state, TabState::Live | TabState::Sleeping) {
                    continue;
                }
                let activity = Self::tab_activity(win, tab);
                match lifecycle::under_pressure(policy, tab, activity, now) {
                    LifecycleAction::Keep => {}
                    LifecycleAction::Discard => {
                        if oldest.is_none_or(|(time, _, _)| tab.last_active_ms < time) {
                            oldest = Some((tab.last_active_ms, window_id, tab.id));
                        }
                    }
                    LifecycleAction::CheckInput => {
                        pending.push((tab.last_active_ms, window_id, tab.id, false))
                    }
                    LifecycleAction::Sleep => {
                        pending.push((tab.last_active_ms, window_id, tab.id, true))
                    }
                }
            }
        }
        if pending.len() > MAX_PRESSURE_ACTIONS_PER_PASS {
            pending.sort_by_key(|(last_active_ms, _, _, _)| *last_active_ms);
            pending.truncate(MAX_PRESSURE_ACTIONS_PER_PASS);
        }
        for (_, window_id, tab, sleep) in pending {
            if let Some(win) = self.windows.get_mut(&window_id) {
                if sleep {
                    win.sleep_tab(&mut self.core, tab);
                } else {
                    win.check_input(&self.core, tab);
                }
            }
        }
        if let Some((_, window_id, tab)) = oldest {
            let unloaded = self
                .windows
                .get_mut(&window_id)
                .is_some_and(|win| win.discard_tab(&mut self.core, tab));
            if unloaded {
                self.core.metrics.count_tab_unloaded_for_memory();
                tracing::info!(
                    tab,
                    available_mb = memory.available_mb,
                    "a background tab was unloaded: the system is short of memory"
                );
            }
        }
        true
    }
}
