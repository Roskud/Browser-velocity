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
    /// Whether the tab captures camera/microphone/screen, or holds some
    /// other open connection the user depends on. The engine reports no
    /// capture as such: `App::housekeeping` sets it for a page that asked
    /// for the camera or the microphone (a call, a recording), until the
    /// tab's next page. A sustained in-page transfer that is not a WebView2
    /// download (a page's own `fetch`/`XHR` upload, for instance) still has
    /// no detector here; see the floor below that stands in for one.
    pub is_capturing: bool,
}

pub fn decide(
    policy: LifecyclePolicy,
    tab: &Tab,
    activity: TabActivity,
    now_ms: i64,
) -> LifecycleAction {
    // Sound a few minutes ago: music between two tracks, a call gone quiet.
    const RECENTLY_AUDIBLE_MS: i64 = 5 * 60_000;
    if activity.is_active
        || now_ms.saturating_sub(tab.last_audible_ms) < RECENTLY_AUDIBLE_MS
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
    // A web page is never discarded straight from Live. Nothing here can
    // see whether a page's own script is still mid-upload or otherwise
    // depends on staying put (is_capturing covers calls, not uploads),
    // so every web tab is made to Sleep first - which does stop its
    // scripts, per LifecycleAction::Sleep's own doc comment - before the
    // WebView is ever destroyed outright. Internal pages have no script of
    // their own to protect and keep the direct path, as before.
    if (internal || tab.state == TabState::Sleeping)
        && discard_at > 0
        && idle_ms >= minutes(discard_at)
    {
        // POST results and similar web pages cannot be recreated by a
        // reload, but the model cannot tell; discarding is still what every
        // mainstream browser does after long inactivity, and it is
        // user-configurable.
        return LifecycleAction::Discard;
    }
    if !internal && tab.state == TabState::Live {
        // Falls back to the discard timer itself when sleeping is turned
        // off (or set looser than discard_minutes) - the floor above still
        // needs *some* idle_ms to have passed before a web tab may Sleep.
        let sleep_at = if policy.sleep_minutes > 0 {
            policy.sleep_minutes
        } else {
            discard_at
        };
        if sleep_at > 0 && idle_ms >= minutes(sleep_at) {
            return LifecycleAction::Sleep;
        }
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
    fn a_tab_that_played_sound_a_few_minutes_ago_is_not_idle() {
        let now = 600 * MIN;
        let mut tab = live_tab();
        // Between two tracks, or in the quiet of a call.
        tab.last_audible_ms = now - 2 * MIN;
        assert_eq!(decide(POLICY, &tab, idle(), now), LifecycleAction::Keep);
        // Quiet for longer: idle like any other.
        tab.last_audible_ms = now - 30 * MIN;
        assert_ne!(decide(POLICY, &tab, idle(), now), LifecycleAction::Keep);
    }

    #[test]
    fn a_tab_in_a_call_is_kept_however_long_it_is_quiet() {
        let activity = TabActivity {
            is_capturing: true,
            ..TabActivity::default()
        };
        assert_eq!(
            decide(POLICY, &live_tab(), activity, 600 * MIN),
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
        // Still Live at the discard mark: it must Sleep (not Discard)
        // first, however long it has been idle - see
        // a_live_web_tab_is_never_discarded_without_sleeping_first.
        assert_eq!(
            decide(POLICY, &live_tab(), idle(), 120 * MIN),
            LifecycleAction::Sleep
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
    fn a_live_web_tab_is_never_discarded_without_sleeping_first() {
        // Sleeping turned off entirely: a web tab must still Sleep - using
        // the discard timer as its floor - before it can ever Discard.
        let discard_only = LifecyclePolicy {
            sleep_minutes: 0,
            discard_minutes: 120,
        };
        assert_eq!(
            decide(discard_only, &live_tab(), idle(), 119 * MIN),
            LifecycleAction::Keep
        );
        assert_eq!(
            decide(discard_only, &live_tab(), idle(), 120 * MIN),
            LifecycleAction::Sleep
        );
        let mut sleeping = live_tab();
        sleeping.state = TabState::Sleeping;
        assert_eq!(
            decide(discard_only, &sleeping, idle(), 120 * MIN),
            LifecycleAction::Discard
        );

        // Sleep set looser than discard: same floor applies, using
        // whichever of the two thresholds a Live tab reaches.
        let backwards = LifecyclePolicy {
            sleep_minutes: 120,
            discard_minutes: 15,
        };
        assert_eq!(
            decide(backwards, &live_tab(), idle(), 15 * MIN),
            LifecycleAction::Keep
        );
        assert_eq!(
            decide(backwards, &live_tab(), idle(), 120 * MIN),
            LifecycleAction::Sleep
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
        // Discarding with sleeping turned off still Sleeps a Live tab
        // first (see a_live_web_tab_is_never_discarded_without_sleeping_first);
        // it never jumps straight to Discard.
        assert_eq!(
            decide(discard_only, &live_tab(), idle(), 30 * MIN),
            LifecycleAction::Sleep
        );
    }

    #[test]
    fn clock_going_backwards_is_harmless() {
        let mut tab = live_tab();
        tab.last_active_ms = 1_000_000;
        assert_eq!(decide(POLICY, &tab, idle(), 0), LifecycleAction::Keep);
    }
}
