//! Limit bursts after an idle period or system resume. Store identities
//! only: policy, activity and even the tab's existence may change by dispatch.
use std::{
    collections::VecDeque,
    time::{Duration, Instant},
};

const PER_TURN: usize = 8;
const GAP: Duration = Duration::from_millis(500);

pub(crate) struct Maintenance<T> {
    pending: VecDeque<T>,
    due: Option<Instant>,
}

impl<T> Maintenance<T> {
    pub(crate) fn new() -> Self {
        Self {
            pending: VecDeque::new(),
            due: None,
        }
    }

    pub(crate) fn deadline(&self) -> Option<Instant> {
        self.due
    }

    pub(crate) fn schedule(&mut self, now: Instant, items: impl Iterator<Item = T>) {
        // A slow machine can still be working through the preceding pass.
        if self.due.is_some() {
            return;
        }
        self.pending.extend(items);
        if !self.pending.is_empty() {
            self.due = Some(now);
        }
    }

    pub(crate) fn cancel(&mut self) {
        self.pending.clear();
        self.due = None;
    }

    pub(crate) fn take_due(&mut self, now: Instant) -> impl Iterator<Item = T> + '_ {
        let count = if self.due.is_some_and(|due| now >= due) {
            let count = self.pending.len().min(PER_TURN);
            // Do not play catch-up after a stall. Always yield to the UI.
            self.due = (self.pending.len() > count).then(|| now.checked_add(GAP).unwrap_or(now));
            count
        } else {
            0
        };
        self.pending.drain(..count)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_budget_across_windows_and_no_wakes_after_drain() {
        for size in [0usize, 1, 8, 10, 20, 50, 100] {
            let mut work = Maintenance::new();
            let start = Instant::now();
            let ids = (0..size).map(|id| (id % 3, id));
            work.schedule(start, ids.clone());
            let mut done = Vec::new();
            let mut turns = 0;
            while let Some(now) = work.deadline() {
                let before = done.len();
                done.extend(work.take_due(now));
                assert!((1..=PER_TURN).contains(&(done.len() - before)));
                assert_eq!(work.take_due(now).count(), 0);
                turns += 1;
                assert!(turns <= size);
            }
            assert_eq!(done, ids.collect::<Vec<_>>());
            assert_eq!(turns, size.div_ceil(PER_TURN));
            assert_eq!(work.deadline(), None);
        }
    }

    #[test]
    fn no_catchup_duplicates_or_leftovers_under_pressure() {
        let mut work = Maintenance::new();
        let now = Instant::now();
        work.schedule(now, 0..100);
        assert_eq!(work.take_due(now).count(), 8);
        let after_resume = now + Duration::from_secs(3600);
        work.schedule(after_resume, 0..100);
        assert!(work.take_due(after_resume).eq(8..16));
        assert_eq!(work.deadline(), Some(after_resume + GAP));
        work.cancel();
        assert_eq!(work.deadline(), None);
        assert_eq!(work.take_due(after_resume + GAP).count(), 0);
        work.schedule(after_resume, 150..151);
        assert!(work.take_due(after_resume).eq(150..151));
    }

    #[test]
    fn two_hundred_tab_burst_drains_in_bounded_turns_with_mid_pass_cancel() {
        let mut work = Maintenance::new();
        let start = Instant::now();
        work.schedule(start, 0..200usize);
        let mut drained = Vec::new();
        let mut turns = 0usize;
        let mut now = start;
        while let Some(due) = work.deadline() {
            assert!(due >= now);
            now = due;
            let batch: Vec<_> = work.take_due(now).collect();
            assert!((1..=PER_TURN).contains(&batch.len()));
            drained.extend(batch);
            turns += 1;
            if turns == 10 {
                // Cancel mid-pass (e.g. memory pressure or user disabled timers).
                work.cancel();
                assert_eq!(work.deadline(), None);
                assert_eq!(drained.len(), 80);
                break;
            }
        }
        // Re-scheduling immediately after cancel drains a fresh 200-tab burst cleanly.
        work.schedule(now, 1000..1200usize);
        let mut second = Vec::new();
        let mut second_turns = 0usize;
        while let Some(due) = work.deadline() {
            let chunk: Vec<_> = work.take_due(due).collect();
            assert!((1..=PER_TURN).contains(&chunk.len()));
            second.extend(chunk);
            second_turns += 1;
        }
        assert_eq!(second.len(), 200);
        assert_eq!(second_turns, 200usize.div_ceil(PER_TURN));
        assert_eq!(work.deadline(), None);
    }

    #[test]
    fn early_take_due_and_empty_schedule_preserve_invariants() {
        let mut work = Maintenance::<usize>::new();
        let start = Instant::now();
        work.schedule(start, std::iter::empty());
        assert_eq!(work.deadline(), None);

        work.schedule(start, 0..12);
        assert_eq!(work.take_due(start).count(), 8);
        let next_due = work.deadline().unwrap();
        assert_eq!(next_due, start + GAP);
        // Before the deadline, nothing is drained and the deadline stays put.
        assert_eq!(work.take_due(start + Duration::from_millis(10)).count(), 0);
        assert_eq!(work.deadline(), Some(next_due));
        assert!(work.take_due(next_due).eq(8..12));
        assert_eq!(work.deadline(), None);
    }
}
