//! Background tab lifecycle policy: when an inactive tab is put to sleep
//! (suspended) or discarded (its WebView destroyed and reloaded on demand).
//!
//! The policy is deliberately conservative: saving memory must never break
//! what the user is doing. A tab is left alone when it is active, loading,
//! playing audio, pinned, downloading, or showing a page whose state cannot
//! be recreated by a reload.

use super::{Tab, TabState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleAction {
    Keep,
    /// Suspend the WebView (WebView2 `TrySuspend`): scripts stop, memory is
    /// trimmed, the page stays as it is and resumes instantly.
    Sleep,
    /// Destroy the WebView; the tab reloads its URL when activated.
    Discard,
}

#[derive(Clone, Copy, Debug)]
pub struct LifecyclePolicy {
    /// Minutes of inactivity before sleeping (0 = never).
    pub sleep_minutes: u32,
    /// Minutes of inactivity before discarding (0 = never).
    pub discard_minutes: u32,
}

/// Facts about a tab the model itself does not know.
#[derive(Clone, Copy, Debug, Default)]
pub struct TabActivity {
    pub is_active: bool,
    pub has_active_download: bool,
    /// The tab captures camera/microphone/screen or holds an open connection
    /// the user depends on (reported by the WebView layer when available).
    pub is_capturing: bool,
}

pub fn decide(
    policy: LifecyclePolicy,
    tab: &Tab,
    activity: TabActivity,
    now_ms: i64,
) -> LifecycleAction {
    if activity.is_active
        || activity.has_active_download
        || activity.is_capturing
        || tab.loading
        || tab.audible
        || tab.pinned
    {
        return LifecycleAction::Keep;
    }
    if !matches!(tab.state, TabState::Live | TabState::Sleeping) {
        return LifecycleAction::Keep;
    }
    // A tab that was never activated (opened in the background) is measured
    // from its creation, which the caller records in `last_active_ms`.
    let idle_ms = now_ms.saturating_sub(tab.last_active_ms).max(0);
    let minutes = |m: u32| i64::from(m) * 60_000;

    // Internal pages (`velocity://…`) hold no network connections and no
    // state a reload cannot recreate - settings are saved as they change -
    // and they reload instantly. So their renderer is freed as soon as the
    // tab would otherwise be slept (whichever timer comes first), sooner
    // than the discard timer that web pages wait for.
    let internal = tab.url.starts_with("velocity://");
    let discard_at = if internal {
        match (policy.sleep_minutes, policy.discard_minutes) {
            (0, 0) => 0,
            (0, d) => d,
            (s, 0) => s,
            (s, d) => s.min(d),
        }
    } else {
        policy.discard_minutes
    };
    if discard_at > 0 && idle_ms >= minutes(discard_at) {
        // POST results and similar web pages cannot be recreated by a
        // reload, but the model cannot tell; discarding is still what every
        // mainstream browser does after long inactivity, and it is
        // user-configurable.
        return LifecycleAction::Discard;
    }
    if !internal
        && tab.state == TabState::Live
        && policy.sleep_minutes > 0
        && idle_ms >= minutes(policy.sleep_minutes)
    {
        return LifecycleAction::Sleep;
    }
    LifecycleAction::Keep
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: LifecyclePolicy = LifecyclePolicy {
        sleep_minutes: 15,
        discard_minutes: 120,
    };
    const MIN: i64 = 60_000;

    fn live_tab() -> Tab {
        let mut tab = Tab::new(1, "https://example.com/");
        tab.state = TabState::Live;
        tab.last_active_ms = 0;
        tab
    }

    fn idle() -> TabActivity {
        TabActivity::default()
    }

    #[test]
    fn fresh_tabs_are_kept() {
        assert_eq!(
            decide(POLICY, &live_tab(), idle(), 5 * MIN),
            LifecycleAction::Keep
        );
    }

    #[test]
    fn idle_tabs_sleep_then_discard() {
        assert_eq!(
            decide(POLICY, &live_tab(), idle(), 15 * MIN),
            LifecycleAction::Sleep
        );
        assert_eq!(
            decide(POLICY, &live_tab(), idle(), 119 * MIN),
            LifecycleAction::Sleep
        );
        assert_eq!(
            decide(POLICY, &live_tab(), idle(), 120 * MIN),
            LifecycleAction::Discard
        );
        let mut sleeping = live_tab();
        sleeping.state = TabState::Sleeping;
        assert_eq!(
            decide(POLICY, &sleeping, idle(), 60 * MIN),
            LifecycleAction::Keep
        );
        assert_eq!(
            decide(POLICY, &sleeping, idle(), 121 * MIN),
            LifecycleAction::Discard
        );
    }

    #[test]
    fn idle_internal_pages_free_their_renderer_at_the_sleep_mark() {
        let mut tab = live_tab();
        tab.url = "velocity://newtab".into();
        // Before the sleep mark it is kept.
        assert_eq!(
            decide(POLICY, &tab, idle(), 14 * MIN),
            LifecycleAction::Keep
        );
        // At the sleep mark an internal page is discarded (not slept): its
        // renderer is freed far sooner than the 120-minute discard timer,
        // and it reloads instantly when shown again.
        assert_eq!(
            decide(POLICY, &tab, idle(), 15 * MIN),
            LifecycleAction::Discard
        );
        // With sleeping turned off it falls back to the discard timer.
        let discard_only = LifecyclePolicy {
            sleep_minutes: 0,
            discard_minutes: 30,
        };
        assert_eq!(
            decide(discard_only, &tab, idle(), 29 * MIN),
            LifecycleAction::Keep
        );
        assert_eq!(
            decide(discard_only, &tab, idle(), 30 * MIN),
            LifecycleAction::Discard
        );
        // A web page still sleeps first and is discarded only later.
        assert_eq!(
            decide(POLICY, &live_tab(), idle(), 15 * MIN),
            LifecycleAction::Sleep
        );
    }

    #[test]
    fn protected_tabs_are_never_touched() {
        let far_future = 10_000 * MIN;
        let active = TabActivity {
            is_active: true,
            ..Default::default()
        };
        assert_eq!(
            decide(POLICY, &live_tab(), active, far_future),
            LifecycleAction::Keep
        );

        let downloading = TabActivity {
            has_active_download: true,
            ..Default::default()
        };
        assert_eq!(
            decide(POLICY, &live_tab(), downloading, far_future),
            LifecycleAction::Keep
        );

        let capturing = TabActivity {
            is_capturing: true,
            ..Default::default()
        };
        assert_eq!(
            decide(POLICY, &live_tab(), capturing, far_future),
            LifecycleAction::Keep
        );

        let mut audible = live_tab();
        audible.audible = true;
        assert_eq!(
            decide(POLICY, &audible, idle(), far_future),
            LifecycleAction::Keep
        );

        let mut pinned = live_tab();
        pinned.pinned = true;
        assert_eq!(
            decide(POLICY, &pinned, idle(), far_future),
            LifecycleAction::Keep
        );

        let mut loading = live_tab();
        loading.loading = true;
        assert_eq!(
            decide(POLICY, &loading, idle(), far_future),
            LifecycleAction::Keep
        );
    }

    #[test]
    fn unloaded_and_crashed_tabs_have_nothing_to_free() {
        let mut tab = live_tab();
        tab.state = TabState::Unloaded;
        assert_eq!(
            decide(POLICY, &tab, idle(), 10_000 * MIN),
            LifecycleAction::Keep
        );
        tab.state = TabState::Crashed;
        assert_eq!(
            decide(POLICY, &tab, idle(), 10_000 * MIN),
            LifecycleAction::Keep
        );
    }

    #[test]
    fn zero_disables_each_stage() {
        let never = LifecyclePolicy {
            sleep_minutes: 0,
            discard_minutes: 0,
        };
        assert_eq!(
            decide(never, &live_tab(), idle(), 10_000 * MIN),
            LifecycleAction::Keep
        );
        let sleep_only = LifecyclePolicy {
            sleep_minutes: 5,
            discard_minutes: 0,
        };
        assert_eq!(
            decide(sleep_only, &live_tab(), idle(), 10_000 * MIN),
            LifecycleAction::Sleep
        );
        let discard_only = LifecyclePolicy {
            sleep_minutes: 0,
            discard_minutes: 30,
        };
        assert_eq!(
            decide(discard_only, &live_tab(), idle(), 29 * MIN),
            LifecycleAction::Keep
        );
        assert_eq!(
            decide(discard_only, &live_tab(), idle(), 30 * MIN),
            LifecycleAction::Discard
        );
    }

    #[test]
    fn clock_going_backwards_is_harmless() {
        let mut tab = live_tab();
        tab.last_active_ms = 1_000_000;
        assert_eq!(decide(POLICY, &tab, idle(), 0), LifecycleAction::Keep);
    }
}
