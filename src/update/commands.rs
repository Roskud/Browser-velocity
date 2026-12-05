//! IPC commands for checking and installing updates (see the module docs).

use serde_json::{json, Value};

use super::{UpdateError, UpdateStatus};
use crate::{
    app::shell::{state::Responder, App, Core, UserEvent},
    browser::{handlers::Handled, window::BrowserWindow},
    downloads,
    ui::ipc::CmdError,
};

fn error(code: &str, message: impl std::fmt::Display) -> CmdError {
    CmdError::new(code, message.to_string())
}

/// Starts a check for a newer version. `then` runs on the UI thread with the
/// result, after it has been stored on the core.
pub fn begin_check(core: &mut Core, then: impl FnOnce(&mut App, UpdateStatus) + Send + 'static) {
    let events = core.events.clone();
    // The build on Servo follows its own line of pre-releases, never the
    // stable browser's releases.
    let servo = on_servo();
    let url = if servo {
        super::releases_url()
    } else {
        super::latest_release_url()
    };
    core.proxy.download(
        url,
        "Velocity-Browser",
        super::MAX_METADATA_BYTES,
        super::CHECK_TIMEOUT,
        move |fetched| {
            let read = |bytes: &[u8]| {
                if servo {
                    super::servo_status(bytes, crate::VERSION, super::servo_number())
                } else {
                    super::parse_latest(bytes).map(|release| UpdateStatus::from_release(&release))
                }
            };
            let status = match fetched {
                Ok(bytes) => read(&bytes).unwrap_or_else(|err| UpdateStatus::failed(err.code())),
                Err(_) => UpdateStatus::failed(UpdateError::Network.code()),
            };
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                app.core.update_last = Some(status.clone());
                app.core.update_checked = true;
                then(app, status);
            })));
        },
    );
}

pub fn handle(
    _win: &mut BrowserWindow,
    core: &mut Core,
    command: &str,
    _raw: &Value,
    responder: Responder,
) -> Handled {
    match command {
        // The last check's result, or - before any check - just the current
        // version.
        "update.state" => {
            let status = core.update_last.clone().unwrap_or_else(|| {
                let mut status = UpdateStatus::unknown();
                if on_servo() {
                    status.current = format!("{}-servo.{}", status.current, super::servo_number());
                }
                status
            });
            Some(Ok(serde_json::to_value(status).unwrap_or(Value::Null)))
        }
        // Ask GitHub now; the answer goes back when it arrives.
        "update.check" => {
            begin_check(core, move |_app, status| {
                responder.send(Ok(serde_json::to_value(status).unwrap_or(Value::Null)));
            });
            None
        }
        // Fetch the installer of the latest release, check it against the
        // published checksum, run it, and quit so it can replace the files.
        "update.install" => {
            // What the check found for the build on Servo is a page to
            // download from: the installer here is the stable browser's.
            if on_servo() {
                return Some(Err(error(
                    "update_from_release_page",
                    "the build on Servo is updated from its release page",
                )));
            }
            if !cfg!(windows) {
                return Some(Err(error(
                    UpdateError::NotWindows.code(),
                    UpdateError::NotWindows,
                )));
            }
            let events = core.events.clone();
            core.proxy
                .fetch_update(super::INSTALL_TIMEOUT, move |result| match result {
                    Ok((name, bytes)) => {
                        let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                            match run_installer(&name, &bytes) {
                                Ok(()) => {
                                    responder.send(Ok(json!({ "launched": true })));
                                    app.core.queue(crate::app::shell::state::AppAction::Quit);
                                }
                                Err(err) => responder.send(Err(error("update_launch_failed", err))),
                            }
                        })));
                    }
                    Err(err) => responder.send(Err(error(err.code(), err))),
                });
            None
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

/// Is this the build on Servo?
fn on_servo() -> bool {
    crate::webview::engine::Engine::current() == crate::webview::engine::Engine::Servo
}

/// A safe-to-use file name for the installer, derived from the release
/// asset's own name, that still ends in `.exe` (by the time this is called
/// the name has already passed [`super::is_installer`], so this is never
/// anything but cosmetic, but a free function with nothing else to do stays
/// that way on purpose).
fn installer_filename(name: &str) -> String {
    let safe = downloads::sanitize_filename(name);
    if safe.to_ascii_lowercase().ends_with(".exe") {
        safe
    } else {
        format!("{safe}.exe")
    }
}

/// Writes the installer to a temporary file and launches it. The browser
/// quits afterwards so the installer can replace its own files.
fn run_installer(name: &str, bytes: &[u8]) -> std::io::Result<()> {
    // This process's id makes the path unpredictable: by the time it
    // exists, nothing could have pre-created or been watching it in
    // advance, unlike a name derived only from the (public) release
    // version. The same reasoning is why app::paths, app::shell::data and
    // app::shell::diagnose mix process::id() into their own temp paths.
    let path = std::env::temp_dir().join(format!(
        "velocity-update-{}-{}",
        std::process::id(),
        installer_filename(name)
    ));
    write_exclusively(&path, bytes)?;
    std::process::Command::new(&path).spawn()?;
    Ok(())
}

/// Creates `path` fresh (failing if anything is already there) and writes
/// `bytes` to it with no other process able to open it meanwhile, so the
/// already-verified bytes this function writes are exactly what ends up on
/// disk at that path - nothing else can plant different ones at the same
/// name first or in between.
#[cfg(windows)]
fn write_exclusively(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::{io::Write, os::windows::fs::OpenOptionsExt};
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path)?
        .write_all(bytes)
}

#[cfg(not(windows))]
fn write_exclusively(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?
        .write_all(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_filename_keeps_the_release_names_this_already_is() {
        assert_eq!(
            installer_filename("VelocityBrowser-0.1.7-setup.exe"),
            "VelocityBrowser-0.1.7-setup.exe"
        );
    }

    #[test]
    fn installer_filename_cannot_steer_out_of_the_temporary_directory() {
        // sanitize_filename keeps only the last path component.
        assert_eq!(installer_filename("../../evil"), "evil.exe");
        assert_eq!(installer_filename(r"C:\Windows\System32\cmd"), "cmd.exe");
        assert_eq!(installer_filename(""), "download.exe");
    }

    #[test]
    fn installer_filename_always_ends_in_exe() {
        assert!(installer_filename("not-an-installer").ends_with(".exe"));
        assert!(installer_filename("already.EXE")
            .to_ascii_lowercase()
            .ends_with(".exe"));
    }

    #[test]
    fn write_exclusively_writes_exactly_the_given_bytes() {
        let path = std::env::temp_dir().join(format!(
            "velocity-update-test-write-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        write_exclusively(&path, b"hello installer").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello installer");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn write_exclusively_refuses_to_overwrite_something_already_there() {
        let path = std::env::temp_dir().join(format!(
            "velocity-update-test-no-overwrite-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, b"planted by someone else").unwrap();
        // The real bytes must never land on top of whatever was already
        // sitting at this path - this is the TOCTOU the path's own
        // unpredictability is meant to make moot, verified the one way
        // that doesn't depend on actually winning or losing that race.
        assert!(write_exclusively(&path, b"the real installer").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"planted by someone else");
        std::fs::remove_file(&path).unwrap();
    }
}
