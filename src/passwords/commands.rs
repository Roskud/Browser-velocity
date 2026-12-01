//! IPC commands of the saved passwords. Who may call them is decided by the
//! capability table in `security::ipc`: the Settings page alone.
//!
//! A password leaves the database only through `passwords.reveal`, and
//! leaves the browser only as the answer to that one request. The list,
//! the import report and the deletions never carry one.

use serde::Deserialize;
use serde_json::{json, Value};
use std::fmt;
use zeroize::Zeroize;

use crate::{
    app::shell::{state::Responder, Core},
    browser::handlers::Handled,
    passwords::{self, Error},
    ui::ipc::{args, CmdError},
};

impl From<Error> for CmdError {
    fn from(err: Error) -> CmdError {
        CmdError::new(err.code(), err.to_string())
    }
}

/// The payload of `passwords.import`: the export, as the page read it.
#[derive(Deserialize)]
struct ImportPayload {
    text: String,
}

/// The export holds the passwords in clear, so it is never printed.
impl fmt::Debug for ImportPayload {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ImportPayload")
            .field("text", &"(redacted)")
            .finish()
    }
}

/// The payload of `passwords.reveal` and `passwords.delete`: one entry.
#[derive(Debug, Deserialize)]
struct IdPayload {
    id: i64,
}

macro_rules! parse {
    ($raw:expr) => {
        match args($raw) {
            Ok(value) => value,
            Err(err) => return Some(Err(err)),
        }
    };
}

/// Handles `passwords.*`. The database work runs on its worker thread and
/// the answer is sent from there.
pub fn handle(core: &Core, command: &str, raw: &Value, responder: Responder) -> Handled {
    match command {
        "passwords.list" => {
            let vault = core.vault.clone();
            core.db_reply(responder, move |conn| {
                let saved = passwords::list(conn)?;
                Ok(json!({ "passwords": saved, "persistent": vault.is_persistent() }))
            });
            None
        }
        "passwords.import" => {
            let import: ImportPayload = parse!(raw);
            let vault = core.vault.clone();
            core.db_reply(responder, move |conn| {
                let mut text = import.text;
                let result = passwords::import_csv(conn, vault.as_ref(), &text);
                // Wipes our copy only; the IPC body and JSON args are not ours to wipe.
                text.zeroize();
                let report = result?;
                tracing::info!(
                    imported = report.imported,
                    duplicates = report.duplicates,
                    skipped = report.skipped.len(),
                    not_read = report.not_read,
                    "saved passwords imported"
                );
                Ok(serde_json::to_value(report)?)
            });
            None
        }
        "passwords.reveal" => {
            let reveal: IdPayload = parse!(raw);
            let vault = core.vault.clone();
            core.db_reply(responder, move |conn| {
                // The one place a password becomes text: the answer to this request.
                let secret = passwords::reveal(conn, vault.as_ref(), reveal.id)?;
                Ok(json!({ "password": secret.expose() }))
            });
            None
        }
        "passwords.delete" => {
            let delete: IdPayload = parse!(raw);
            let vault = core.vault.clone();
            core.db_reply(responder, move |conn| {
                Ok(json!({ "deleted": passwords::delete(conn, vault.as_ref(), delete.id)? }))
            });
            None
        }
        "passwords.clear" => {
            let vault = core.vault.clone();
            core.db_reply(responder, move |conn| {
                let removed = passwords::delete_all(conn, vault.as_ref())?;
                tracing::info!(removed, "saved passwords deleted");
                Ok(json!({ "removed": removed }))
            });
            None
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A payload that is missing or has the wrong type is refused with the
    /// code every other command answers with; a right one is read.
    #[test]
    fn a_missing_or_wrongly_typed_payload_is_refused() {
        for raw in [json!({}), json!({ "text": 3 }), Value::Null] {
            let refused = args::<ImportPayload>(&raw).unwrap_err();
            assert_eq!(refused.code, "invalid_argument", "{raw}");
        }
        for raw in [json!({}), json!({ "id": "4" }), json!({ "id": 1.5 })] {
            let refused = args::<IdPayload>(&raw).unwrap_err();
            assert_eq!(refused.code, "invalid_argument", "{raw}");
        }
        assert_eq!(args::<IdPayload>(&json!({ "id": 4 })).unwrap().id, 4);
        assert_eq!(
            args::<ImportPayload>(&json!({ "text": "a,b" }))
                .unwrap()
                .text,
            "a,b"
        );
    }
}
