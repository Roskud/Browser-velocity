//! Speculative WebViews run on the window thread. Never race a visible
//! navigation or keep waking the loop to poll a slow page.
use std::time::{Duration, Instant};

const QUIET: Duration = Duration::from_millis(800);

#[derive(Clone, Copy)]
pub struct Preload {
    earliest: Instant,
    due: Option<Instant>,
    waiting: bool,
}

impl Preload {
    pub fn new(first: Instant) -> Self {
        Self {
            earliest: first,
            due: Some(first),
            waiting: false,
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.due
    }

    pub fn take_turn(&mut self, now: Instant, wanted: bool, idle: impl FnOnce() -> bool) -> bool {
        if !wanted && !self.waiting && self.due.is_none() {
            return false;
        }
        if !idle() {
            self.waiting = true;
            self.due = None;
            return false;
        }
        if self.waiting || (wanted && self.due.is_none()) {
            self.waiting = false;
            self.due = Some(self.earliest.max(now + QUIET));
        }
        if self.due.is_some_and(|due| now >= due) {
            self.due = None;
            return true;
        }
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn slow_navigation_has_no_poll_timer_and_gets_a_quiet_turn_after_loading() {
        let start = Instant::now();
        let mut job = Preload::new(start);
        assert!(!job.take_turn(start, false, || false));
        assert_eq!(job.deadline(), None);
        let done = start + Duration::from_secs(8);
        assert!(!job.take_turn(done, false, || true));
        assert_eq!(job.deadline(), Some(done + QUIET));
        assert!(job.take_turn(done + QUIET, false, || true));
        assert!(!job.take_turn(done + QUIET, false, || panic!("idle job polled")));
    }

    #[test]
    fn fast_page_does_not_advance_the_startup_deadline() {
        let now = Instant::now();
        let first = now + Duration::from_millis(2500);
        let mut job = Preload::new(first);
        assert!(!job.take_turn(now, true, || false));
        assert!(!job.take_turn(now + QUIET, false, || true));
        assert_eq!(job.deadline(), Some(first));
    }

    #[test]
    fn burst_is_coalesced_and_a_new_navigation_interrupts_the_quiet_period() {
        let now = Instant::now();
        let mut job = Preload::new(now);
        assert!(job.take_turn(now, false, || true));
        assert!(!job.take_turn(now, true, || true));
        assert!(!job.take_turn(now, true, || true));
        assert!(!job.take_turn(now + QUIET / 2, false, || false));
        assert_eq!(job.deadline(), None);
        assert!(!job.take_turn(now + QUIET, false, || true));
        assert!(job.take_turn(now + QUIET * 2, false, || true));
    }
}
