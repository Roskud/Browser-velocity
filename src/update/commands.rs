//! IPC commands for checking and installing updates (see the module docs).

use serde_json::{json, Value};

use super::{UpdateError, UpdateStatus};
use crate::{
    app::shell::{state::Responder, App, Core, UserEvent},
    browser::{handlers::Handled, window::BrowserWindow},
    ui::ipc::CmdError,
};

fn error(code: &str, message: impl std::fmt::Display) -> CmdError {
    CmdError::new(code, message.to_string())
}

/// Starts a check for a newer version. `then` runs on the UI thread with the
/// result, after it has been stored on the core.
pub fn begin_check(core: &mut Core, then: impl FnOnce(&mut App, UpdateStatus) + Send + 'static) {
    let events = core.events.clone();
    core.proxy.download(
        super::latest_release_url(),
        "Velocity-Browser",
        super::MAX_METADATA_BYTES,
        super::CHECK_TIMEOUT,
        move |fetched| {
            let status = match fetched {
                Ok(bytes) => match super::parse_latest(&bytes) {
                    Ok(release) => UpdateStatus::from_release(&release),
                    Err(err) => UpdateStatus::failed(err.code()),
                },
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
            let status = core
                .update_last
                .clone()
                .unwrap_or_else(UpdateStatus::unknown);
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

/// Writes the installer to a temporary file and launches it. The browser
/// quits afterwards so the installer can replace its own files.
fn run_installer(name: &str, bytes: &[u8]) -> std::io::Result<()> {
    // A plain file name: it cannot be steered out of the temporary directory.
    let safe: String = name
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        .collect();
    let safe = if safe.is_empty() {
        "velocity-setup.exe".to_string()
    } else {
        safe
    };
    let path = std::env::temp_dir().join(safe);
    std::fs::write(&path, bytes)?;
    std::process::Command::new(&path).spawn()?;
    Ok(())
}
