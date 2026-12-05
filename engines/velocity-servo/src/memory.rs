//! Memory pages freed when views close go back to the system.
//!
//! On Linux with glibc, memory a closed view freed stays with the process:
//! malloc keeps it in its arenas for later. Measured with the self-test's
//! `many_tabs_memory` (Xvfb, 20 tabs): unloaded, the tabs still held
//! 185 MB of the 232 MB they took; with `malloc_trim` after their views
//! closed, 4 MB. A quiet moment after the last view closed is waited for,
//! and the trim runs on a thread of its own, never on the window's.

use std::sync::OnceLock;
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::time::Duration;

/// How long no view has closed before the memory is handed back.
const QUIET: Duration = Duration::from_secs(3);

/// Tells that a view closed: once views stop closing for a moment, the
/// memory they freed is handed back to the system.
pub fn view_closed() {
    static WORKER: OnceLock<Option<Sender<()>>> = OnceLock::new();
    let worker = WORKER.get_or_init(|| {
        if !trims() {
            return None;
        }
        let (send, receive) = mpsc::channel::<()>();
        std::thread::Builder::new()
            .name("velocity-memory".into())
            .spawn(move || {
                while receive.recv().is_ok() {
                    // More views closing (a window of tabs) is waited out.
                    loop {
                        match receive.recv_timeout(QUIET) {
                            Ok(()) => continue,
                            Err(RecvTimeoutError::Timeout) => break,
                            Err(RecvTimeoutError::Disconnected) => return,
                        }
                    }
                    give_back();
                }
            })
            .ok()
            .map(|_| send)
    });
    if let Some(worker) = worker {
        let _ = worker.send(());
    }
}

/// Whether this system's allocator keeps freed memory that can be asked
/// back.
const fn trims() -> bool {
    cfg!(all(target_os = "linux", target_env = "gnu"))
}

#[cfg(all(target_os = "linux", target_env = "gnu"))]
fn give_back() {
    unsafe extern "C" {
        fn malloc_trim(pad: usize) -> i32;
    }
    let started = std::time::Instant::now();
    // SAFETY: glibc's malloc_trim takes any padding and is safe to call
    // from any thread at any time.
    let released = unsafe { malloc_trim(0) };
    tracing::debug!(
        released = released != 0,
        ms = started.elapsed().as_millis() as u64,
        "freed memory handed back to the system"
    );
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
fn give_back() {}
