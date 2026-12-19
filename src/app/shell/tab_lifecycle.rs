//! Background tab maintenance and system memory pressure.
use std::time::Instant;

use super::{App, WindowId, MEMORY_WARNING_GAP};
use crate::{
    storage::now_ms,
    tabs::{
        lifecycle::{self, LifecycleAction, LifecyclePolicy, PressureBatch},
        TabId, TabState,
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

    /// Applies the sleep/discard policy to background tabs.
    pub(super) fn housekeeping(&mut self, instant: Instant) {
        self.check_extension_bridges();
        let policy = self.lifecycle_policy();
        // A disabled timer policy cannot act on any tab. Keep the
        // extension bridge and view routing maintenance independent of it.
        if !self.core.memory_short && (policy.sleep_minutes != 0 || policy.discard_minutes != 0) {
            let now = now_ms();
            let candidates = self.windows.iter().flat_map(|(&window, win)| {
                win.strip.tabs().iter().filter_map(move |tab| {
                    let action =
                        lifecycle::decide_with_activity(policy, tab, now, || win.tab_activity(tab));
                    (action != LifecycleAction::Keep).then_some((window, tab.id))
                })
            });
            self.tab_work.schedule(instant, candidates);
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

    pub(super) fn apply_tab_timers(&mut self, instant: Instant) {
        let policy = self.lifecycle_policy();
        if self.core.memory_short || (policy.sleep_minutes == 0 && policy.discard_minutes == 0) {
            self.tab_work.cancel();
            return;
        }
        let now = now_ms();
        for (window, id) in self.tab_work.take_due(instant) {
            let Some(win) = self.windows.get_mut(&window) else {
                continue;
            };
            let Some(tab) = win.strip.get(id) else {
                continue;
            };
            // A tab can be activated, start a call, or gain a draft while queued.
            match lifecycle::decide_with_activity(policy, tab, now, || win.tab_activity(tab)) {
                LifecycleAction::Keep => {}
                LifecycleAction::CheckInput => win.check_input(&self.core, id),
                LifecycleAction::Sleep => {
                    win.sleep_tab(&mut self.core, id);
                }
                LifecycleAction::Discard => {
                    win.discard_tab(&mut self.core, id);
                }
            }
        }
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
        // The tab to unload: left the longest ago, of all windows.
        let mut oldest: Option<(i64, WindowId, TabId)> = None;
        let mut pending = PressureBatch::new();
        for (&window_id, win) in &self.windows {
            for tab in win.strip.tabs() {
                if !matches!(tab.state, TabState::Live | TabState::Sleeping) {
                    continue;
                }
                match lifecycle::under_pressure_with_activity(policy, tab, now, || {
                    win.tab_activity(tab)
                }) {
                    LifecycleAction::Keep => {}
                    LifecycleAction::Discard => {
                        if oldest.is_none_or(|(time, _, _)| tab.last_active_ms < time) {
                            oldest = Some((tab.last_active_ms, window_id, tab.id));
                        }
                    }
                    LifecycleAction::CheckInput => {
                        pending.push(tab.last_active_ms, (window_id, tab.id, false))
                    }
                    LifecycleAction::Sleep => {
                        pending.push(tab.last_active_ms, (window_id, tab.id, true))
                    }
                }
            }
        }
        for (window_id, tab, sleep) in pending.actions() {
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
