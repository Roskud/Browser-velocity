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
// command it was in, and says again when it responds again. A user's report
// of the browser "hanging" can then be matched to its cause.

fn epoch() -> Instant {
    static EPOCH: OnceLock<Instant> = OnceLock::new();
    *EPOCH.get_or_init(Instant::now)
}

fn since_epoch_ms() -> u64 {
    (epoch().elapsed().as_millis() as u64).max(1)
}

/// When the UI thread began what it is doing now, in ms since [`epoch`];
/// 0 while it waits for something to happen.
static BUSY_SINCE: AtomicU64 = AtomicU64::new(0);
/// How long the last thing it did took, in ms.
static LAST_SPAN: AtomicU64 = AtomicU64::new(0);

fn noted() -> &'static Mutex<String> {
    static NOTE: OnceLock<Mutex<String>> = OnceLock::new();
    NOTE.get_or_init(|| Mutex::new(String::new()))
}

/// The UI thread starts handling something.
pub fn busy() {
    BUSY_SINCE.store(since_epoch_ms(), Ordering::Relaxed);
}

/// The UI thread is done and waits.
pub fn idle() {
    let since = BUSY_SINCE.swap(0, Ordering::Relaxed);
    if since != 0 {
        LAST_SPAN.store(since_epoch_ms().saturating_sub(since), Ordering::Relaxed);
    }
}

/// What the UI thread is busy with, in a few words (a command's name).
pub fn note(what: &str) {
    if let Ok(mut note) = noted().lock() {
        note.clear();
        note.extend(what.chars().take(64));
    }
}

/// Watches the UI thread for the rest of the run (see above): a stall longer
/// than `limit` is logged as it happens and when it ends.
pub fn watch_stalls(limit: Duration) {
    let limit_ms = limit.as_millis() as u64;
    let spawned = thread::Builder::new()
        .name("velocity-stall-watch".into())
        .spawn(move || {
            // The moment the stall that was reported began.
            let mut reported: Option<u64> = None;
            loop {
                thread::sleep(Duration::from_millis(500));
                let since = BUSY_SINCE.load(Ordering::Relaxed);
                if let Some(began) = reported {
                    if since != began {
                        tracing::warn!(
                            ms = LAST_SPAN.load(Ordering::Relaxed),
                            "the browser responds again"
                        );
                        reported = None;
                    }
                    continue;
                }
                if since != 0 && since_epoch_ms().saturating_sub(since) >= limit_ms {
                    let (stage, _) = current();
                    let note = noted().lock().map(|note| note.clone()).unwrap_or_default();
                    tracing::warn!(
                        ms = since_epoch_ms().saturating_sub(since),
                        stage,
                        doing = %note,
                        "the browser is not responding: one task has kept it busy"
                    );
                    reported = Some(since);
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
}
