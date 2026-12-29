//! Background tab lifecycle policy: when an inactive tab is put to sleep
//! (suspended) or discarded (its WebView destroyed and reloaded on demand).
//!
//! The policy is deliberately conservative: saving memory must never break
//! what the user is doing. A tab is left alone when it is active, loading,
//! playing audio, pinned, downloading, or showing a page whose state cannot
//! be recreated by a reload. And a page is asked before it is put to sleep
//! or unloaded whether it holds text the user typed and has not sent
//! ([`UNSAVED_INPUT_PROBE`]): one that does - or cannot answer - may sleep,
//! which keeps it as it is, but is never unloaded on a timer.

use super::{InputCheck, Tab, TabState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LifecycleAction {
    Keep,
    /// Ask the page whether it holds typed input ([`UNSAVED_INPUT_PROBE`])
    /// before it is put to sleep or unloaded. The answer goes to
    /// `Tab::input_check`, and a later round decides with it.
    CheckInput,
    /// Ask Chromium to release caches and freeze the page. A successful
    /// freeze keeps the document alive for activation without a reload.
    Sleep,
    /// Destroy the WebView; the tab reloads its URL when activated.
    Discard,
}

/// The script that asks a page whether it holds text the user typed and
/// has not sent. It answers `true` or `false`; what counts is described in
/// the file, and `ui-tests/tests/unsaved-input.spec.js` runs it in Chromium.
pub const UNSAVED_INPUT_PROBE: &str = include_str!("unsaved_input.js");

/// How long an answer of [`UNSAVED_INPUT_PROBE`] is waited for. A page
/// without one by then (it could not run the script, or the engine dropped
/// it) is taken to hold input: it may still sleep, but is not unloaded.
pub const INPUT_CHECK_TIMEOUT_MS: i64 = 20_000;

/// Reads an answer of [`UNSAVED_INPUT_PROBE`]. Only a plain `false` says the
/// page holds nothing; an error, an empty or an unexpected answer does not.
pub fn answer_holds_input(answer: &str) -> bool {
    answer.trim() != "false"
}

#[derive(Clone, Copy, Debug)]
pub struct LifecyclePolicy {
    /// Minutes of inactivity before sleeping (0 = never).
    pub sleep_minutes: u32,
    /// Minutes of inactivity before discarding (0 = never).
    pub discard_minutes: u32,
    /// Whether the engine can freeze and reactivate a page.
    /// WebKitGTK cannot: there a page does not sleep at all, and a web page
    /// is unloaded straight from running, at the unloading mark.
    pub can_suspend: bool,
}

/// Facts about a tab the model itself does not know.
#[derive(Clone, Copy, Debug, Default)]
pub struct TabActivity {
    pub is_active: bool,
    pub has_active_download: bool,
    /// Active audio or video capture reported by the engine. A sustained
    /// in-page transfer (such as a fetch upload) still has no detector here;
    /// see the floor below that stands in for one.
    pub is_capturing: bool,
}

/// An explicit request bypasses idle timers and pinning, but must still
/// check for user input and ongoing work. A frozen page cannot be probed.
pub fn manual_discard(tab: &Tab, activity: TabActivity) -> LifecycleAction {
    if tab.sleep_pending
        || activity.is_active
        || activity.has_active_download
        || activity.is_capturing
        || tab.audible
        || tab.loading
        || !matches!(tab.state, TabState::Live | TabState::Sleeping)
    {
        return LifecycleAction::Keep;
    }
    match tab.input_check {
        InputCheck::Clean => LifecycleAction::Discard,
        InputCheck::Unchecked if tab.state == TabState::Live => LifecycleAction::CheckInput,
        _ => LifecycleAction::Keep,
    }
}

/// A switch back to the tab invalidates the probe. Late replies cannot
/// turn a timed-out request into a discard, even after a clock adjustment.
pub fn finish_input_check(tab: &mut Tab, since_ms: i64, now_ms: i64, holds_input: bool) -> bool {
    if tab.input_check != (InputCheck::Pending { since_ms }) {
        return false;
    }
    let timely = (0..INPUT_CHECK_TIMEOUT_MS).contains(&now_ms.saturating_sub(since_ms));
    tab.input_check = if holds_input || !timely {
        InputCheck::Unsaved
    } else {
        InputCheck::Clean
    };
    tab.input_check == InputCheck::Clean
}

/// A freeze command is asynchronous. A stale reply cannot confirm a later
/// attempt, and a refusal leaves scripts running, invalidating a clean probe.
pub fn finish_sleep(tab: &mut Tab, asked_ms: i64, suspended: bool) -> bool {
    if tab.state != TabState::Sleeping || !tab.sleep_pending || tab.sleep_asked_ms != asked_ms {
        return false;
    }
    tab.sleep_pending = false;
    if !suspended {
        resume_for_activity(tab);
    }
    true
}

/// Activity may start between the input check and the freeze callback.
/// Preserve a known draft. Only activation or a new document clears it.
pub fn resume_for_activity(tab: &mut Tab) -> bool {
    if tab.state != TabState::Sleeping {
        return false;
    }
    tab.sleep_pending = false;
    tab.state = TabState::Live;
    if tab.input_check == InputCheck::Clean {
        tab.input_check = InputCheck::Unchecked;
    }
    true
}

/// Reasons to skip a tab using only its model state. Window activity is
/// checked separately, only for tabs that would need work.
fn protected_by_model(tab: &Tab, now_ms: i64) -> bool {
    // Sound a few minutes ago: music between two tracks, a call gone quiet.
    const RECENTLY_AUDIBLE_MS: i64 = 5 * 60_000;
    let recently_audible = tab.last_audible_ms > 0
        && (0..RECENTLY_AUDIBLE_MS).contains(&(now_ms.saturating_sub(tab.last_audible_ms)));
    tab.sleep_pending
        || recently_audible
        || tab.loading
        || tab.audible
        || tab.pinned
        || !matches!(tab.state, TabState::Live | TabState::Sleeping)
}

fn protect_active_work(
    candidate: LifecycleAction,
    activity: impl FnOnce() -> TabActivity,
) -> LifecycleAction {
    if candidate == LifecycleAction::Keep {
        return candidate;
    }
    let activity = activity();
    if activity.is_active || activity.has_active_download || activity.is_capturing {
        LifecycleAction::Keep
    } else {
        candidate
    }
}

pub fn decide(
    policy: LifecyclePolicy,
    tab: &Tab,
    activity: TabActivity,
    now_ms: i64,
) -> LifecycleAction {
    decide_with_activity(policy, tab, now_ms, || activity)
}

pub(crate) fn decide_with_activity(
    policy: LifecyclePolicy,
    tab: &Tab,
    now_ms: i64,
    activity: impl FnOnce() -> TabActivity,
) -> LifecycleAction {
    protect_active_work(timer_candidate(policy, tab, now_ms), activity)
}

fn timer_candidate(policy: LifecyclePolicy, tab: &Tab, now_ms: i64) -> LifecycleAction {
    if protected_by_model(tab, now_ms) {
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
    // An engine that cannot suspend a page: a web page is unloaded straight
    // from running, at the unloading mark, the page asked about typed input
    // first as always. (Below, sleeping first is what stops its scripts.)
    if !policy.can_suspend && !internal {
        return if tab.state == TabState::Live
            && policy.discard_minutes > 0
            && idle_ms >= minutes(policy.discard_minutes)
        {
            mind_typed_input(LifecycleAction::Discard, tab, now_ms)
        } else {
            LifecycleAction::Keep
        };
    }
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
        // user-configurable. Typed input is another matter: see
        // `mind_typed_input`.
        return mind_typed_input(LifecycleAction::Discard, tab, now_ms);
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
            return mind_typed_input(LifecycleAction::Sleep, tab, now_ms);
        }
    }
    LifecycleAction::Keep
}

/// Only this many background renderers may be probed or suspended per pass.
#[cfg(any(shell, test))]
const MAX_PRESSURE_ACTIONS_PER_PASS: usize = 8;

/// Keep the oldest actions without allocating or sorting all candidate tabs.
/// A small pass retains traversal order; on overflow, equal timestamps
/// retain that order too, including at the cutoff.
#[cfg(any(shell, test))]
pub(crate) struct PressureBatch<T> {
    entries: [Option<(i64, T)>; MAX_PRESSURE_ACTIONS_PER_PASS],
    len: usize,
    sorted: bool,
}

#[cfg(any(shell, test))]
impl<T: Copy> PressureBatch<T> {
    pub(crate) fn new() -> Self {
        Self {
            entries: [None; MAX_PRESSURE_ACTIONS_PER_PASS],
            len: 0,
            sorted: false,
        }
    }

    pub(crate) fn push(&mut self, time: i64, action: T) {
        if self.len < self.entries.len() {
            self.entries[self.len] = Some((time, action));
            self.len += 1;
            return;
        }
        if !self.sorted {
            self.entries.sort_by_key(|entry| entry.map(|(at, _)| at));
            self.sorted = true;
        }
        // Later ties lose to the earlier candidate, preserving stable order.
        if self.entries[self.len - 1].is_some_and(|(last, _)| time >= last) {
            return;
        }
        let index = self
            .entries
            .partition_point(|entry| entry.is_some_and(|(at, _)| at <= time));
        if index < self.entries.len() {
            let last = self.entries.len() - 1;
            self.entries.copy_within(index..last, index + 1);
            self.entries[index] = Some((time, action));
        }
    }

    pub(crate) fn actions(self) -> impl Iterator<Item = T> {
        self.entries.into_iter().flatten().map(|(_, action)| action)
    }
}

/// How long a tab must have been left before a shortage of memory may put
/// it to sleep or unload it: the tab the user has just left is the one they
/// are the most likely to go back to.
pub const PRESSURE_IDLE_MS: i64 = 2 * 60_000;

/// How long a web page sleeps before a shortage of memory may unload it.
/// Sleep is what lets the system take the page's memory first, without
/// losing anything, and it stops the page's own scripts before the page is
/// gone (as on the timers' way, a web page is never unloaded while it runs).
pub const PRESSURE_SLEEP_MS: i64 = 30_000;

/// What becomes of a background tab while the system is short of memory
/// (`performance::memory::is_short`): what the timers would do with it,
/// without waiting for their minutes - once it has been left for
/// [`PRESSURE_IDLE_MS`]. Everything that keeps a tab from the timers keeps
/// it from this too: being in use, typed input (it may sleep,
/// it is not unloaded), and timers the user turned off (no sleep and no
/// unloading at all: nothing; no unloading: sleep only).
///
/// The caller unloads one tab at a time, the one left the longest ago, and
/// looks at the memory again before the next (`App::relieve_memory`).
pub fn under_pressure(
    policy: LifecyclePolicy,
    tab: &Tab,
    activity: TabActivity,
    now_ms: i64,
) -> LifecycleAction {
    under_pressure_with_activity(policy, tab, now_ms, || activity)
}

pub(crate) fn under_pressure_with_activity(
    policy: LifecyclePolicy,
    tab: &Tab,
    now_ms: i64,
    activity: impl FnOnce() -> TabActivity,
) -> LifecycleAction {
    protect_active_work(pressure_candidate(policy, tab, now_ms), activity)
}

fn pressure_candidate(policy: LifecyclePolicy, tab: &Tab, now_ms: i64) -> LifecycleAction {
    if protected_by_model(tab, now_ms) {
        return LifecycleAction::Keep;
    }
    if now_ms.saturating_sub(tab.last_active_ms) < PRESSURE_IDLE_MS {
        return LifecycleAction::Keep;
    }
    let may_sleep = policy.sleep_minutes > 0 || policy.discard_minutes > 0;
    // Internal pages are unloaded by either timer (see `decide`); web
    // pages by the unloading one only.
    let internal = tab.url.starts_with("velocity://");
    let may_unload = policy.discard_minutes > 0 || (internal && may_sleep);
    let wanted = match tab.state {
        // An internal page goes straight away, as on the timers' way.
        _ if internal => may_unload.then_some(LifecycleAction::Discard),
        // So does a web page where the engine cannot suspend it.
        TabState::Live if !policy.can_suspend => may_unload.then_some(LifecycleAction::Discard),
        TabState::Live => may_sleep.then_some(LifecycleAction::Sleep),
        TabState::Sleeping => (may_unload
            && now_ms.saturating_sub(tab.sleep_asked_ms) >= PRESSURE_SLEEP_MS)
            .then_some(LifecycleAction::Discard),
        _ => None,
    };
    match wanted {
        Some(action) => mind_typed_input(action, tab, now_ms),
        None => LifecycleAction::Keep,
    }
}

/// What becomes of `wanted` (a Sleep or a Discard the timers call for) given
/// what is known of the typed input on the tab's page.
///
/// A running page is asked first ([`LifecycleAction::CheckInput`]), and
/// nothing happens to it while the answer is awaited. A page that holds
/// input - or did not answer in time - may sleep, since a suspended page
/// keeps everything typed into it, but it is not unloaded. A suspended page
/// runs no script, so the answer it gave before it slept still holds (no
/// input reaches a tab in the background); one put to sleep without being
/// asked is treated as holding input.
fn mind_typed_input(wanted: LifecycleAction, tab: &Tab, now_ms: i64) -> LifecycleAction {
    let holds_input = match tab.input_check {
        InputCheck::Clean => false,
        InputCheck::Unsaved => true,
        InputCheck::Unchecked if tab.state == TabState::Sleeping => true,
        InputCheck::Unchecked => return LifecycleAction::CheckInput,
        InputCheck::Pending { since_ms } => {
            // A clock that went backwards ends the wait rather than
            // stretching it.
            let waited = now_ms.saturating_sub(since_ms);
            if (0..INPUT_CHECK_TIMEOUT_MS).contains(&waited) {
                return LifecycleAction::Keep;
            }
            true
        }
    };
    match wanted {
        LifecycleAction::Discard if holds_input => LifecycleAction::Keep,
        other => other,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const POLICY: LifecyclePolicy = LifecyclePolicy {
        sleep_minutes: 15,
        discard_minutes: 120,
        can_suspend: true,
    };
    const MIN: i64 = 60_000;

    #[test]
    fn only_lifecycle_candidates_query_window_activity() {
        let now = 20 * MIN;
        for pressure in [false, true] {
            let choose = |tab: &Tab, activity, calls: &mut usize| {
                let read = || {
                    *calls += 1;
                    activity
                };
                if pressure {
                    under_pressure_with_activity(POLICY, tab, now, read)
                } else {
                    decide_with_activity(POLICY, tab, now, read)
                }
            };
            let mut calls = 0;
            for index in 0..100 {
                let mut tab = live_tab();
                if index != 99 {
                    tab.last_active_ms = now - MIN;
                }
                let expected = if index == 99 {
                    LifecycleAction::Sleep
                } else {
                    LifecycleAction::Keep
                };
                assert_eq!(choose(&tab, idle(), &mut calls), expected);
            }
            assert_eq!(calls, 1, "only the one old tab needs window activity");
            for activity in [
                TabActivity {
                    is_active: true,
                    ..idle()
                },
                TabActivity {
                    has_active_download: true,
                    ..idle()
                },
                TabActivity {
                    is_capturing: true,
                    ..idle()
                },
            ] {
                assert_eq!(
                    choose(&live_tab(), activity, &mut calls),
                    LifecycleAction::Keep
                );
            }
            assert_eq!(calls, 4);
        }
    }

    /// A running tab whose page has been asked and holds nothing typed:
    /// the timers alone decide.
    fn live_tab() -> Tab {
        let mut tab = Tab::new(1, "https://example.com/");
        tab.state = TabState::Live;
        tab.last_active_ms = 0;
        tab.input_check = InputCheck::Clean;
        tab
    }

    fn idle() -> TabActivity {
        TabActivity::default()
    }

    #[test]
    fn pressure_batch_matches_stable_sort_and_truncate() {
        for size in [0, 1, 8, 9, 10, 20, 50, 100] {
            let stamps: [fn(usize) -> i64; 4] = [
                |id| id as i64,
                |id| -(id as i64),
                |id| ((id * 17) % 9) as i64 - 4,
                |_| 0,
            ];
            for stamp in stamps {
                let mut expected = Vec::new();
                let mut batch = PressureBatch::new();
                for id in 0..size {
                    let time = stamp(id);
                    expected.push((time, id));
                    batch.push(time, id);
                }
                if size > MAX_PRESSURE_ACTIONS_PER_PASS {
                    expected.sort_by_key(|(time, _)| *time);
                    expected.truncate(MAX_PRESSURE_ACTIONS_PER_PASS);
                }
                assert_eq!(
                    batch.actions().collect::<Vec<_>>(),
                    expected.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
                );
            }
        }
    }

    #[test]
    fn manual_unload_requires_a_fresh_clean_probe_and_rechecks_activity() {
        let mut tab = live_tab();
        tab.input_check = InputCheck::Unchecked;
        assert_eq!(manual_discard(&tab, idle()), LifecycleAction::CheckInput);
        tab.state = TabState::Sleeping;
        assert_eq!(manual_discard(&tab, idle()), LifecycleAction::Keep);
        tab.state = TabState::Live;
        tab.input_check = InputCheck::Pending { since_ms: 10 };
        assert_eq!(manual_discard(&tab, idle()), LifecycleAction::Keep);
        assert!(finish_input_check(&mut tab, 10, 11, false));
        assert_eq!(manual_discard(&tab, idle()), LifecycleAction::Discard);
        for activity in [
            TabActivity {
                is_active: true,
                ..idle()
            },
            TabActivity {
                is_capturing: true,
                ..idle()
            },
            TabActivity {
                has_active_download: true,
                ..idle()
            },
        ] {
            assert_eq!(manual_discard(&tab, activity), LifecycleAction::Keep);
        }
        tab.audible = true;
        assert_eq!(manual_discard(&tab, idle()), LifecycleAction::Keep);
        tab.audible = false;
        tab.loading = true;
        assert_eq!(manual_discard(&tab, idle()), LifecycleAction::Keep);
    }

    #[test]
    fn input_after_reactivation_or_timeout_cannot_authorize_unloading() {
        let mut tab = live_tab();
        tab.input_check = InputCheck::Unchecked;
        assert!(!finish_input_check(&mut tab, 10, 11, false));
        assert_eq!(tab.input_check, InputCheck::Unchecked);
        for (now, holds_input) in [(12, true), (9, false), (10 + INPUT_CHECK_TIMEOUT_MS, false)] {
            tab.input_check = InputCheck::Pending { since_ms: 10 };
            assert!(!finish_input_check(&mut tab, 9, now, false));
            assert_eq!(tab.input_check, InputCheck::Pending { since_ms: 10 });
            assert!(!finish_input_check(&mut tab, 10, now, holds_input));
            assert_eq!(manual_discard(&tab, idle()), LifecycleAction::Keep);
        }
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
    fn awaiting_freeze_never_authorizes_unloading() {
        let mut tab = live_tab();
        tab.state = TabState::Sleeping;
        tab.sleep_pending = true;
        tab.sleep_asked_ms = 119 * MIN;
        let now = 121 * MIN;
        assert_eq!(
            [
                decide(POLICY, &tab, idle(), now),
                under_pressure(POLICY, &tab, idle(), now),
                manual_discard(&tab, idle())
            ],
            [LifecycleAction::Keep; 3]
        );
    }

    #[test]
    fn only_a_current_successful_freeze_allows_discard() {
        let mut tab = live_tab();
        tab.state = TabState::Sleeping;
        tab.sleep_pending = true;
        tab.sleep_asked_ms = 9;
        assert!(!finish_sleep(&mut tab, 8, true));
        assert!(tab.sleep_pending);
        assert!(finish_sleep(&mut tab, 9, false));
        assert_eq!(tab.state, TabState::Live);
        assert_eq!(
            decide(POLICY, &tab, idle(), 121 * MIN),
            LifecycleAction::CheckInput
        );
        assert!(!finish_sleep(&mut tab, 9, true));
        tab = live_tab();
        tab.state = TabState::Sleeping;
        tab.sleep_pending = true;
        tab.sleep_asked_ms = 11;
        assert!(finish_sleep(&mut tab, 11, true));
        assert!(!finish_sleep(&mut tab, 11, false));
        assert_eq!(
            decide(POLICY, &tab, idle(), 121 * MIN),
            LifecycleAction::Discard
        );
    }

    #[test]
    fn new_work_cancels_even_an_unconfirmed_freeze_without_losing_a_draft() {
        for pending in [false, true] {
            for input in [InputCheck::Clean, InputCheck::Unsaved] {
                let mut tab = live_tab();
                tab.input_check = input;
                tab.state = TabState::Sleeping;
                tab.sleep_pending = pending;
                assert!(resume_for_activity(&mut tab));
                assert!(!resume_for_activity(&mut tab));
                assert!(!finish_sleep(&mut tab, 0, true));
                assert!(!tab.sleep_pending);
                assert_eq!(tab.state, TabState::Live);
                assert_eq!(
                    tab.input_check,
                    if input == InputCheck::Clean {
                        InputCheck::Unchecked
                    } else {
                        input
                    }
                );
            }
        }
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
            can_suspend: true,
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
            can_suspend: true,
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
            can_suspend: true,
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
            can_suspend: true,
        };
        assert_eq!(
            decide(never, &live_tab(), idle(), 10_000 * MIN),
            LifecycleAction::Keep
        );
        let sleep_only = LifecyclePolicy {
            sleep_minutes: 5,
            discard_minutes: 0,
            can_suspend: true,
        };
        assert_eq!(
            decide(sleep_only, &live_tab(), idle(), 10_000 * MIN),
            LifecycleAction::Sleep
        );
        let discard_only = LifecyclePolicy {
            sleep_minutes: 0,
            discard_minutes: 30,
            can_suspend: true,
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

    #[test]
    fn a_running_page_is_asked_before_it_sleeps_or_is_unloaded() {
        let mut web = live_tab();
        web.input_check = InputCheck::Unchecked;
        // Not before the timers call for anything.
        assert_eq!(
            decide(POLICY, &web, idle(), 14 * MIN),
            LifecycleAction::Keep
        );
        assert_eq!(
            decide(POLICY, &web, idle(), 15 * MIN),
            LifecycleAction::CheckInput
        );
        let mut internal = web.clone();
        internal.url = "velocity://proxy".into();
        assert_eq!(
            decide(POLICY, &internal, idle(), 15 * MIN),
            LifecycleAction::CheckInput
        );
        // What protects a tab still comes first.
        let active = TabActivity {
            is_active: true,
            ..TabActivity::default()
        };
        assert_eq!(
            decide(POLICY, &web, active, 600 * MIN),
            LifecycleAction::Keep
        );
    }

    #[test]
    fn nothing_happens_to_a_tab_while_its_answer_is_awaited() {
        let now = 600 * MIN;
        let mut web = live_tab();
        web.input_check = InputCheck::Pending {
            since_ms: now - 5_000,
        };
        assert_eq!(decide(POLICY, &web, idle(), now), LifecycleAction::Keep);
        let mut internal = web.clone();
        internal.url = "velocity://settings".into();
        assert_eq!(
            decide(POLICY, &internal, idle(), now),
            LifecycleAction::Keep
        );

        // No answer in time: taken as holding input. The page may sleep
        // (it keeps what was typed), but is not unloaded.
        let late = InputCheck::Pending {
            since_ms: now - INPUT_CHECK_TIMEOUT_MS,
        };
        web.input_check = late;
        internal.input_check = late;
        assert_eq!(decide(POLICY, &web, idle(), now), LifecycleAction::Sleep);
        assert_eq!(
            decide(POLICY, &internal, idle(), now),
            LifecycleAction::Keep
        );
        web.state = TabState::Sleeping;
        assert_eq!(decide(POLICY, &web, idle(), now), LifecycleAction::Keep);

        // A clock that went backwards ends the wait the same way.
        let mut future = live_tab();
        future.input_check = InputCheck::Pending {
            since_ms: now + 60 * MIN,
        };
        assert_eq!(decide(POLICY, &future, idle(), now), LifecycleAction::Sleep);
        future.state = TabState::Sleeping;
        assert_eq!(decide(POLICY, &future, idle(), now), LifecycleAction::Keep);
    }

    #[test]
    fn a_page_holding_typed_input_may_sleep_but_is_never_unloaded() {
        let far_future = 10_000 * MIN;
        let mut web = live_tab();
        web.input_check = InputCheck::Unsaved;
        assert_eq!(
            decide(POLICY, &web, idle(), 15 * MIN),
            LifecycleAction::Sleep
        );
        web.state = TabState::Sleeping;
        assert_eq!(
            decide(POLICY, &web, idle(), far_future),
            LifecycleAction::Keep
        );
        let mut internal = live_tab();
        internal.url = "velocity://proxy".into();
        internal.input_check = InputCheck::Unsaved;
        assert_eq!(
            decide(POLICY, &internal, idle(), far_future),
            LifecycleAction::Keep
        );
        // Sleeping with discarding turned off altogether is still fine.
        let sleep_only = LifecyclePolicy {
            sleep_minutes: 5,
            discard_minutes: 0,
            can_suspend: true,
        };
        let mut live = live_tab();
        live.input_check = InputCheck::Unsaved;
        assert_eq!(
            decide(sleep_only, &live, idle(), far_future),
            LifecycleAction::Sleep
        );
    }

    #[test]
    fn a_page_that_holds_nothing_is_unloaded_as_before() {
        let mut sleeping = live_tab();
        sleeping.state = TabState::Sleeping;
        assert_eq!(sleeping.input_check, InputCheck::Clean);
        assert_eq!(
            decide(POLICY, &sleeping, idle(), 121 * MIN),
            LifecycleAction::Discard
        );
    }

    #[test]
    fn a_sleeping_page_that_was_never_asked_is_taken_to_hold_input() {
        let mut tab = live_tab();
        tab.state = TabState::Sleeping;
        tab.input_check = InputCheck::Unchecked;
        assert_eq!(
            decide(POLICY, &tab, idle(), 10_000 * MIN),
            LifecycleAction::Keep
        );
    }

    #[test]
    fn only_a_plain_false_says_a_page_holds_nothing() {
        assert!(!answer_holds_input("false"));
        assert!(!answer_holds_input(" false\n"));
        for answer in ["true", "", "null", "\"false\"", "undefined", "{}", "False"] {
            assert!(answer_holds_input(answer), "{answer:?}");
        }
    }

    #[test]
    fn the_probe_is_one_expression_that_answers_true_or_false() {
        let script = UNSAVED_INPUT_PROBE.trim();
        assert!(script.contains("(() => {"), "{script}");
        assert!(script.ends_with("})()"), "{script}");
        // It reads what the engine knows of user edits, and changes nothing:
        // no assignment to a field's value anywhere in it (comparisons are
        // fine).
        assert!(script.contains(":user-valid, :user-invalid"));
        for (at, _) in script.match_indices(".value") {
            let rest = script[at + ".value".len()..].trim_start();
            let assigns = rest.starts_with('=') && !rest.starts_with("==");
            assert!(!assigns, "assignment at {at}: {}", &script[at..]);
        }
    }

    /// A shortage of memory does what the timers do, without their minutes:
    /// sleep first, unload once the page has slept a while.
    #[test]
    fn short_of_memory_a_tab_left_a_while_ago_sleeps_then_is_unloaded() {
        let now = 600 * MIN;
        let mut tab = live_tab();
        tab.last_active_ms = now - PRESSURE_IDLE_MS + 1;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Keep,
            "the tab just left is kept"
        );
        tab.last_active_ms = now - PRESSURE_IDLE_MS;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Sleep
        );
        // Asleep: unloaded once it has slept for a while, not before.
        tab.state = TabState::Sleeping;
        tab.sleep_asked_ms = now - PRESSURE_SLEEP_MS + 1;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Keep
        );
        tab.sleep_asked_ms = now - PRESSURE_SLEEP_MS;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Discard
        );
        // An internal page reloads at once: it goes without sleeping.
        let mut page = live_tab();
        page.url = "velocity://history".into();
        page.last_active_ms = now - PRESSURE_IDLE_MS;
        assert_eq!(
            under_pressure(POLICY, &page, idle(), now),
            LifecycleAction::Discard
        );
    }

    #[test]
    fn what_keeps_a_tab_from_the_timers_keeps_it_from_a_shortage_of_memory() {
        let now = 600 * MIN;
        let mut asleep = live_tab();
        asleep.state = TabState::Sleeping;
        let held = [
            (
                live_tab(),
                TabActivity {
                    is_active: true,
                    ..idle()
                },
            ),
            (
                asleep.clone(),
                TabActivity {
                    has_active_download: true,
                    ..idle()
                },
            ),
            (
                live_tab(),
                TabActivity {
                    is_capturing: true,
                    ..idle()
                },
            ),
            (
                Tab {
                    pinned: true,
                    ..asleep.clone()
                },
                idle(),
            ),
            (
                Tab {
                    audible: true,
                    ..live_tab()
                },
                idle(),
            ),
            (
                Tab {
                    last_audible_ms: now - MIN,
                    ..asleep.clone()
                },
                idle(),
            ),
            (
                Tab {
                    loading: true,
                    ..live_tab()
                },
                idle(),
            ),
            (
                Tab {
                    state: TabState::Unloaded,
                    ..live_tab()
                },
                idle(),
            ),
            (
                Tab {
                    state: TabState::Crashed,
                    ..live_tab()
                },
                idle(),
            ),
        ];
        for (tab, activity) in held {
            assert_eq!(
                under_pressure(POLICY, &tab, activity, now),
                LifecycleAction::Keep,
                "{tab:?} {activity:?}"
            );
        }
    }

    /// Typed input is never lost to a shortage of memory: the page may sleep,
    /// which keeps it, but is not unloaded; a page not asked yet is asked.
    #[test]
    fn short_of_memory_typed_input_is_kept() {
        let now = 600 * MIN;
        let mut tab = live_tab();
        tab.input_check = InputCheck::Unchecked;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::CheckInput
        );
        tab.input_check = InputCheck::Pending { since_ms: now - 1 };
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Keep
        );
        tab.input_check = InputCheck::Unsaved;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Sleep
        );
        tab.state = TabState::Sleeping;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Keep
        );
        // Put to sleep without being asked: taken to hold input.
        tab.input_check = InputCheck::Unchecked;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), now),
            LifecycleAction::Keep
        );
    }

    /// Timers the user turned off are not overridden by a shortage of
    /// memory: no unloading means sleep only, neither timer means nothing.
    #[test]
    fn short_of_memory_the_timers_turned_off_stay_off() {
        let now = 600 * MIN;
        let mut asleep = live_tab();
        asleep.state = TabState::Sleeping;
        let mut internal = live_tab();
        internal.url = "velocity://settings".into();
        let off = LifecyclePolicy {
            sleep_minutes: 0,
            discard_minutes: 0,
            can_suspend: true,
        };
        for tab in [&live_tab(), &asleep, &internal] {
            assert_eq!(under_pressure(off, tab, idle(), now), LifecycleAction::Keep);
        }
        let sleep_only = LifecyclePolicy {
            sleep_minutes: 15,
            discard_minutes: 0,
            can_suspend: true,
        };
        assert_eq!(
            under_pressure(sleep_only, &live_tab(), idle(), now),
            LifecycleAction::Sleep
        );
        assert_eq!(
            under_pressure(sleep_only, &asleep, idle(), now),
            LifecycleAction::Keep
        );
        // An internal page is unloaded by either timer, as on their way.
        assert_eq!(
            under_pressure(sleep_only, &internal, idle(), now),
            LifecycleAction::Discard
        );
        let unload_only = LifecyclePolicy {
            sleep_minutes: 0,
            discard_minutes: 120,
            can_suspend: true,
        };
        assert_eq!(
            under_pressure(unload_only, &live_tab(), idle(), now),
            LifecycleAction::Sleep
        );
        assert_eq!(
            under_pressure(unload_only, &asleep, idle(), now),
            LifecycleAction::Discard
        );
    }

    /// Where the engine cannot suspend a page (WebKitGTK), a web page is
    /// unloaded straight from running at the unloading mark - with the same
    /// care for typed input - and sleeping is nothing; a shortage of memory
    /// unloads it without the sleep first.
    #[test]
    fn without_suspension_a_web_page_is_unloaded_straight_from_running() {
        let policy = LifecyclePolicy {
            can_suspend: false,
            ..POLICY
        };
        assert_eq!(
            decide(policy, &live_tab(), idle(), 15 * MIN),
            LifecycleAction::Keep,
            "nothing at the sleep mark"
        );
        assert_eq!(
            decide(policy, &live_tab(), idle(), 120 * MIN),
            LifecycleAction::Discard
        );
        let mut asked = live_tab();
        asked.input_check = InputCheck::Unchecked;
        assert_eq!(
            decide(policy, &asked, idle(), 120 * MIN),
            LifecycleAction::CheckInput
        );
        asked.input_check = InputCheck::Unsaved;
        assert_eq!(
            decide(policy, &asked, idle(), 600 * MIN),
            LifecycleAction::Keep
        );
        let no_unloading = LifecyclePolicy {
            discard_minutes: 0,
            ..policy
        };
        assert_eq!(
            decide(no_unloading, &live_tab(), idle(), 6000 * MIN),
            LifecycleAction::Keep
        );
        // Internal pages are unloaded at the sleep mark, as everywhere.
        let mut page = live_tab();
        page.url = "velocity://history".into();
        assert_eq!(
            decide(policy, &page, idle(), 15 * MIN),
            LifecycleAction::Discard
        );
        // Short of memory: unloaded, not put to sleep.
        let now = 600 * MIN;
        assert_eq!(
            under_pressure(policy, &live_tab(), idle(), now),
            LifecycleAction::Discard
        );
        assert_eq!(
            under_pressure(no_unloading, &live_tab(), idle(), now),
            LifecycleAction::Keep
        );
    }

    #[test]
    fn backwards_clock_on_last_audible_does_not_pin_tab_forever() {
        let policy = LifecyclePolicy {
            sleep_minutes: 15,
            discard_minutes: 60,
            can_suspend: true,
        };
        let mut tab = live_tab();
        // Clock jumped backwards so last_audible_ms is in the future.
        tab.last_audible_ms = 50 * MIN;
        assert_eq!(
            decide(policy, &tab, idle(), 20 * MIN),
            LifecycleAction::Sleep
        );
        // Never played audio (last_audible_ms == 0) with small now_ms.
        let mut quiet = live_tab();
        quiet.last_audible_ms = 0;
        quiet.last_active_ms = 0;
        assert_eq!(
            under_pressure(policy, &quiet, idle(), PRESSURE_IDLE_MS + 1),
            LifecycleAction::Sleep
        );
    }

    #[test]
    fn pressure_and_timers_scale_across_10_to_100_tabs_and_protect_active_work() {
        use crate::performance::memory::{is_short, reserve_mb, SystemMemory};

        // Verify memory-pressure thresholds for 4, 8, 16 and 32 GB machines.
        for (total_gb, expected_reserve_mb) in [(4u64, 400), (8, 409), (16, 819), (32, 1024)] {
            let total_mb = total_gb * 1024;
            assert_eq!(reserve_mb(total_mb), expected_reserve_mb);
            let low = SystemMemory {
                total_mb,
                available_mb: expected_reserve_mb - 1,
                commit_limit_mb: total_mb * 2,
                commit_available_mb: total_mb,
            };
            assert!(is_short(low), "{total_gb} GB should trigger pressure");
        }

        let policy = LifecyclePolicy {
            sleep_minutes: 15,
            discard_minutes: 60,
            can_suspend: true,
        };
        let now = 200 * MIN;
        for count in [10usize, 30, 50, 100] {
            let mut protected = 0;
            let mut candidates = 0;
            for i in 0..count {
                let mut tab = Tab::new(i as u64 + 1, format!("https://site{i}.example/"));
                tab.state = TabState::Sleeping;
                tab.last_active_ms = 10 * MIN + (i as i64) * 1_000;
                tab.sleep_asked_ms = now - PRESSURE_SLEEP_MS - 1_000;
                tab.input_check = InputCheck::Clean;
                let mut activity = idle();
                match i {
                    0 => activity.is_active = true,
                    1 => tab.audible = true,
                    2 => activity.is_capturing = true,
                    3 => activity.has_active_download = true,
                    4 => tab.pinned = true,
                    5 => tab.input_check = InputCheck::Unsaved,
                    _ => {}
                }
                match under_pressure(policy, &tab, activity, now) {
                    LifecycleAction::Keep => protected += 1,
                    LifecycleAction::Discard => candidates += 1,
                    other => panic!("unexpected action {other:?} for tab {i}"),
                }
            }
            assert_eq!(protected, 6, "count={count}");
            assert_eq!(candidates, count - 6, "count={count}");
        }
    }

    #[test]
    fn two_hundred_tab_pressure_batch_selects_oldest_unprotected_and_respects_boundaries() {
        let now = 300 * MIN;
        let mut batch = PressureBatch::new();
        let mut kept = 0usize;
        let mut eligible = 0usize;

        for i in 0..200u64 {
            let mut tab = Tab::new(i + 1, format!("https://page-{i}.example/"));
            tab.state = TabState::Live;
            tab.input_check = InputCheck::Clean;
            tab.last_active_ms = now - PRESSURE_IDLE_MS - (i as i64) * 1_000;
            let mut activity = idle();
            match i {
                0 => activity.is_active = true,
                1 => activity.has_active_download = true,
                2 => activity.is_capturing = true,
                3 => tab.audible = true,
                4 => tab.last_audible_ms = now - 60_000,
                5 => tab.pinned = true,
                6 => tab.loading = true,
                7 => tab.sleep_pending = true,
                8 => {
                    tab.input_check = InputCheck::Pending {
                        since_ms: now - 1_000,
                    }
                }
                9 => tab.state = TabState::Unloaded,
                10 => tab.state = TabState::Crashed,
                // Just shy of PRESSURE_IDLE_MS: must still be kept.
                11 => tab.last_active_ms = now - PRESSURE_IDLE_MS + 1,
                _ => {}
            }
            match under_pressure(POLICY, &tab, activity, now) {
                LifecycleAction::Keep => kept += 1,
                LifecycleAction::Sleep => {
                    eligible += 1;
                    batch.push(tab.last_active_ms, tab.id);
                }
                other => panic!("unexpected action {other:?} for tab {}", tab.id),
            }
        }
        assert_eq!(kept, 12);
        assert_eq!(eligible, 188);
        // Oldest 8 tabs are i = 199..=192 -> ids 200..=193 in descending id order.
        assert_eq!(
            batch.actions().collect::<Vec<_>>(),
            vec![200, 199, 198, 197, 196, 195, 194, 193]
        );

        // Unsaved draft under pressure may sleep while live, never discard once asleep.
        let mut draft = live_tab();
        draft.input_check = InputCheck::Unsaved;
        draft.last_active_ms = now - PRESSURE_IDLE_MS;
        assert_eq!(
            under_pressure(POLICY, &draft, idle(), now),
            LifecycleAction::Sleep
        );
        draft.state = TabState::Sleeping;
        draft.sleep_asked_ms = now - PRESSURE_SLEEP_MS - 1_000;
        assert_eq!(
            under_pressure(POLICY, &draft, idle(), now),
            LifecycleAction::Keep
        );
    }

    #[test]
    fn extreme_timestamps_never_overflow_lifecycle_decisions() {
        let max_policy = LifecyclePolicy {
            sleep_minutes: u32::MAX,
            discard_minutes: u32::MAX,
            can_suspend: true,
        };
        let mut tab = live_tab();
        tab.last_active_ms = i64::MIN;
        assert_eq!(
            decide(max_policy, &tab, idle(), i64::MAX),
            LifecycleAction::Sleep
        );
        tab.last_active_ms = i64::MAX;
        assert_eq!(
            under_pressure(POLICY, &tab, idle(), i64::MIN),
            LifecycleAction::Keep
        );
        tab.last_audible_ms = i64::MAX;
        tab.last_active_ms = 0;
        assert_eq!(
            decide(POLICY, &tab, idle(), 60 * MIN),
            LifecycleAction::Sleep
        );
    }

    #[test]
    fn pressure_batch_preserves_tie_order_at_exact_cutoff_with_i64_extremes() {
        let mut batch = PressureBatch::new();
        for id in 0..16usize {
            let stamp = match id {
                0 => i64::MIN,
                1..=10 => 0,
                _ => i64::MAX,
            };
            batch.push(stamp, id);
        }
        assert_eq!(
            batch.actions().collect::<Vec<_>>(),
            vec![0, 1, 2, 3, 4, 5, 6, 7]
        );
    }

    #[test]
    fn finish_sleep_and_input_check_ignore_wrong_state_and_extreme_clock_skew() {
        let mut tab = live_tab();
        tab.state = TabState::Live;
        tab.sleep_pending = true;
        tab.sleep_asked_ms = 100;
        assert!(!finish_sleep(&mut tab, 100, true));
        assert!(tab.sleep_pending);

        tab.input_check = InputCheck::Pending { since_ms: i64::MIN };
        assert!(!finish_input_check(&mut tab, i64::MIN, i64::MAX, false));
        assert_eq!(tab.input_check, InputCheck::Unsaved);
    }

    #[test]
    fn internal_and_non_suspend_pressure_respect_pending_input_timeout() {
        let now = 600 * MIN;
        let non_suspend = LifecyclePolicy {
            can_suspend: false,
            ..POLICY
        };
        let mut tab = live_tab();
        tab.last_active_ms = now - PRESSURE_IDLE_MS;
        tab.input_check = InputCheck::Pending { since_ms: now - 10 };
        assert_eq!(
            under_pressure(non_suspend, &tab, idle(), now),
            LifecycleAction::Keep
        );
        tab.input_check = InputCheck::Pending {
            since_ms: now - INPUT_CHECK_TIMEOUT_MS,
        };
        // Timed out -> treated as holding input -> never discarded.
        assert_eq!(
            under_pressure(non_suspend, &tab, idle(), now),
            LifecycleAction::Keep
        );

        let mut internal = live_tab();
        internal.url = "velocity://bookmarks".into();
        internal.last_active_ms = now - PRESSURE_IDLE_MS;
        internal.input_check = InputCheck::Pending {
            since_ms: now - INPUT_CHECK_TIMEOUT_MS,
        };
        assert_eq!(
            under_pressure(POLICY, &internal, idle(), now),
            LifecycleAction::Keep
        );
        assert!(answer_holds_input("\u{2003}true"));
        assert!(!answer_holds_input("\tfalse\r\n"));
    }

    #[test]
    fn pressure_batch_stress_two_hundred_tabs_picks_oldest_eight_deterministically() {
        let mut batch = PressureBatch::new();
        let mut expected = Vec::with_capacity(200);
        for id in 0..200usize {
            let stamp = match id {
                173 => i64::MIN,
                99 => i64::MAX,
                _ => ((id * 37 + 11) % 29) as i64 - 10,
            };
            batch.push(stamp, id);
            expected.push((stamp, id));
        }
        expected.sort();
        expected.truncate(8);
        assert_eq!(
            batch.actions().collect::<Vec<_>>(),
            expected.into_iter().map(|(_, id)| id).collect::<Vec<_>>()
        );
    }
}
