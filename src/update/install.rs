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
}
