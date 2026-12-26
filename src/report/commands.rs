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

/// Maximum bytes read from the tail of each rotated/current log file so an
/// unexpectedly huge log cannot exhaust memory when previewing or sending.
const MAX_LOG_READ_BYTES: u64 = 2 * 1024 * 1024;

/// Reads up to the last `limit` bytes of `path`, aligning past a partial
/// leading line when truncated.
fn read_log_tail(path: &std::path::Path, limit: u64) -> Vec<u8> {
    use std::io::{Read, Seek, SeekFrom};
    let Ok(mut file) = std::fs::File::open(path) else {
        return Vec::new();
    };
    let Ok(len) = file.metadata().map(|m| m.len()) else {
        return Vec::new();
    };
    let truncated = len > limit;
    if truncated && file.seek(SeekFrom::End(-(limit as i64))).is_err() {
        return Vec::new();
    }
    let mut bytes = Vec::with_capacity(len.min(limit) as usize);
    if file.take(limit).read_to_end(&mut bytes).is_err() {
        return Vec::new();
    }
    if truncated {
        if let Some(nl) = bytes.iter().position(|&b| b == b'\n') {
            bytes.drain(..=nl);
        }
    }
    bytes
}

/// Accepts only canonical numeric issue URLs inside the project repository.
fn is_repo_issue_url(url: &str, repo: &str) -> bool {
    let prefix = format!("https://github.com/{repo}/issues/");
    let Some(num) = url.strip_prefix(&prefix) else {
        return false;
    };
    !num.is_empty() && num.bytes().all(|b| b.is_ascii_digit())
}

fn make_from(
    kind: Kind,
    dir: PathBuf,
    home: Option<String>,
    os: String,
    engine: Option<String>,
) -> Report {
    // The rotated part first: the log goes on where it ends.
    let mut bytes = read_log_tail(&dir.join("velocity.log.old"), MAX_LOG_READ_BYTES);
    bytes.extend(read_log_tail(&dir.join("velocity.log"), MAX_LOG_READ_BYTES));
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
            if std::thread::Builder::new()
                .name("velocity-report-preview".into())
                .spawn(move || {
                    let report = make_from(preview.kind, dir, home, os, engine);
                    responder.send(Ok(json!({
                        "title": report.title(),
                        "text": report.markdown(),
                        "relay": relay_set,
                    })));
                })
                .is_err()
            {
                return Some(Err(CmdError::new(
                    "report_unavailable",
                    "could not start report preview worker",
                )));
            }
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
            if std::thread::Builder::new()
                .name("velocity-report-send".into())
                .spawn(move || {
                    let report =
                        make_from(send.kind, dir, home, os, engine).with_comment(&send.comment);
                    let relay = super::relay();
                    let task = move |app: &mut App| {
                        let Some(relay) = relay else {
                            let opened = if let Some(win) = app.windows.get_mut(&window) {
                                win.open_url(
                                    &mut app.core,
                                    &report.issue_url(),
                                    crate::browser::window::Disposition::Foreground,
                                    None,
                                );
                                true
                            } else {
                                false
                            };
                            responder.send(Ok(json!({ "sent": false, "opened": opened })));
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
                                        // The relay names the issue; only a canonical
                                        // numeric issue of the project's own is passed on.
                                        let issue = serde_json::from_slice::<Value>(&bytes)
                                            .ok()
                                            .and_then(|value| {
                                                value
                                                    .get("issue")
                                                    .and_then(Value::as_str)
                                                    .map(str::to_string)
                                            })
                                            .filter(|url| is_repo_issue_url(url, super::REPO));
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
                })
                .is_err()
            {
                return Some(Err(CmdError::new(
                    "report_unavailable",
                    "could not start report sender worker",
                )));
            }
            None
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("unknown command: {command}"),
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn is_repo_issue_url_accepts_only_numeric_repo_issues() {
        assert!(is_repo_issue_url(
            "https://github.com/Roskud/Browser-velocity/issues/42",
            super::super::REPO
        ));
        for bad in [
            "https://github.com/Roskud/Browser-velocity/issues/",
            "https://github.com/Roskud/Browser-velocity/issues/42?x=1",
            "https://github.com/Roskud/Browser-velocity/issues/42#top",
            "https://github.com/Roskud/Browser-velocity/issues/42/comments",
            "https://github.com/Roskud/Browser-velocity/issues/../../evil",
            "https://github.com/other/repo/issues/42",
            "http://github.com/Roskud/Browser-velocity/issues/42",
        ] {
            assert!(!is_repo_issue_url(bad, super::super::REPO), "{bad}");
        }
    }

    #[test]
    fn read_log_tail_bounds_large_files_and_aligns_to_newline() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("velocity.log");
        let content = "line-1-old-padding\nline-2-middle\nline-3-latest\n";
        std::fs::write(&path, content).unwrap();
        assert_eq!(read_log_tail(&path, 1024), content.as_bytes());
        let tail = read_log_tail(&path, 25);
        assert_eq!(String::from_utf8(tail).unwrap(), "line-3-latest\n");
        assert!(read_log_tail(&dir.path().join("missing.log"), 64).is_empty());
    }
}
