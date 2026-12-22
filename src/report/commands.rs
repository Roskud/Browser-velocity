//! IPC commands of the error report, for the Settings page alone (see the
//! module docs).

use std::{path::PathBuf, time::Duration};

use serde::Deserialize;
use serde_json::{json, Value};

use super::{Kind, Report, Sources};
use crate::{
    app::shell::{state::Responder, App, Core, UserEvent},
    browser::{handlers::Handled, window::BrowserWindow},
    ui::ipc::{args, CmdError},
};

/// How long the relay is waited for.
const SEND_TIMEOUT: Duration = Duration::from_secs(30);
/// The relay's answer is a few words: the address of the issue.
const ANSWER_LIMIT: usize = 16 * 1024;

/// The arguments of `report.preview`.
#[derive(Deserialize)]
struct Preview {
    #[serde(default)]
    kind: Kind,
}

/// The arguments of `report.send`: the report the user was shown, and what
/// they wrote.
#[derive(Deserialize)]
struct Send {
    #[serde(default)]
    kind: Kind,
    #[serde(default)]
    comment: String,
}

fn make_from(
    kind: Kind,
    dir: PathBuf,
    home: Option<String>,
    os: String,
    engine: Option<String>,
) -> Report {
    let read = |name: &str| std::fs::read(dir.join(name)).unwrap_or_default();
    // The rotated part first: the log goes on where it ends.
    let mut bytes = read("velocity.log.old");
    bytes.extend(read("velocity.log"));
    let log = String::from_utf8_lossy(&bytes);
    Report::new(&Sources {
        kind,
        version: crate::VERSION,
        os: &os,
        engine: engine.as_deref(),
        log: &log,
        home: home.as_deref(),
    })
}

/// The report as it would go now, made from the log on disk.
pub fn make(core: &Core, kind: Kind) -> Report {
    make_from(
        kind,
        core.paths.logs_dir(),
        std::env::var("USERPROFILE").ok(),
        crate::app::shell::platform::os_description(),
        crate::webview::engine_version(),
    )
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    match command {
        // What the user is shown before anything goes: the whole text, and
        // where it would go. Read off the UI thread to avoid stalling on disk I/O.
        "report.preview" => {
            let preview = match args::<Preview>(raw) {
                Ok(preview) => preview,
                Err(err) => return Some(Err(err)),
            };
            let dir = core.paths.logs_dir();
            let home = std::env::var("USERPROFILE").ok();
            let os = crate::app::shell::platform::os_description();
            let engine = crate::webview::engine_version();
            let relay_set = super::relay().is_some();
            std::thread::spawn(move || {
                let report = make_from(preview.kind, dir, home, os, engine);
                responder.send(Ok(json!({
                    "title": report.title(),
                    "text": report.markdown(),
                    "relay": relay_set,
                })));
            });
            None
        }
        // The same report, with the user's words: to the relay, or - in a
        // build without one - GitHub's form, filled in, in a new tab.
        "report.send" => {
            let send = match args::<Send>(raw) {
                Ok(send) => send,
                Err(err) => return Some(Err(err)),
            };
            let dir = core.paths.logs_dir();
            let home = std::env::var("USERPROFILE").ok();
            let os = crate::app::shell::platform::os_description();
            let engine = crate::webview::engine_version();
            let window = win.id();
            let events = core.events.clone();
            std::thread::spawn(move || {
                let report =
                    make_from(send.kind, dir, home, os, engine).with_comment(&send.comment);
                let relay = super::relay();
                let task = move |app: &mut App| {
                    let Some(relay) = relay else {
                        if let Some(win) = app.windows.get_mut(&window) {
                            win.open_url(
                                &mut app.core,
                                &report.issue_url(),
                                crate::browser::window::Disposition::Foreground,
                                None,
                            );
                        }
                        responder.send(Ok(json!({ "sent": false, "opened": true })));
                        return;
                    };
                    let body = serde_json::to_vec(&report.json()).unwrap_or_default();
                    app.core.proxy.post(
                        relay,
                        "Velocity-Report",
                        ANSWER_LIMIT,
                        SEND_TIMEOUT,
                        "application/json",
                        body,
                        move |answer| {
                            let result = match answer {
                                Ok(bytes) => {
                                    // The relay names the issue; only one of the
                                    // project's own is passed on to the page.
                                    let issue = serde_json::from_slice::<Value>(&bytes)
                                        .ok()
                                        .and_then(|value| {
                                            value
                                                .get("issue")
                                                .and_then(Value::as_str)
                                                .map(str::to_string)
                                        })
                                        .filter(|url| {
                                            url.starts_with(&format!(
                                                "https://github.com/{}/issues/",
                                                super::REPO
                                            ))
                                        });
                                    Ok(json!({ "sent": true, "issue": issue }))
                                }
                                Err(err) => {
                                    tracing::warn!(error = %err, "the error report could not be sent");
                                    Err(CmdError::new(err.code(), err.to_string()))
                                }
                            };
                            responder.send(result);
                        },
                    );
                };
                let _ = events.send_event(UserEvent::Task(Box::new(task)));
            });
            None
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("unknown command: {command}"),
        ))),
    }
}
