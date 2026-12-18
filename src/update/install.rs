//! Update launch protocol, independent of the window and process APIs.
use std::io;

/// Return whether the browser should quit. The reply is sent exactly once.
pub(super) fn launch(
    spawn: impl FnOnce() -> io::Result<()>,
    reply: impl FnOnce(io::Result<()>),
) -> bool {
    let result = spawn();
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
}
