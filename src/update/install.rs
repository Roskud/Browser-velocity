//! Update launch protocol, independent of the window and process APIs.
#[cfg(any(shell, test))]
use std::io;
use std::time::{Duration, Instant};

pub(super) fn remaining(deadline: Instant, now: Instant) -> Result<Duration, super::UpdateError> {
    deadline
        .checked_duration_since(now)
        .filter(|left| !left.is_zero())
        .ok_or(super::UpdateError::Timeout)
}

/// Return whether the browser should quit. The reply is sent exactly once.
#[cfg(any(shell, test))]
pub(super) fn launch(
    deadline: Instant,
    spawn: impl FnOnce() -> io::Result<()>,
    reply: impl FnOnce(io::Result<()>),
) -> bool {
    // A worker can finish on time but spend the remaining budget in the UI queue.
    let result = remaining(deadline, Instant::now())
        .map_err(|_| io::Error::from(io::ErrorKind::TimedOut))
        .and_then(|_| spawn());
    let launched = result.is_ok();
    reply(result);
    launched
}

#[cfg(any(shell, test))]
use crate::ui::ipc::{CmdError, CmdResult};
#[cfg(any(shell, test))]
use std::sync::atomic::{AtomicBool, Ordering};

#[cfg(any(shell, test))]
/// One owner travels with the work, including fallback and the final UI task.
/// Dropping a cancelled task (or a worker that failed to start) releases it.
pub(super) struct Request {
    busy: &'static AtomicBool,
    pub(super) deadline: Instant,
    reply: Option<Box<dyn FnOnce(CmdResult) + Send>>,
}

#[cfg(any(shell, test))]
impl Request {
    pub(super) fn begin(
        busy: &'static AtomicBool,
        reply: impl FnOnce(CmdResult) + Send + 'static,
    ) -> Result<Self, CmdError> {
        busy.compare_exchange(false, true, Ordering::Acquire, Ordering::Relaxed)
            .map_err(|_| CmdError::new("update_busy", "another update is in progress"))?;
        Ok(Self {
            busy,
            deadline: Instant::now() + super::INSTALL_TIMEOUT,
            reply: Some(Box::new(reply)),
        })
    }

    pub(super) fn send(mut self, result: CmdResult) {
        if let Some(reply) = self.reply.take() {
            drop(self); // release before a retry triggered by the reply
            reply(result);
        }
    }

    pub(super) fn launch(
        self,
        spawn: impl FnOnce() -> io::Result<()>,
        success: serde_json::Value,
    ) -> bool {
        launch(self.deadline, spawn, |result| {
            self.send(result.map(|()| success).map_err(launch_error))
        })
    }
}

#[cfg(any(shell, test))]
impl Drop for Request {
    fn drop(&mut self) {
        self.busy.store(false, Ordering::Release);
        if let Some(reply) = self.reply.take() {
            reply(Err(CmdError::new(
                "update_interrupted",
                "update worker stopped before replying",
            )));
        }
    }
}

#[cfg(any(shell, test))]
pub(super) fn launch_error(err: io::Error) -> CmdError {
    let code = match err.kind() {
        io::ErrorKind::TimedOut => super::UpdateError::Timeout.code(),
        io::ErrorKind::PermissionDenied => "update_permission_denied",
        _ => "update_launch_failed",
    };
    CmdError::new(code, err.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    #[test]
    fn denied_launch_keeps_browser_open_and_retry_can_succeed() {
        let profile = tempfile::tempdir().unwrap();
        let attempts = Cell::new(0);
        let mut replies = Vec::new();
        for denied in [true, false] {
            let quit = launch(
                Instant::now() + super::super::INSTALL_TIMEOUT,
                || {
                    assert!(profile.path().is_dir());
                    attempts.set(attempts.get() + 1);
                    if denied {
                        Err(io::ErrorKind::PermissionDenied.into())
                    } else {
                        Ok(())
                    }
                },
                |result| replies.push((attempts.get(), result.map_err(|err| err.kind()))),
            );
            assert_eq!(quit, !denied);
        }
        assert_eq!(
            replies,
            [(1, Err(io::ErrorKind::PermissionDenied)), (2, Ok(()))]
        );
    }

    #[test]
    fn late_delta_failure_leaves_only_the_original_budget_for_installer() {
        let start = Instant::now();
        let end = start + crate::update::INSTALL_TIMEOUT;
        let mut requests = Vec::new();
        let mut request = |now| {
            let budget = remaining(end, now)?;
            requests.push(budget);
            Err::<(), _>(crate::update::UpdateError::Network)
        };
        // Fake network: delta fails with three seconds left. The fallback
        // fetches metadata, then attempts to start another request at expiry.
        let _ = request(start);
        let _ = request(end - Duration::from_secs(3));
        let expired = request(end);
        assert_eq!(
            requests,
            [crate::update::INSTALL_TIMEOUT, Duration::from_secs(3)]
        );
        assert_eq!(expired.unwrap_err().code(), "update_timeout");
    }

    #[tokio::test]
    async fn late_fetches_never_consult_the_network() {
        use crate::update::{fetch_and_verify_installer, fetch_delta, UpdateError};
        let profile = tempfile::tempdir().unwrap();
        let tls = crate::proxy::upstream::TlsSettings::with_roots(rustls::RootCertStore::empty())
            .unwrap();
        let route = |_: &str| panic!("network requested after deadline");
        let expired = Instant::now();
        assert_eq!(
            fetch_delta(&route, &tls, expired, profile.path().to_owned())
                .await
                .unwrap_err(),
            UpdateError::Timeout
        );
        assert_eq!(
            fetch_and_verify_installer(&route, &tls, expired)
                .await
                .unwrap_err(),
            UpdateError::Timeout
        );
    }

    #[test]
    fn late_staging_callback_cannot_spawn_or_quit() {
        let mut launches = 0;
        let mut replies = Vec::new();
        let quit = launch(
            Instant::now(),
            || {
                launches += 1;
                Ok(())
            },
            |r| replies.push(r.map_err(|e| e.kind())),
        );
        assert_eq!(launches, 0);
        assert!(!quit);
        assert_eq!(replies, [Err(io::ErrorKind::TimedOut)]);
    }

    #[test]
    fn concurrent_windows_share_one_download_and_one_launch() {
        use std::sync::{atomic::AtomicUsize, Barrier};
        static BUSY: AtomicBool = AtomicBool::new(false);
        let profile = tempfile::tempdir().unwrap();
        let start = Barrier::new(2);
        let admitted = Barrier::new(2);
        let downloads = AtomicUsize::new(0);
        let launches = AtomicUsize::new(0);
        let busy_errors = AtomicUsize::new(0);
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    start.wait();
                    let result = Request::begin(&BUSY, |response| assert!(response.is_ok()));
                    // Keep the accepted operation alive until both have tried.
                    admitted.wait();
                    match result {
                        Err(err) => {
                            assert_eq!(err.code, "update_busy");
                            busy_errors.fetch_add(1, Ordering::SeqCst);
                        }
                        Ok(request) => {
                            let download = || {
                                downloads.fetch_add(1, Ordering::SeqCst);
                                profile.path().join("mock-update.exe")
                            };
                            let path = download();
                            assert!(launch(
                                request.deadline,
                                || {
                                    assert!(path.starts_with(profile.path()));
                                    launches.fetch_add(1, Ordering::SeqCst);
                                    Ok(())
                                },
                                |r| {
                                    r.unwrap();
                                    request.send(Ok(serde_json::json!({"launched": true})));
                                }
                            ));
                        }
                    }
                });
            }
        });
        assert_eq!(
            [downloads, launches, busy_errors].map(|n| n.into_inner()),
            [1, 1, 1]
        );
        assert!(!BUSY.load(Ordering::Acquire));
    }

    #[test]
    fn concurrent_request_guard_releases_on_error_and_dropped_worker() {
        static BUSY: AtomicBool = AtomicBool::new(false);
        let (tx, rx) = std::sync::mpsc::channel();
        let reply = tx.clone();
        let first = Request::begin(&BUSY, move |r| reply.send(r).unwrap()).unwrap();
        first.send(Err(CmdError::new("update_network", "offline")));
        assert_eq!(rx.try_recv().unwrap().unwrap_err().code, "update_network");
        let worker = Request::begin(&BUSY, move |r| tx.send(r).unwrap()).unwrap();
        drop(worker);
        assert_eq!(
            rx.try_recv().unwrap().unwrap_err().code,
            "update_interrupted"
        );
        let retry = Request::begin(&BUSY, |r| assert!(r.is_ok())).unwrap();
        retry.send(Ok(serde_json::Value::Null));
    }

    #[test]
    fn concurrent_retry_after_denied_or_expired_launch() {
        static BUSY: AtomicBool = AtomicBool::new(false);
        for code in ["update_permission_denied", "update_timeout"] {
            let (tx, rx) = std::sync::mpsc::channel();
            let mut request = Request::begin(&BUSY, move |r| tx.send(r).unwrap()).unwrap();
            if code == "update_timeout" {
                request.deadline = Instant::now();
            }
            assert!(!request.launch(
                || {
                    assert_eq!(code, "update_permission_denied");
                    Err(io::ErrorKind::PermissionDenied.into())
                },
                serde_json::json!({"launched": true}),
            ));
            assert_eq!(rx.recv().unwrap().unwrap_err().code, code);
            assert!(!BUSY.load(Ordering::Acquire));
        }
    }
}
