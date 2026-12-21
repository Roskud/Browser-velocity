//! Start-up watchdog and stage breadcrumbs.
//!
//! Creating a WebView blocks the UI thread inside the web engine until the
//! engine answers. If it never answers (a damaged runtime, a session without
//! a usable desktop), the application would sit there forever with nothing in
//! the log. The breadcrumbs record which step is in progress; the watchdog
//! thread turns "stuck" into a report and a clean exit.

use std::{
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Mutex, OnceLock,
    },
    thread,
    time::{Duration, Instant},
};

struct State {
    stage: &'static str,
    since: Instant,
    history: Vec<(&'static str, Instant)>,
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| {
        Mutex::new(State {
            stage: "start",
            since: Instant::now(),
            history: Vec::new(),
        })
    })
}

static ARMED: AtomicBool = AtomicBool::new(false);
/// Bumped by [`arm`] so an old watchdog thread retires when re-armed.
static GENERATION: AtomicU64 = AtomicU64::new(0);

/// Records the step the UI thread is entering.
pub fn stage(name: &'static str) {
    tracing::debug!(stage = name, "stage");
    if let Ok(mut state) = state().lock() {
        let now = Instant::now();
        state.stage = name;
        state.since = now;
        if state.history.len() < 256 {
            state.history.push((name, now));
        }
    }
}

/// The current stage and how long it has been running.
pub fn current() -> (&'static str, Duration) {
    state()
        .lock()
        .map(|state| (state.stage, state.since.elapsed()))
        .unwrap_or(("unknown", Duration::ZERO))
}

/// Stages entered so far with their offsets from the first one, in ms.
pub fn history() -> Vec<(&'static str, u64)> {
    state()
        .lock()
        .map(|state| {
            let origin = state.history.first().map(|(_, at)| *at);
            state
                .history
                .iter()
                .map(|(name, at)| {
                    (
                        *name,
                        origin
                            .map(|o| at.duration_since(o).as_millis() as u64)
                            .unwrap_or(0),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Arms the watchdog: unless [`disarm`] is called within `limit`, `expired`
/// runs on the watchdog thread with the stage that was in progress. It is
/// expected to report and end the process.
pub fn arm(limit: Duration, expired: impl FnOnce(&'static str, Duration) + Send + 'static) {
    ARMED.store(true, Ordering::SeqCst);
    let generation = GENERATION.fetch_add(1, Ordering::SeqCst) + 1;
    let deadline = Instant::now() + limit;
    let spawned = thread::Builder::new()
        .name("velocity-watchdog".into())
        .spawn(move || {
            let mut warned = false;
            loop {
                thread::sleep(Duration::from_millis(250));
                if !ARMED.load(Ordering::SeqCst) || GENERATION.load(Ordering::SeqCst) != generation
                {
                    return;
                }
                let (stage, running) = current();
                if !warned && running > Duration::from_secs(15) {
                    warned = true;
                    tracing::warn!(
                        stage,
                        seconds = running.as_secs(),
                        "a start-up step is slow"
                    );
                }
                if Instant::now() >= deadline {
                    tracing::error!(stage, seconds = running.as_secs(), "watchdog expired");
                    expired(stage, running);
                    return;
                }
            }
        });
    if let Err(err) = spawned {
        tracing::warn!(%err, "cannot start the watchdog thread");
    }
}

pub fn disarm() {
    ARMED.store(false, Ordering::SeqCst);
}

// ---------------------------------------------------------------- stalls --
//
// In every run: when the UI thread is busy with one thing for long - the
// window does not respond meanwhile - the log says so, with the step and the
// command it was in, and says again when it responds again, with how long it
// did not. A user's report of the browser "hanging" can then be matched to
// its cause.

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn since_epoch_ms() -> u64 {
    (epoch().elapsed().as_millis() as u64).max(1)
}

/// When the UI thread began what it is doing now, in ms since [`epoch`];
/// 0 while it waits for something to happen. Only the UI thread writes it.
static BUSY_SINCE: AtomicU64 = AtomicU64::new(0);
/// How long one task must keep the UI thread busy to count as a stall, in
/// ms ([`watch_stalls`] sets it; until then nothing does).
static STALL_LIMIT: AtomicU64 = AtomicU64::new(u64::MAX);

/// The latest stall that is over: when it began and how long it lasted, in
/// ms. It is kept apart from whatever the UI thread did after it: tao runs
/// the handler again for the end of every batch of events, and those short
/// turns, right after a stall, would otherwise stand for its length.
fn last_stall() -> &'static Mutex<Option<(u64, u64)>> {
    static LAST: OnceLock<Mutex<Option<(u64, u64)>>> = OnceLock::new();
    LAST.get_or_init(|| Mutex::new(None))
}

fn noted() -> &'static Mutex<String> {
    static NOTE: OnceLock<Mutex<String>> = OnceLock::new();
    NOTE.get_or_init(|| Mutex::new(String::new()))
}

/// The UI thread starts handling something.
pub fn busy() {
    BUSY_SINCE.store(since_epoch_ms(), Ordering::Release);
}

/// The UI thread is done and waits.
pub fn idle() {
    let since = BUSY_SINCE.load(Ordering::Relaxed);
    if since == 0 {
        return;
    }
    let span = since_epoch_ms().saturating_sub(since);
    // Written down before the thread is seen to be free: whoever sees that
    // finds the length already there.
    if span >= STALL_LIMIT.load(Ordering::Relaxed) {
        if let Ok(mut last) = last_stall().lock() {
            *last = Some((since, span));
        }
    }
    BUSY_SINCE.store(0, Ordering::Release);
}

/// The name of an enum value's variant (what its `Debug` starts with), read
/// without writing the rest of it out: some carry whole pages.
pub fn variant_of(value: &impl std::fmt::Debug) -> String {
    use std::fmt::Write;
    struct Head(String);
    impl Write for Head {
        fn write_str(&mut self, text: &str) -> std::fmt::Result {
            for c in text.chars() {
                if !(c.is_alphanumeric() || c == '_') {
                    return Err(std::fmt::Error);
                }
                self.0.push(c);
            }
            Ok(())
        }
    }
    let mut head = Head(String::new());
    let _ = write!(head, "{value:?}");
    head.0
}

/// What the UI thread is busy with, in a few words (a command's name).
pub fn note(what: &str) {
    let what = bounded_label(what);
    if let Ok(mut note) = noted().lock() {
        note.clear();
        note.push_str(what);
    }
    if let Ok(mut tally) = tally().lock() {
        if let Some(count) = tally.counts.get_mut(what) {
            *count += 1;
        } else if tally.counts.len() < 256 {
            tally.counts.insert(what.to_owned(), 1);
        }
    }
}

// Most labels are short static strings. Borrow the same key for the
// breadcrumb and the counter, including when the table is full.
fn bounded_label(what: &str) -> &str {
    if what.len() <= 64 {
        return what;
    }
    what.char_indices()
        .nth(64)
        .map_or(what, |(i, _)| &what[..i])
}

// ---------------------------------------------------------------- tally --
//
// What the UI thread does, counted: when it does far more than an idle or
// browsing user's browser does (a busy loop: something asked again and
// again), the log says what, every ten seconds while it lasts.

struct Tally {
    since: Instant,
    counts: std::collections::HashMap<String, u64>,
}

fn tally() -> &'static Mutex<Tally> {
    static TALLY: OnceLock<Mutex<Tally>> = OnceLock::new();
    TALLY.get_or_init(|| {
        Mutex::new(Tally {
            since: Instant::now(),
            counts: std::collections::HashMap::new(),
        })
    })
}

/// How often over [`TALLY_EVERY`] the UI thread may turn to something
/// before the log says what: a hundred times a second.
const TALLY_BUSY: u64 = 1000;
const TALLY_EVERY: Duration = Duration::from_secs(10);

/// Called once per turn of the UI thread: every [`TALLY_EVERY`], if it was
/// busy, logs what it turned to most, with `more` (the engine's turns).
pub fn tally_turn(more: impl FnOnce() -> String) {
    let Ok(mut tally) = tally().lock() else {
        return;
    };
    if tally.since.elapsed() < TALLY_EVERY {
        return;
    }
    let counts = std::mem::take(&mut tally.counts);
    tally.since = Instant::now();
    drop(tally);
    let total: u64 = counts.values().sum();
    if total < TALLY_BUSY {
        return;
    }
    let mut top: Vec<(String, u64)> = counts.into_iter().collect();
    top.sort_by_key(|entry| std::cmp::Reverse(entry.1));
    let top: Vec<String> = top
        .into_iter()
        .take(24)
        .map(|(what, count)| format!("{what} x{count}"))
        .collect();
    tracing::info!(
        total,
        top = %top.join("; "),
        more = %more(),
        "the browser's thread was busy over the last 10 s"
    );
}

/// What the watch over the UI thread has to say after a look at it.
#[derive(Debug, PartialEq)]
enum StallNews {
    /// One task has kept the UI thread busy this long so far, in ms.
    Stuck(u64),
    /// The task that was reported is over. `ms`: how long it kept the UI
    /// thread busy, as the UI thread measured it; when that is missing, it
    /// was busy for at least `seen` ms, as long as the watch saw it so.
    Over { ms: Option<u64>, seen: u64 },
}

/// The watch over the UI thread (see above), one look at a time.
struct StallWatch {
    limit_ms: u64,
    /// The stall that was reported: when it began, and how long it had
    /// lasted when it was last seen.
    reported: Option<(u64, u64)>,
}

impl StallWatch {
    fn new(limit_ms: u64) -> StallWatch {
        StallWatch {
            limit_ms,
            reported: None,
        }
    }

    /// A look at the UI thread at `now`: busy since `busy_since` (0: not
    /// busy), and the latest stall it wrote down as over.
    fn look(
        &mut self,
        busy_since: u64,
        now: u64,
        last_stall: Option<(u64, u64)>,
    ) -> Option<StallNews> {
        if let Some((began, seen)) = self.reported {
            if busy_since == began {
                self.reported = Some((began, now.saturating_sub(began)));
                return None;
            }
            self.reported = None;
            let ms = last_stall
                .filter(|(since, _)| *since == began)
                .map(|(_, span)| span);
            return Some(StallNews::Over { ms, seen });
        }
        let busy_for = now.saturating_sub(busy_since);
        if busy_since != 0 && busy_for >= self.limit_ms {
            self.reported = Some((busy_since, busy_for));
            return Some(StallNews::Stuck(busy_for));
        }
        None
    }
}

/// The stalls of this run so far: what kept the browser busy, and for how
/// long when it was first seen so (the self-test reports them).
fn stalls_seen() -> &'static Mutex<Vec<String>> {
    static SEEN: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    SEEN.get_or_init(|| Mutex::new(Vec::new()))
}

/// The stalls of this run so far (see [`watch_stalls`]).
pub fn stalls() -> Vec<String> {
    stalls_seen()
        .lock()
        .map(|seen| seen.clone())
        .unwrap_or_default()
}

/// Watches the UI thread for the rest of the run (see above): a stall longer
/// than `limit` is logged as it happens and when it ends.
pub fn watch_stalls(limit: Duration) {
    let limit_ms = (limit.as_millis() as u64).max(1);
    STALL_LIMIT.store(limit_ms, Ordering::Relaxed);
    let spawned = thread::Builder::new()
        .name("velocity-stall-watch".into())
        .spawn(move || {
            let mut watch = StallWatch::new(limit_ms);
            loop {
                thread::sleep(Duration::from_millis(500));
                let busy_since = BUSY_SINCE.load(Ordering::Acquire);
                let last = last_stall().lock().map(|last| *last).unwrap_or(None);
                match watch.look(busy_since, since_epoch_ms(), last) {
                    None => {}
                    Some(StallNews::Stuck(ms)) => {
                        let (stage, _) = current();
                        let note = noted().lock().map(|note| note.clone()).unwrap_or_default();
                        tracing::warn!(
                            ms,
                            stage,
                            doing = %note,
                            "the browser is not responding: one task has kept it busy"
                        );
                        if let Ok(mut seen) = stalls_seen().lock() {
                            if seen.len() < 16 {
                                seen.push(format!("{note} ({stage}, {ms} ms and more)"));
                            }
                        }
                    }
                    // `ms`: how long it did not respond.
                    Some(StallNews::Over { ms: Some(ms), .. }) => {
                        tracing::warn!(ms, "the browser responds again");
                    }
                    Some(StallNews::Over { ms: None, seen }) => {
                        tracing::warn!(at_least_ms = seen, "the browser responds again");
                    }
                }
            }
        });
    if let Err(err) = spawned {
        tracing::warn!(%err, "cannot start the stall watch");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_stall_is_told_as_it_happens_and_then_with_its_whole_length() {
        let mut watch = StallWatch::new(2000);
        // Busy since 1000: not for long at 2500, too long at 3100.
        assert_eq!(watch.look(1000, 2500, None), None);
        assert_eq!(watch.look(1000, 3100, None), Some(StallNews::Stuck(2100)));
        assert_eq!(watch.look(1000, 3600, None), None);
        // Over: it took 3000 ms, as the UI thread wrote down, and the UI
        // thread is busy again with something short.
        assert_eq!(
            watch.look(4001, 4100, Some((1000, 3000))),
            Some(StallNews::Over {
                ms: Some(3000),
                seen: 2600
            })
        );
        assert_eq!(watch.look(0, 4600, Some((1000, 3000))), None);

        // A length written down for another task is not this one's: then
        // only what the watch saw of it is told.
        assert_eq!(watch.look(5000, 7500, None), Some(StallNews::Stuck(2500)));
        assert_eq!(
            watch.look(0, 8000, Some((1000, 3000))),
            Some(StallNews::Over {
                ms: None,
                seen: 2500
            })
        );
    }

    #[test]
    fn the_length_of_a_stall_outlasts_the_short_turns_after_it() {
        // The only test that drives the UI thread's own marks. The clock is
        // started first: a mark in its very first millisecond reads as 1.
        let _ = since_epoch_ms();
        thread::sleep(Duration::from_millis(5));
        STALL_LIMIT.store(40, Ordering::Relaxed);
        let mut watch = StallWatch::new(40);
        let look = |watch: &mut StallWatch| {
            let last = *last_stall().lock().unwrap();
            watch.look(BUSY_SINCE.load(Ordering::Acquire), since_epoch_ms(), last)
        };
        busy();
        let began = BUSY_SINCE.load(Ordering::Acquire);
        thread::sleep(Duration::from_millis(80));
        assert!(matches!(look(&mut watch), Some(StallNews::Stuck(ms)) if ms >= 80));
        idle();
        // tao's turns for the end of the batch of events, at once after.
        busy();
        idle();
        busy();
        idle();
        match look(&mut watch) {
            Some(StallNews::Over { ms: Some(ms), .. }) => assert!(ms >= 80, "{ms} ms"),
            other => panic!("{other:?}"),
        }
        assert_eq!(
            last_stall().lock().unwrap().map(|(since, _)| since),
            Some(began)
        );
    }

    // The watchdog is process-global; one test exercises it end to end so
    // parallel tests cannot interfere.
    #[test]
    fn expires_with_the_current_stage_unless_disarmed() {
        stage("first");
        stage("second");
        assert_eq!(current().0, "second");
        let names: Vec<_> = history().into_iter().map(|(name, _)| name).collect();
        assert!(names.ends_with(&["first", "second"]));

        let (tx, rx) = mpsc::channel();
        arm(Duration::from_millis(300), move |stage, _| {
            let _ = tx.send(stage);
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), "second");

        let (tx, rx) = mpsc::channel();
        arm(Duration::from_millis(300), move |stage, _| {
            let _ = tx.send(stage);
        });
        disarm();
        assert!(rx.recv_timeout(Duration::from_millis(900)).is_err());
    }
    #[test]
    fn watchdog_labels_keep_the_first_64_characters_without_splitting_utf8() {
        assert_eq!(bounded_label("queued actions"), "queued actions");
        assert_eq!(bounded_label(&"ю".repeat(45)), "ю".repeat(45));
        assert_eq!(bounded_label(&"ю".repeat(75)), "ю".repeat(64));
    }
}
