//! Wakes the event loop at a point in time.
//!
//! The windowing library offers "wait until" for this, but how reliably it
//! fires depends on its backend: in the Linux development shell it was
//! observed to be late by seconds when nothing else was happening, and on
//! Windows the system runs its own loop while a window is being moved or
//! resized. Work that is merely deferred - giving a tab the keyboard focus
//! right after a switch, hiding the tab it covered, registering the next
//! portion of request filters - must not depend on that.
//!
//! So a thread sleeps until the nearest deadline and then posts an event,
//! which wakes the loop wherever events are dispatched. "Wait until" is
//! still set as well; whichever fires first does the job, the other finds
//! nothing left to do.

use std::{
    cell::Cell,
    sync::mpsc::{self, RecvTimeoutError},
    thread,
    time::Instant,
};

pub struct Waker {
    deadlines: mpsc::Sender<Instant>,
    /// The earliest wake-up requested and not yet delivered.
    armed: Cell<Option<Instant>>,
}

impl Waker {
    /// Starts the thread. `wake` is called from it at each deadline.
    pub fn start(wake: impl Fn() + Send + 'static) -> Waker {
        let (deadlines, requests) = mpsc::channel::<Instant>();
        let spawned = thread::Builder::new()
            .name("velocity-waker".into())
            .spawn(move || {
                let mut next: Option<Instant> = None;
                loop {
                    let request = match next {
                        None => match requests.recv() {
                            Ok(deadline) => deadline,
                            Err(_) => return,
                        },
                        Some(deadline) => {
                            let left = deadline.saturating_duration_since(Instant::now());
                            match requests.recv_timeout(left) {
                                Ok(deadline) => deadline,
                                Err(RecvTimeoutError::Timeout) => {
                                    next = None;
                                    wake();
                                    continue;
                                }
                                Err(RecvTimeoutError::Disconnected) => return,
                            }
                        }
                    };
                    // Fold a burst of earlier requests before arming another
                    // timed wait. Keep the batch bounded under continuous input.
                    let first = next.map_or(request, |current| current.min(request));
                    next = Some(requests.try_iter().take(64).fold(first, Instant::min));
                }
            });
        if let Err(err) = spawned {
            // "Wait until" alone has to do then.
            tracing::warn!(%err, "cannot start the wake-up thread");
        }
        Waker {
            deadlines,
            armed: Cell::new(None),
        }
    }

    /// Makes sure the loop is woken at `deadline`, unless an earlier wake-up
    /// is already on its way.
    pub fn arm(&self, deadline: Instant) {
        if self.armed.get().is_some_and(|armed| armed <= deadline) {
            return;
        }
        self.armed.set(Some(deadline));
        let _ = self.deadlines.send(deadline);
    }

    /// The wake-up was delivered.
    pub fn fired(&self) {
        self.armed.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicUsize, Ordering},
            Arc,
        },
        time::Duration,
    };

    fn counting() -> (Waker, Arc<AtomicUsize>) {
        let count = Arc::new(AtomicUsize::new(0));
        let seen = count.clone();
        let waker = Waker::start(move || {
            seen.fetch_add(1, Ordering::SeqCst);
        });
        (waker, count)
    }

    fn wait_for(count: &AtomicUsize, wanted: usize) -> bool {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            if count.load(Ordering::SeqCst) >= wanted {
                return true;
            }
            thread::sleep(Duration::from_millis(2));
        }
        false
    }

    #[test]
    fn wakes_once_at_the_deadline_and_not_before() {
        let (waker, count) = counting();
        let started = Instant::now();
        waker.arm(started + Duration::from_millis(80));
        thread::sleep(Duration::from_millis(30));
        assert_eq!(count.load(Ordering::SeqCst), 0, "too early");
        assert!(wait_for(&count, 1));
        assert!(started.elapsed() >= Duration::from_millis(80));
        // Nothing further without a new request.
        thread::sleep(Duration::from_millis(60));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[test]
    fn an_earlier_deadline_replaces_a_later_one_and_later_ones_are_ignored() {
        let (waker, count) = counting();
        let started = Instant::now();
        waker.arm(started + Duration::from_secs(30));
        // Later than what is armed: nothing to do.
        waker.arm(started + Duration::from_secs(40));
        // Earlier: this is the one that counts now.
        waker.arm(started + Duration::from_millis(40));
        assert!(wait_for(&count, 1));
        assert!(started.elapsed() < Duration::from_secs(5));
        // After it fired the next request is taken again, even a later one.
        waker.fired();
        waker.arm(Instant::now() + Duration::from_millis(20));
        assert!(wait_for(&count, 2));
    }

    #[test]
    fn a_deadline_in_the_past_wakes_at_once() {
        let (waker, count) = counting();
        let Some(past) = Instant::now().checked_sub(Duration::from_millis(500)) else {
            return;
        };
        waker.arm(past);
        assert!(wait_for(&count, 1));
    }

    #[test]
    fn burst_of_earlier_deadlines_folds_cleanly_to_earliest() {
        let (waker, count) = counting();
        let base = Instant::now();
        // Send 100 decreasing deadlines (exceeds the 64-item try_iter batch cap).
        for step in (0..100).rev() {
            waker.arm(base + Duration::from_millis(30 + step * 20));
        }
        assert!(wait_for(&count, 1));
        assert!(base.elapsed() < Duration::from_secs(2));
    }

    #[test]
    fn arm_after_sender_disconnect_does_not_panic() {
        let (deadlines, requests) = mpsc::channel::<Instant>();
        drop(requests);
        let waker = Waker {
            deadlines,
            armed: Cell::new(None),
        };
        waker.arm(Instant::now() + Duration::from_secs(1));
        waker.fired();
        assert_eq!(waker.armed.get(), None);
    }
}
