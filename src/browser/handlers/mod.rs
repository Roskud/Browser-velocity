//! IPC command handling.
//!
//! Every message goes through the same gate before any handler sees it:
//!
//! 1. the sender's [`Principal`] is derived from the WebView the message
//!    arrived on and the URL of the sending document (never from the message),
//! 2. the message is parsed and its command name and token validated,
//! 3. the capability table decides whether that principal may call that
//!    command.
//!
//! Handlers either answer immediately (`Some(result)`) or keep the
//! [`Responder`] and answer later (`None`), e.g. after a database query.

mod data;
mod system;
mod tabs;
mod tools;
mod ui;

use serde_json::Value;

pub use data::set_setting;
pub use system::rotate_proxy_now;

use super::window::{BrowserWindow, ViewRole};
use crate::{
    app::shell::{state::Responder, Core},
    security::{ipc::is_allowed, principal_for, Principal, ViewKind},
    tabs::TabId,
    ui::ipc::{parse_request, reply_script, CmdError, CmdResult},
    webview::events::ViewId,
};

/// Who is calling and from where.
pub struct Caller {
    pub principal: Principal,
    pub role: ViewRole,
    /// The tab the calling document lives in, for internal pages.
    pub tab: Option<TabId>,
}

/// A handler's answer: immediate, or deferred through the responder.
pub type Handled = Option<CmdResult>;

pub fn handle_ipc(
    win: &mut BrowserWindow,
    core: &mut Core,
    view: ViewId,
    role: ViewRole,
    source_url: &str,
    body: &str,
) {
    let kind = match role {
        ViewRole::Chrome => ViewKind::Chrome,
        ViewRole::Overlay => ViewKind::Overlay,
        ViewRole::Tab(_) => ViewKind::Content,
        ViewRole::Detached | ViewRole::ExtensionPopup | ViewRole::Peek => return,
    };
    let principal = principal_for(kind, source_url, core.flavor);
    if principal == Principal::Web {
        // Unreachable for tabs (the WebView layer drops such messages), but
        // the UI WebViews are checked here as well.
        tracing::warn!("dropped a message from an untrusted document");
        return;
    }
    let request = match parse_request(body) {
        Ok(request) => request,
        Err(err) => {
            tracing::warn!(%err, "malformed IPC message");
            return;
        }
    };
    win.remember_token(role, &request.token);
    let responder = core.responder(win.id(), view, &request.token, request.id);
    if !is_allowed(principal, &request.cmd) {
        tracing::warn!(command = %request.cmd, ?principal, "command not permitted for this document");
        reply_now(
            win,
            role,
            &request.token,
            request.id,
            &Err(CmdError::forbidden()),
        );
        return;
    }
    crate::app::shell::watchdog::note(&request.cmd);
    let caller = Caller {
        principal,
        role,
        tab: match role {
            ViewRole::Tab(tab) => Some(tab),
            _ => None,
        },
    };
    let namespace = request.cmd.split('.').next().unwrap_or("");
    let handled = match namespace {
        "chrome" | "window" | "overlay" | "command" | "find" | "infobar" | "permission"
        | "contextmenu" | "ui" => ui::handle(win, core, &caller, &request.cmd, &request.args),
        "tabs" | "nav" | "omnibox" => {
            tabs::handle(win, core, &caller, &request.cmd, &request.args, responder)
        }
        "settings" | "search" | "history" | "bookmarks" | "downloads" | "newtab" | "onboarding" => {
            data::handle(win, core, &caller, &request.cmd, &request.args, responder)
        }
        "peek" | "selection" | "notes" => {
            tools::handle(win, core, &caller, &request.cmd, &request.args, responder)
        }
        _ => system::handle(win, core, &caller, &request.cmd, &request.args, responder),
    };
    if let Some(result) = handled {
        reply_now(win, role, &request.token, request.id, &result);
    }
}

fn reply_now(win: &BrowserWindow, role: ViewRole, token: &str, id: u64, result: &CmdResult) {
    if let Some(script) = reply_script(token, id, result) {
        win.eval_in(role, &script);
    }
}

/// Shorthand for an immediate success with no data.
pub(super) fn done() -> Handled {
    Some(Ok(Value::Null))
}

pub(super) fn unknown(command: &str) -> Handled {
    Some(Err(CmdError::new(
        "unknown_command",
        format!("no handler for '{command}'"),
    )))
}

/// Runs database work off the UI thread and replies with its result.
pub(super) fn db<F>(core: &Core, responder: Responder, work: F) -> Handled
where
    F: FnOnce(&mut rusqlite::Connection) -> CmdResult + Send + 'static,
{
    core.db_reply(responder, work);
    None
}

pub(super) fn to_value<T: serde::Serialize>(value: T) -> CmdResult {
    serde_json::to_value(value).map_err(CmdError::internal)
}
