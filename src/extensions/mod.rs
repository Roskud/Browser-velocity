//! Browser extensions.
//!
//! * [`package`] reads an extension as it arrives - a `.crx` package (whose
//!   signature is verified, [`crx`]), a ZIP archive ([`zip`]) or a folder -
//!   and [`permissions`] weighs what its [`manifest`] asks for;
//! * [`store`] keeps the installed ones: a row in the profile database and
//!   a directory of files each;
//! * the web engine runs them. What it should run is told to it as a list
//!   ([`store::Wanted`]), and what it made of that comes back as an
//!   [`EngineReport`].
//!
//! The browser's own documents - the toolbar, the popups, the `velocity://`
//! pages - are out of an extension's reach: they live under schemes of
//! their own, which no extension is given access to (see
//! `navigation::internal`).

#[cfg(shell)]
pub mod commands;
pub mod crx;
pub mod data_api;
#[cfg(shell)]
pub mod engine;
pub mod id;
pub mod idle;
pub mod manifest;
pub mod package;
pub mod permissions;
pub mod runtime;
pub mod store;
pub mod toolbar;
pub mod webstore;
pub mod windows;
pub mod zip;

use std::collections::VecDeque;

/// Packages read and judged that wait for the user's yes or no, by the
/// ticket the page was given for each. A new one never takes the place of
/// another: two fetches, or an install from a file meanwhile, leave each
/// offer as it was, and a batch can wait for one review. Only when too many
/// wait - a page that never answered - does the oldest go.
pub struct Offers<T> {
    waiting: VecDeque<(String, T, u64)>,
    max_count: usize,
    max_bytes: u64,
}

impl<T> Offers<T> {
    /// At most `max_count` offers, and at most `max_bytes` of them in
    /// memory together - except the newest, which is always kept.
    pub fn new(max_count: usize, max_bytes: u64) -> Offers<T> {
        Offers {
            waiting: VecDeque::new(),
            max_count: max_count.max(1),
            max_bytes,
        }
    }

    /// Keeps `offer`, of `bytes` in memory, under `ticket`. Returns the
    /// tickets of the offers that went to make room, oldest first.
    pub fn insert(&mut self, ticket: String, offer: T, bytes: u64) -> Vec<String> {
        self.waiting.retain(|(waiting, _, _)| *waiting != ticket);
        self.waiting.push_back((ticket, offer, bytes));
        let mut dropped = Vec::new();
        while self.waiting.len() > 1
            && (self.waiting.len() > self.max_count || self.bytes() > self.max_bytes)
        {
            if let Some((ticket, _, _)) = self.waiting.pop_front() {
                dropped.push(ticket);
            }
        }
        dropped
    }

    /// Takes the offer of `ticket` out, if it still waits.
    pub fn remove(&mut self, ticket: &str) -> Option<T> {
        let index = self
            .waiting
            .iter()
            .position(|(waiting, _, _)| waiting == ticket)?;
        self.waiting.remove(index).map(|(_, offer, _)| offer)
    }

    pub fn len(&self) -> usize {
        self.waiting.len()
    }

    pub fn is_empty(&self) -> bool {
        self.waiting.is_empty()
    }

    fn bytes(&self) -> u64 {
        self.waiting.iter().map(|(_, _, bytes)| bytes).sum()
    }
}

/// Does this build run extensions: WebView2 runs them, or the browser
/// itself does, on Servo (`runtime::shared`).
pub fn supported() -> bool {
    cfg!(windows)
        || crate::webview::engine::Engine::current() == crate::webview::engine::Engine::Servo
}

/// Starts a thread named `name` that does `work` with `value` - work that
/// would hold up the thread it was asked on (the window's, the network
/// runtime's, the database's). If no thread can be started, `value` comes
/// back, so that whoever waits for an answer (a page) can be given one.
pub fn on_own_thread<T: Send + 'static>(
    name: &str,
    value: T,
    work: impl FnOnce(T) + Send + 'static,
) -> Result<(), T> {
    hand_over(
        |job| {
            std::thread::Builder::new()
                .name(name.into())
                .spawn(job)
                .map(drop)
        },
        value,
        work,
    )
}

/// [`on_own_thread`] with the starting of the thread left to `spawn`.
fn hand_over<T: Send + 'static>(
    spawn: impl FnOnce(Box<dyn FnOnce() + Send>) -> std::io::Result<()>,
    value: T,
    work: impl FnOnce(T) + Send + 'static,
) -> Result<(), T> {
    use std::sync::{Arc, Mutex};
    // The value waits where both sides can reach it: the thread takes it,
    // and if there is no thread it is still there to be given back.
    let slot = Arc::new(Mutex::new(Some(value)));
    let theirs = Arc::clone(&slot);
    let started = spawn(Box::new(move || {
        let value = theirs.lock().ok().and_then(|mut slot| slot.take());
        if let Some(value) = value {
            work(value);
        }
    }));
    match started {
        Ok(()) => Ok(()),
        Err(err) => {
            tracing::error!(%err, "cannot start a thread");
            // A job that never ran left the value where it was.
            match slot.lock().ok().and_then(|mut slot| slot.take()) {
                Some(value) => Err(value),
                None => Ok(()),
            }
        }
    }
}

/// What the engine made of the extensions it was told to have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineReport {
    /// Every extension it listed before it was told anything.
    pub listed: Vec<String>,
    /// The extensions it has now, and whether each one runs.
    pub present: Vec<(String, bool)>,
    /// Extensions it would not take, and what it said.
    pub refused: Vec<(String, String)>,
    /// Extensions it had that are not wanted any more.
    pub removed: Vec<String>,
    /// Extensions it listed that the browser never gave it - its own, such
    /// as its PDF viewer. They are left as they are.
    pub engines_own: Vec<String>,
    /// It could not be asked at all (extensions are not allowed in this
    /// run, or this engine has none).
    pub unavailable: Option<String>,
    /// What the engine's record said it had been given when it was told.
    pub given_before: Vec<String>,
    /// The answer came after the plan had been given up on.
    pub late: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_offer_never_takes_the_place_of_another() {
        let mut offers = Offers::new(3, 100);
        assert!(offers.insert("a".into(), "first", 10).is_empty());
        assert!(offers.insert("b".into(), "second", 10).is_empty());
        // A ticket that is not there takes nothing with it.
        assert_eq!(offers.remove("stale"), None);
        assert_eq!(offers.len(), 2);
        assert_eq!(offers.remove("a"), Some("first"));
        assert_eq!(offers.remove("a"), None);
        assert_eq!(offers.remove("b"), Some("second"));
        assert!(offers.is_empty());
    }

    #[test]
    fn only_too_many_offers_make_the_oldest_go() {
        let mut offers = Offers::new(3, 100);
        for ticket in ["a", "b", "c"] {
            assert!(offers.insert(ticket.into(), ticket, 10).is_empty());
        }
        assert_eq!(offers.insert("d".into(), "d", 10), ["a"]);
        assert_eq!(offers.len(), 3);
        // Too much in memory together: the oldest go, the newest stays
        // whatever its size.
        assert_eq!(offers.insert("e".into(), "e", 85), ["b", "c"]);
        assert_eq!(offers.insert("f".into(), "f", 500), ["d", "e"]);
        assert_eq!(offers.remove("f"), Some("f"));
        // The same ticket again replaces only itself.
        offers.insert("g".into(), "one", 1);
        offers.insert("g".into(), "two", 1);
        assert_eq!(offers.len(), 1);
        assert_eq!(offers.remove("g"), Some("two"));
    }

    #[test]
    fn work_goes_to_a_thread_of_its_own_by_name() {
        let (tx, rx) = std::sync::mpsc::channel();
        on_own_thread("velocity-test-work", 7, move |value| {
            let name = std::thread::current().name().map(str::to_string);
            let _ = tx.send((value, name));
        })
        .unwrap();
        assert_eq!(
            rx.recv_timeout(std::time::Duration::from_secs(10)).unwrap(),
            (7, Some("velocity-test-work".to_string()))
        );
    }

    #[test]
    fn without_a_thread_the_value_comes_back_to_be_answered() {
        let ran = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = ran.clone();
        let refused = hand_over(
            |_job| Err(std::io::Error::other("no more threads")),
            "the responder",
            move |_| flag.store(true, std::sync::atomic::Ordering::SeqCst),
        );
        assert_eq!(refused, Err("the responder"));
        assert!(!ran.load(std::sync::atomic::Ordering::SeqCst));
    }
}
