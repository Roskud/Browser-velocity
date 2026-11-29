//! IPC commands of the extensions page.
//!
//! Installing is two steps, with the user between them:
//!
//! 1. a package is read - sent by the page piece by piece (a file the user
//!    chose), or fetched from the Chrome Web Store - and what it is and what
//!    it asks for goes back to the page under a ticket;
//! 2. the page shows that to the user, and only their yes (`install` with
//!    the ticket) writes anything.
//!
//! The page never names a file or a directory of this computer, and is
//! never told one.

use std::{thread, time::Duration};

use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    id::{is_valid_id, page_url},
    package::{Package, MAX_PACKAGE_BYTES},
    store::{self, Installed, StoreError},
    webstore, EngineReport,
};
use crate::{
    app::shell::{state::Responder, App, Core, UserEvent},
    browser::{
        handlers::{Caller, Handled},
        layout::Rect,
        window::{BrowserWindow, ViewRole},
    },
    proxy::download::DownloadError,
    storage::Db,
    tabs::InsertAt,
    ui::ipc::{args, CmdError},
};

/// Bytes of a package a page sends in one message (before base64).
pub const PIECE_BYTES: usize = 1024 * 1024;
/// How long fetching a package from the store may take.
const FETCH_TIMEOUT: Duration = Duration::from_secs(180);

/// A package on its way from the page, piece by piece.
pub struct Upload {
    id: String,
    expected: usize,
    bytes: Vec<u8>,
}

/// A package that was read and judged, waiting for the user's yes.
pub struct Pending {
    ticket: String,
    package: Package,
    source: &'static str,
}

fn token() -> String {
    let mut bytes = [0u8; 16];
    // Not a secret: it only tells one upload or one offer from another.
    let _ = getrandom::fill(&mut bytes);
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn error(code: &str, message: impl std::fmt::Display) -> CmdError {
    CmdError::new(code, message.to_string())
}

fn store_error(err: StoreError) -> CmdError {
    match err {
        StoreError::Blocked(_) => error("extension_blocked", err),
        StoreError::Io(_) => error("extension_write_failed", err),
        StoreError::AnotherIdentity => error("extension_another_identity", err),
        StoreError::Storage(err) => err.into(),
    }
}

fn download_error(err: DownloadError) -> CmdError {
    match err {
        // The store answers "no content" when it has no package of that
        // identifier for this engine.
        DownloadError::Status(204 | 404) => error(
            "extension_not_in_store",
            "the store has no such extension for this browser",
        ),
        other => error(other.code(), other),
    }
}

/// What is needed to read a package away from the UI thread and come back.
struct Reader {
    events: tao::event_loop::EventLoopProxy<UserEvent>,
    db: Db,
    languages: Vec<String>,
}

impl Reader {
    fn new(core: &Core) -> Reader {
        Reader {
            events: core.events.clone(),
            db: core.db.clone(),
            languages: vec![core.language.clone(), "en".to_string()],
        }
    }

    /// Reads `bytes` as a package and offers it to the user. If `expected`
    /// is given, the package must be proven to be that extension.
    fn read(
        self,
        bytes: Vec<u8>,
        source: &'static str,
        expected: Option<String>,
        responder: Responder,
    ) {
        let languages: Vec<&str> = self.languages.iter().map(String::as_str).collect();
        let package = match Package::from_bytes(&bytes, &languages) {
            Ok(package) => package,
            Err(err) => return responder.send(Err(error(err.code(), err))),
        };
        drop(bytes);
        if let Some(expected) = expected {
            if package.id != expected || !package.verified {
                return responder.send(Err(error(
                    "extension_bad_signature",
                    "the store sent a package that is not the extension asked for",
                )));
            }
        }
        let id = package.id.clone();
        let events = self.events;
        self.db.spawn(
            move |conn| store::get(conn, &id),
            move |installed| {
                let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                    let ticket = token();
                    let offer = offer_of(&ticket, &package, source, installed.ok().flatten());
                    app.core.extension_pending = Some(Pending {
                        ticket,
                        package,
                        source,
                    });
                    responder.send(Ok(offer));
                })));
            },
        );
    }
}

/// What the page is told about a package before the user decides.
fn offer_of(ticket: &str, package: &Package, source: &str, installed: Option<Installed>) -> Value {
    json!({
        "ticket": ticket,
        "id": package.id,
        "name": package.name,
        "description": package.description,
        "version": package.manifest.version,
        "manifest_version": package.manifest.manifest_version,
        "origin": package.origin.as_str(),
        "source": source,
        "verified": package.verified,
        "files": package.file_count(),
        "bytes": package.total_bytes,
        "icon": package.icon.as_ref().map(|(kind, image)| format!(
            "data:{kind};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(image)
        )),
        "assessment": package.assessment,
        "replaces": installed.map(|installed| json!({ "version": installed.version })),
    })
}

/// The list of extensions as the page shows it.
fn list_of(installed: &[Installed], core_state: &ListState) -> Value {
    let extensions: Vec<Value> = installed
        .iter()
        .map(|extension| {
            let mut value = serde_json::to_value(extension).unwrap_or(Value::Null);
            value["problem"] = core_state
                .problems
                .get(&extension.id)
                .map(|problem| Value::String(problem.clone()))
                .unwrap_or(Value::Null);
            value
        })
        .collect();
    json!({
        "supported": cfg!(windows),
        "running": core_state.allowed,
        // An extension should run, and the engine was started without
        // extensions: it will after a restart.
        "restart_needed": !core_state.allowed && installed.iter().any(|extension| extension.enabled),
        // Held back with the pages of ordinary tabs, until the restart a
        // mandatory proxy waits for (see `Core::extensions_held`).
        "held": core_state.held,
        "piece_bytes": PIECE_BYTES,
        "max_bytes": MAX_PACKAGE_BYTES,
        "extensions": extensions,
    })
}

struct ListState {
    allowed: bool,
    held: bool,
    problems: std::collections::HashMap<String, String>,
}

impl ListState {
    fn of(core: &Core) -> ListState {
        ListState {
            allowed: core.extensions_allowed,
            held: core.extensions_held(),
            problems: core.extension_problems.clone(),
        }
    }
}

/// While extensions are held back nothing new is given to the engine: an
/// extension is running from the moment the engine has it until the moment
/// it is switched off there, and that moment would be enough for a request.
fn held_error() -> CmdError {
    error(
        "extension_held",
        "extensions are held back until the browser is restarted",
    )
}

/// Answers with the list after the engines have been told what changed.
fn reply_with_list(app: &mut App, responder: Responder, extra: Value) {
    let state_after = |app: &App| ListState::of(&app.core);
    app.sync_extensions(Box::new(move |app, _report: &EngineReport| {
        let state = state_after(app);
        app.core.db_reply(responder, move |conn| {
            let mut value = list_of(&store::list(conn)?, &state);
            if let (Some(target), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
                for (key, entry) in extra {
                    target.insert(key.clone(), entry.clone());
                }
            }
            Ok(value)
        });
    }));
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    caller: &Caller,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    macro_rules! parse {
        ($ty:ty) => {
            match args::<$ty>(raw) {
                Ok(value) => value,
                Err(err) => return Some(Err(err)),
            }
        };
    }
    #[derive(Deserialize)]
    struct ById {
        id: String,
    }
    #[derive(Deserialize)]
    struct ByTicket {
        ticket: String,
    }
    match command {
        // The extension a page of the store asked for, once.
        "extensions.take_offer" => Some(Ok(json!({ "id": win.store_offer.take() }))),
        // Settings asks for an extension of the store to be offered: the
        // page of extensions does that, the way it offers any other.
        "extensions.suggest" => {
            let by_id = parse!(ById);
            if !super::id::is_valid_id(&by_id.id) {
                return Some(Err(CmdError::invalid("not the identifier of an extension")));
            }
            win.store_offer = Some(by_id.id);
            win.open_internal(core, crate::navigation::InternalPage::Extensions);
            // An open page of extensions takes the offer now.
            win.broadcast_page_event("extensions.offer", &Value::Null);
            Some(Ok(Value::Null))
        }
        "extensions.list" => {
            let state = ListState::of(core);
            core.db_reply(responder, move |conn| {
                Ok(list_of(&store::list(conn)?, &state))
            });
            None
        }

        // ---- a package from a file the user chose ---------------------------
        "extensions.upload_begin" => {
            #[derive(Deserialize)]
            struct Begin {
                size: u64,
            }
            let begin = parse!(Begin);
            if begin.size == 0 || begin.size > MAX_PACKAGE_BYTES {
                return Some(Err(error(
                    "extension_too_large",
                    "the file is empty or larger than a package may be",
                )));
            }
            let upload = Upload {
                id: token(),
                expected: begin.size as usize,
                bytes: Vec::new(),
            };
            let id = upload.id.clone();
            // One at a time: a new one replaces what was under way.
            core.extension_upload = Some(upload);
            Some(Ok(json!({ "upload": id, "piece_bytes": PIECE_BYTES })))
        }
        "extensions.upload_piece" => {
            #[derive(Deserialize)]
            struct Piece {
                upload: String,
                data: String,
            }
            let piece = parse!(Piece);
            let Some(upload) = core
                .extension_upload
                .as_mut()
                .filter(|upload| upload.id == piece.upload)
            else {
                return Some(Err(error("extension_upload_gone", "no such upload")));
            };
            let decoded = base64::engine::general_purpose::STANDARD.decode(piece.data.as_bytes());
            let fits = decoded.as_ref().is_ok_and(|bytes| {
                bytes.len() <= PIECE_BYTES && upload.bytes.len() + bytes.len() <= upload.expected
            });
            match decoded {
                Ok(bytes) if fits => {
                    upload.bytes.extend_from_slice(&bytes);
                    Some(Ok(json!({ "received": upload.bytes.len() })))
                }
                _ => {
                    core.extension_upload = None;
                    Some(Err(error(
                        "extension_upload_gone",
                        "a piece that does not fit",
                    )))
                }
            }
        }
        "extensions.upload_end" => {
            #[derive(Deserialize)]
            struct End {
                upload: String,
            }
            let end = parse!(End);
            let Some(upload) = core
                .extension_upload
                .take()
                .filter(|upload| upload.id == end.upload && upload.bytes.len() == upload.expected)
            else {
                return Some(Err(error(
                    "extension_upload_gone",
                    "the upload is incomplete",
                )));
            };
            let reader = Reader::new(core);
            let spawned = thread::Builder::new()
                .name("velocity-extension-read".into())
                .spawn(move || reader.read(upload.bytes, "", None, responder));
            match spawned {
                Ok(_) => None,
                Err(err) => {
                    tracing::error!(%err, "cannot start a thread to read a package");
                    // The responder went with the closure; the page gives up
                    // waiting by its own timeout.
                    None
                }
            }
        }

        // ---- a package from the store ---------------------------------------
        "extensions.fetch" => {
            #[derive(Deserialize)]
            struct Fetch {
                text: String,
            }
            let fetch = parse!(Fetch);
            let reference = match webstore::parse_reference(&fetch.text) {
                Ok(reference) => reference,
                Err(err) => return Some(Err(error(err.code(), err))),
            };
            // With the system's proxy settings or a PAC script the engine
            // finds its own way out, and this downloader does not know it:
            // it would connect directly, which is not how the tabs go.
            if matches!(
                core.settings.proxy_mode,
                crate::proxy::config::ProxyMode::System | crate::proxy::config::ProxyMode::Pac
            ) {
                return Some(Err(error(
                    "download_route_unknown",
                    "with the system proxy settings or a PAC script the browser cannot fetch a package the way tabs go",
                )));
            }
            let version = crate::webview::engine_version();
            let address = webstore::package_address(&reference, version.as_deref());
            let reader = Reader::new(core);
            let expected = reference.id.clone();
            core.proxy.download(
                address,
                "Velocity-Browser",
                MAX_PACKAGE_BYTES as usize,
                FETCH_TIMEOUT,
                move |fetched| match fetched {
                    Ok(bytes) => reader.read(bytes, "chrome_web_store", Some(expected), responder),
                    Err(err) => responder.send(Err(download_error(err))),
                },
            );
            None
        }

        // ---- the user's answer ----------------------------------------------
        "extensions.discard" => {
            let discard = parse!(ByTicket);
            if core
                .extension_pending
                .as_ref()
                .is_some_and(|pending| pending.ticket == discard.ticket)
            {
                core.extension_pending = None;
            }
            Some(Ok(Value::Null))
        }
        "extensions.install" => {
            let install = parse!(ByTicket);
            if core.extensions_held() {
                // The offer stays, for when nothing is held back any more.
                return Some(Err(held_error()));
            }
            let Some(pending) = core
                .extension_pending
                .take()
                .filter(|pending| pending.ticket == install.ticket)
            else {
                return Some(Err(error(
                    "extension_offer_gone",
                    "this offer is not there any more; choose the package again",
                )));
            };
            let root = store::root_of(core.profile_paths.dir());
            core.db_then(
                move |conn| {
                    Ok(store::install(
                        conn,
                        &root,
                        &pending.package,
                        pending.source,
                    ))
                },
                move |app, installed| {
                    let installed: Result<Installed, CmdError> = match installed {
                        Ok(Ok(installed)) => Ok(installed),
                        Ok(Err(err)) => Err(store_error(err)),
                        Err(err) => Err(err.into()),
                    };
                    match installed {
                        Ok(installed) => {
                            reply_with_list(app, responder, json!({ "installed": installed.id }))
                        }
                        Err(err) => responder.send(Err(err)),
                    }
                },
            );
            None
        }
        "extensions.set_enabled" => {
            #[derive(Deserialize)]
            struct Enable {
                id: String,
                enabled: bool,
            }
            let enable = parse!(Enable);
            core.db_then(
                move |conn| store::set_enabled(conn, &enable.id, enable.enabled),
                move |app, changed| match changed {
                    Ok(true) => reply_with_list(app, responder, json!({})),
                    Ok(false) => responder.send(Err(CmdError::not_found("no such extension"))),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "extensions.remove" => {
            let remove = parse!(ById);
            if !is_valid_id(&remove.id) {
                return Some(Err(CmdError::not_found("no such extension")));
            }
            let root = store::root_of(core.profile_paths.dir());
            core.db_then(
                move |conn| store::remove(conn, &root, &remove.id),
                move |app, removed| match removed {
                    Ok(true) => reply_with_list(app, responder, json!({})),
                    Ok(false) => responder.send(Err(CmdError::not_found("no such extension"))),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }

        // ---- a page of the extension's own -----------------------------------
        "extensions.open" => {
            #[derive(Deserialize)]
            struct Open {
                id: String,
                /// "options" or "popup".
                page: String,
            }
            let open = parse!(Open);
            if win.private {
                return Some(Err(error(
                    "extension_private",
                    "extensions do not run in private windows",
                )));
            }
            // The address is put together here, from what the extension's
            // manifest named when it was installed: a page cannot ask for
            // any other.
            let url = core
                .extensions_wanted
                .iter()
                .find(|extension| extension.id == open.id && extension.enabled)
                .and_then(|extension| match open.page.as_str() {
                    "options" => extension.options_page.as_ref(),
                    "popup" => extension.popup_page.as_ref(),
                    _ => None,
                })
                .map(|page| page_url(&open.id, page))
                .filter(|url| core.is_offered_extension_page(url));
            let Some(url) = url else {
                return Some(Err(error(
                    "extension_page_unavailable",
                    "this extension has no such page, or does not run",
                )));
            };
            // In the engine of the tab it is opened from: each engine keeps
            // its own copy of an extension, with settings of its own.
            let context = match caller.role {
                ViewRole::Tab(tab) => win.strip.get(tab).map(|tab| tab.context.clone()),
                _ => win.strip.active().map(|tab| tab.context.clone()),
            }
            .unwrap_or_else(|| crate::tabs::DEFAULT_CONTEXT.to_string());
            if caller.role == ViewRole::Overlay {
                win.dismiss_overlay(core, "an extension's page opens");
            }
            win.open_tab(core, &url, InsertAt::End, true, None, &context);
            Some(Ok(Value::Null))
        }
        // ---- the extension's window, under its toolbar button -------------
        "extensions.popup" => {
            #[derive(Deserialize)]
            struct Popup {
                id: String,
                #[serde(default)]
                anchor: Option<Rect>,
            }
            let popup = parse!(Popup);
            // From the extensions menu the window hangs from the menu's
            // button; the menu's own coordinates mean nothing to the window.
            let anchor = match caller.role {
                ViewRole::Overlay => win.overlay_anchor(),
                _ => popup.anchor,
            };
            let Some(anchor) = anchor else {
                return Some(Err(CmdError::invalid(
                    "no anchor for the extension's window",
                )));
            };
            Some(
                win.open_extension_popup(core, &popup.id, anchor)
                    .map(|()| Value::Null),
            )
        }
        // ---- on the toolbar or in its menu ----------------------------------
        "extensions.pin" => {
            #[derive(Deserialize)]
            struct Pin {
                id: String,
                pinned: bool,
            }
            let pin = parse!(Pin);
            if !is_valid_id(&pin.id) {
                return Some(Err(CmdError::not_found("no such extension")));
            }
            let (id, pinned) = (pin.id, pin.pinned);
            core.db_then(
                move |conn| store::set_pinned(conn, &id, pinned).map(|found| (id, found)),
                move |app, outcome| match outcome {
                    Ok((id, true)) => {
                        if let Some(extension) = app
                            .core
                            .extensions_installed
                            .iter_mut()
                            .find(|extension| extension.id == id)
                        {
                            extension.pinned = pinned;
                        }
                        app.extensions_changed();
                        responder.send(Ok(json!({ "pinned": pinned })));
                    }
                    Ok((_, false)) => responder.send(Err(CmdError::not_found("no such extension"))),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}
