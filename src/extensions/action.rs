//! A click may arrive while the extension's bridge is opening. Bound its
//! lifetime and resolve its IPC request exactly once, including on teardown.
use serde_json::Value;
use std::time::{Duration, Instant};

pub(crate) struct PendingAction {
    tab: Value,
    pub deadline: Instant,
    reply: Option<Box<dyn FnOnce(bool) + Send>>,
}

impl PendingAction {
    pub fn new(tab: Value, now: Instant, reply: impl FnOnce(bool) + Send + 'static) -> Self {
        Self {
            tab,
            deadline: now + Duration::from_secs(3),
            reply: Some(Box::new(reply)),
        }
    }

    /// The bridge has installed its listener. Success means dispatch to
    /// that view, not that the extension has finished its own work.
    pub fn dispatch(mut self, now: Instant, send: impl FnOnce(&Value)) {
        if now < self.deadline {
            send(&self.tab);
            if let Some(reply) = self.reply.take() {
                reply(true);
            }
        }
    }
}

impl Drop for PendingAction {
    fn drop(&mut self) {
        if let Some(reply) = self.reply.take() {
            reply(false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn only_a_ready_bridge_can_dispatch_and_a_late_reply_cannot_replay() {
        let start = Instant::now();
        for delay in [0, 2999, 3000, 8000] {
            let (tx, rx) = mpsc::channel();
            let pending =
                PendingAction::new(Value::from(42), start, move |ok| tx.send(ok).unwrap());
            assert!(rx.try_recv().is_err());
            let mut sent = false;
            pending.dispatch(start + Duration::from_millis(delay), |tab| {
                assert_eq!(tab, 42);
                assert!(rx.try_recv().is_err());
                sent = true;
            });
            assert_eq!(sent, delay < 3000);
            assert_eq!(rx.into_iter().collect::<Vec<_>>(), [sent]);
        }
    }

    #[test]
    fn bridge_loss_or_replacement_releases_the_waiting_button() {
        let (tx, rx) = mpsc::channel();
        let pending =
            PendingAction::new(Value::Null, Instant::now(), move |ok| tx.send(ok).unwrap());
        drop(pending);
        assert_eq!(rx.into_iter().collect::<Vec<_>>(), [false]);
    }
}
