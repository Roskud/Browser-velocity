//! IPC commands of the extensions page.
//!
//! Installing is two steps, with the user between them:
//!
//! 1. a package is read - sent by the page piece by piece (a file the user
//!    chose), or fetched from the Chrome Web Store or Edge Add-ons - and
//!    what it is and what it asks for goes back to the page under a ticket;
//! 2. the page shows that to the user, and only their yes (`install` with
//!    the ticket, or `install_many` with the tickets of several) writes
//!    anything.
//!
//! Offers wait by ticket ([`super::Offers`]): one never takes the place of
//! another, so several can wait for one review - the extensions of another
//! browser, fetched one at a time, say.
//!
//! Reading a package, writing its files and deleting them can take a second
//! or more: each runs on a thread of its own, never on the window's thread,
//! the network runtime's (which relays the connections of proxied tabs) or
//! the database's. An install and a removal never run in the middle of each
//! other: whichever was asked for second waits (see `store::install_with`).
//!
//! The page never names a file or a directory of this computer, and is
//! never told one. The extensions of another browser come from settings
//! (`take_import`) by identifier only; an unpacked one among them is read
//! from the folder that browser recorded, which the host keeps
//! (`import_folder`, see `crate::migration::extensions`).

use std::path::{Path, PathBuf};

use base64::Engine;
use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    id::{is_valid_id, page_url},
    on_own_thread,
    package::{Package, MAX_PACKAGE_BYTES},
    store::{self, Installed, NewState, StoreError},
    webstore::{self, Reference, Store},
    EngineReport, Offers,
};
use crate::{
    app::shell::{state::Responder, App, Core, UserEvent},
    browser::{
        handlers::{Caller, Handled},
        layout::Rect,
        window::{BrowserWindow, ViewRole},
    },
    storage::Db,
    tabs::InsertAt,
    ui::ipc::{args, CmdError},
};

/// Bytes of a package a page sends in one message (before base64).
pub const PIECE_BYTES: usize = 1024 * 1024;
/// Maximum base64-encoded size of a single uploaded package chunk.
const MAX_PIECE_BASE64_BYTES: usize = PIECE_BYTES.div_ceil(3) * 4 + 4;

/// Whether a decoded upload piece fits within both the chunk cap and expected
/// total package size without integer overflow.
fn upload_piece_fits(received: usize, piece_len: usize, expected: usize) -> bool {
    piece_len <= PIECE_BYTES
        && received
            .checked_add(piece_len)
            .is_some_and(|total| total <= expected)
}
pub use super::MAX_OFFERS;
/// What waiting offers may hold in memory together (the newest is kept
/// whatever its size).
const MAX_OFFER_BYTES: u64 = 512 * 1024 * 1024;

/// A package on its way from the page, piece by piece.
pub struct Upload {
    id: String,
    expected: usize,
    bytes: Vec<u8>,
}

/// A package that was read and judged, waiting for the user's yes.
pub struct Pending {
    package: Package,
    source: &'static str,
}

/// The offers of a running browser: none to begin with.
pub fn offers() -> Offers<Pending> {
    Offers::new(MAX_OFFERS, MAX_OFFER_BYTES)
}

/// Where a package came from, as the offer tells the page.
#[derive(Debug, Clone, Copy)]
struct Provenance {
    /// "chrome_web_store", "edge_addons", or "" for a file.
    source: &'static str,
    /// It came over plain `http`, trusted for the checksum the store named
    /// over `https`.
    plain: bool,
}

const FROM_A_FILE: Provenance = Provenance {
    source: "",
    plain: false,
};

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
        StoreError::OlderVersion(..) => error("extension_older_version", err),
        StoreError::Storage(err) => err.into(),
    }
}

fn offer_gone() -> CmdError {
    error(
        "extension_offer_gone",
        "this offer is not there any more; choose the package again",
    )
}

/// The answer when no thread could be started to do the work: the page
/// is not left waiting for one that never comes.
fn no_thread() -> CmdError {
    CmdError::internal("no thread could be started for the work")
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
        from: Provenance,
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
        self.offer(package, from, responder);
    }

    /// Reads the unpacked extension in `folder` - a copy of the folder as it
    /// is now, unsigned, under an identifier of the browser's making - and
    /// offers it to the user.
    fn read_folder(self, folder: PathBuf, responder: Responder) {
        use crate::migration::extensions::{stays_on_this_computer, NotRead};
        // Nothing of it is opened before the way to it - and to its
        // manifest, the first of its files opened - is known to stay on
        // this computer: a folder on the network would make Windows
        // connect there by itself.
        match stays_on_this_computer(&folder.join("manifest.json")) {
            Ok(()) => {}
            Err(NotRead::Elsewhere) => {
                return responder.send(Err(error(
                    "extension_folder_not_local",
                    "the folder of the extension is not on a disk of this computer",
                )))
            }
            Err(NotRead::Unknown) => {
                return responder.send(Err(error(
                    "extension_unreadable",
                    "the way to the folder of the extension could not be looked at",
                )))
            }
        }
        if !folder.is_dir() {
            return responder.send(Err(error(
                "extension_folder_missing",
                "the folder of the extension is not there any more",
            )));
        }
        let languages: Vec<&str> = self.languages.iter().map(String::as_str).collect();
        match Package::from_folder(&folder, &languages) {
            Ok(package) => self.offer(package, FROM_A_FILE, responder),
            Err(err) => responder.send(Err(error(err.code(), err))),
        }
    }

    /// Keeps `package` under a new ticket and tells the page what it is.
    fn offer(self, package: Package, from: Provenance, responder: Responder) {
        let id = package.id.clone();
        let events = self.events;
        self.db.spawn(
            move |conn| store::get(conn, &id),
            move |installed| {
                let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                    let ticket = token();
                    let offer = offer_of(&ticket, &package, from, installed.ok().flatten());
                    let bytes = package.total_bytes;
                    let dropped = app.core.extension_pending.insert(
                        ticket,
                        Pending {
                            package,
                            source: from.source,
                        },
                        bytes,
                    );
                    if !dropped.is_empty() {
                        tracing::info!(
                            dropped = dropped.len(),
                            "offers nobody answered made room for a new one"
                        );
                    }
                    responder.send(Ok(offer));
                })));
            },
        );
    }
}

/// Reads a package on a thread of its own (see [`Reader::read`]), or - if
/// there is none to be had - tells the page so.
fn read_on_own_thread(
    reader: Reader,
    bytes: Vec<u8>,
    from: Provenance,
    expected: Option<String>,
    responder: Responder,
) {
    let handed = on_own_thread("velocity-extension-read", responder, move |responder| {
        reader.read(bytes, from, expected, responder)
    });
    if let Err(responder) = handed {
        responder.send(Err(no_thread()));
    }
}

/// An offer the user said yes to, and how it starts if it is new.
type Chosen = (String, Pending, NewState);

/// What came of an offer, by its ticket: the extension installed, and
/// whether it took the place of an installed version - which keeps what
/// the user chose for it in Velocity, whatever the offer asked (see
/// [`store::record`]).
type Outcome = (String, Result<(Installed, bool), StoreError>);

/// How an install is answered: one offer (an error if it failed), or a
/// batch (what was installed and what failed, by ticket - those whose offer
/// was gone already among them).
enum Answer {
    One,
    Many { gone: Vec<String> },
}

/// Installs `chosen` one after another on a thread of its own: the files
/// are written there, and only the short record of each goes to the
/// database's thread. The page hears once, after the engines were told.
/// If no thread can be started, the offers wait again and the page is told.
fn install_on_own_thread(
    core: &mut Core,
    chosen: Vec<Chosen>,
    responder: Responder,
    answer: Answer,
) {
    let root: PathBuf = store::root_of(core.profile_paths.dir());
    let db = core.db.clone();
    let events = core.events.clone();
    let handed = on_own_thread(
        "velocity-extension-write",
        (responder, chosen),
        move |(responder, chosen)| {
            let outcomes = write_and_record(&root, &db, chosen);
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                answer_install(app, responder, outcomes, answer)
            })));
        },
    );
    if let Err((responder, chosen)) = handed {
        for (ticket, pending, _) in chosen {
            let bytes = pending.package.total_bytes;
            core.extension_pending.insert(ticket, pending, bytes);
        }
        responder.send(Err(no_thread()));
    }
}

/// Installs each offer in turn, where the caller is (see
/// [`install_on_own_thread`]); one that fails does not stop the others.
/// One install at a time, as when installs ran on the database's thread:
/// each is written, recorded and rid of its replaced version before the
/// next begins, and a removal waits for the one under way (see
/// `store::install_with`).
fn write_and_record(root: &Path, db: &Db, chosen: Vec<Chosen>) -> Vec<Outcome> {
    chosen
        .into_iter()
        .map(|(ticket, pending, state)| {
            let mut replaced = false;
            let installed =
                store::install_with(root, &pending.package, pending.source, state, |staged| {
                    let recorded = db.call(move |conn| Ok(store::record(conn, &staged)))??;
                    replaced = recorded.replaced.is_some();
                    Ok(recorded)
                });
            (ticket, installed.map(|installed| (installed, replaced)))
        })
        .collect()
}

/// Answers an install: with the list, once the engines were told.
fn answer_install(app: &mut App, responder: Responder, outcomes: Vec<Outcome>, answer: Answer) {
    let gone = match answer {
        Answer::One => {
            return match outcomes.into_iter().next() {
                Some((_, Ok((installed, _)))) => {
                    reply_with_list(app, responder, json!({ "installed": installed.id }))
                }
                Some((_, Err(err))) => responder.send(Err(store_error(err))),
                None => responder.send(Err(offer_gone())),
            };
        }
        Answer::Many { gone } => gone,
    };
    let mut installed = Vec::new();
    let mut failed: Vec<Value> = gone
        .into_iter()
        .map(|ticket| json!({ "ticket": ticket, "code": offer_gone().code }))
        .collect();
    for (ticket, outcome) in outcomes {
        match outcome {
            // `replaced`: it was installed already, and is on or off as it
            // was in Velocity - not as the offer asked.
            Ok((extension, replaced)) => installed
                .push(json!({ "ticket": ticket, "id": extension.id, "replaced": replaced })),
            Err(err) => failed.push(json!({ "ticket": ticket, "code": store_error(err).code })),
        }
    }
    reply_with_list(
        app,
        responder,
        json!({ "installed": installed, "failed": failed }),
    );
}

/// What the page is told about a package before the user decides.
fn offer_of(
    ticket: &str,
    package: &Package,
    from: Provenance,
    installed: Option<Installed>,
) -> Value {
    let mut offer = json!({
        "ticket": ticket,
        "id": package.id,
        "name": package.name,
        "description": package.description,
        "version": package.manifest.version,
        "manifest_version": package.manifest.manifest_version,
        "origin": package.origin.as_str(),
        "source": from.source,
        // Microsoft handed it out without encryption; it was checked by the
        // checksum its store named over https, and by its signature.
        "plain_http": from.plain,
        "verified": package.verified,
        "files": package.file_count(),
        "bytes": package.total_bytes,
        "icon": package.icon.as_ref().map(|(kind, image)| format!(
            "data:{kind};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(image)
        )),
        "assessment": package.assessment,
        // The version it would replace, and whether that one is on: it
        // stays on or off as it is (see `store::record`).
        "replaces": installed.map(|installed| json!({
            "version": installed.version,
            "enabled": installed.enabled,
        })),
    });
    super::permissions::project(&mut offer["assessment"]);
    offer
}

fn summary(installed: &[Installed], state: &ListState) -> Value {
    let mut enabled = 0usize;
    let mut problems = 0usize;
    for ext in installed {
        enabled += usize::from(ext.enabled);
        problems +=
            usize::from(state.missing.contains(&ext.id) || state.problems.contains_key(&ext.id));
    }
    json!({"total":installed.len(),"enabled":enabled,"disabled":installed.len()-enabled,"problem":problems})
}

/// A second notification can mean unrelated changes or an engine failure.
/// In that case the page revalidates the entire list before using the patch.
fn enabled_delta(core: &Core, id: &str, enabled: bool, base: u64) -> Value {
    let revision = core.extension_rev;
    if base.wrapping_add(1) != revision {
        return json!({"stale":true});
    }
    let installed = &core.extensions_installed;
    let Some(ext) = installed
        .iter()
        .find(|e| e.id == id && e.enabled == enabled)
    else {
        return json!({"stale":true});
    };
    let state = ListState::of(core);
    let restart = !state.allowed
        && installed
            .iter()
            .any(|e| e.enabled && !state.missing.contains(&e.id));
    json!({
        "revision":revision, "base":base, "restart_needed":restart,
        "running":state.allowed, "held":state.held, "stats":summary(installed,&state),
        "patch":{"id":id, "enabled":enabled, "updated_at":ext.updated_at,
                 "files_missing":state.missing.contains(id), "problem":state.problems.get(id)}
    })
}

/// The list of extensions as the page shows it.
fn list_of(installed: &[Installed], core_state: &ListState) -> Value {
    project_list(installed, core_state, None)
}

fn project_list(
    installed: &[Installed],
    core_state: &ListState,
    expanded: Option<&std::collections::HashSet<String>>,
) -> Value {
    let extensions: Vec<Value> = installed
        .iter()
        .map(|extension| {
            let mut value = serde_json::to_value(extension).unwrap_or(Value::Null);
            if expanded.is_some_and(|ids| !ids.contains(&extension.id)) {
                if let Some(object) = value.as_object_mut() {
                    object.remove("assessment");
                    object.remove("sites");
                    object.insert("details_pending".into(), true.into());
                }
            } else {
                super::permissions::project(&mut value["assessment"]);
            }
            value["files_missing"] = json!(core_state.missing.contains(&extension.id));
            value["problem"] = core_state
                .problems
                .get(&extension.id)
                .map(|problem| Value::String(problem.clone()))
                .unwrap_or(Value::Null);
            value
        })
        .collect();
    // Only extensions with loadable files can benefit from restarting.
    let ready = installed
        .iter()
        .any(|ext| ext.enabled && !core_state.missing.contains(&ext.id));
    let mut reply = json!({
        "supported": cfg!(windows),
        "running": core_state.allowed,
        // An extension should run, and the engine was started without
        // extensions: it will after a restart.
        "restart_needed": !core_state.allowed && ready,
        // Held back with the pages of ordinary tabs, until the restart a
        // mandatory proxy waits for (see `Core::extensions_held`).
        "held": core_state.held,
        // The engine can limit an extension to sites the user chose.
        "sites_supported": cfg!(all(windows, feature = "cef-engine")),
        "piece_bytes": PIECE_BYTES,
        "max_bytes": MAX_PACKAGE_BYTES,
        "stats": summary(installed,core_state),
    });
    reply["extensions"] = Value::Array(extensions);
    reply
}

/// Reads a JSON manifest from `path` only when it fits within `max_bytes`,
/// preventing a corrupt or oversized file from allocating unbounded memory.
fn read_manifest_bounded(path: &std::path::Path, max_bytes: u64) -> Option<Value> {
    if !path.parent()?.symlink_metadata().ok()?.is_dir() {
        return None;
    }
    let bytes = super::package::read_limited(path, max_bytes).ok()?;
    super::manifest::parse_json(&bytes).map(Value::Object)
}

/// Adds to each extension of `list` the pages about it a person can open
/// (`webstore::pages_of`), read from its manifest.
fn with_pages(list: &mut Value, installed: &[Installed], root: &std::path::Path) {
    let Some(entries) = list["extensions"].as_array_mut() else {
        return;
    };
    for (entry, extension) in entries.iter_mut().zip(installed) {
        if entry["details_pending"] != true {
            attach_pages(entry, extension, root);
        }
    }
}

fn attach_pages(entry: &mut Value, extension: &Installed, root: &Path) {
    const MAX_MANIFEST_BYTES: u64 = 1024 * 1024;
    let manifest = (is_valid_id(&extension.id)
        && super::store::is_directory_name(&extension.directory))
    .then(|| {
        read_manifest_bounded(
            &root
                .join(&extension.id)
                .join(&extension.directory)
                .join("manifest.json"),
            MAX_MANIFEST_BYTES,
        )
    })
    .flatten();
    let (homepage, store) = super::webstore::pages_of(
        &extension.id,
        &extension.source,
        extension.verified,
        manifest.as_ref(),
    );
    entry["homepage_url"] = json!(homepage);
    entry["store_url"] = json!(store);
}

struct ListState {
    missing: std::collections::HashSet<String>,
    allowed: bool,
    held: bool,
    revision: u64,
    problems: std::collections::HashMap<String, String>,
}

impl ListState {
    fn of(core: &Core) -> ListState {
        let installed = &core.extensions_installed;
        let wanted = &core.extensions_wanted;
        let missing = store::files_missing_problems(installed, wanted)
            .map(|(id, _)| id)
            .collect();
        ListState {
            missing,
            allowed: core.extensions_allowed,
            held: core.extensions_held(),
            revision: core.extension_rev,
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

/// Whether another engine context besides `default` (e.g. `proxy:1`) has
/// extensions enabled and may still be removing an uninstalled extension
/// asynchronously (in which case deleting `root/<id>` immediately would strip
/// `manifest.json` before its removal page opens, causing `ERR_FILE_NOT_FOUND`).
fn has_other_extension_context<'a>(contexts: impl IntoIterator<Item = (&'a str, bool)>) -> bool {
    contexts
        .into_iter()
        .any(|(name, extensions)| name != crate::tabs::DEFAULT_CONTEXT && extensions)
}

/// Answers with the list after the engines have been told what changed.
fn reply_with_list(app: &mut App, responder: Responder, extra: Value) {
    let state_after = |app: &App| ListState::of(&app.core);
    app.sync_extensions(Box::new(move |app, _report: &EngineReport| {
        let state = state_after(app);
        app.core.db_reply(responder, move |conn| {
            let mut value = list_of(&store::list(conn)?, &state);
            value["revision"] = state.revision.into();
            if let (Some(target), Some(extra)) = (value.as_object_mut(), extra.as_object()) {
                for (key, entry) in extra {
                    target.insert(key.clone(), entry.clone());
                }
            }
            Ok(value)
        });
    }));
}

/// The address `extensions.open`/`extensions.popup` would open for `id`'s
/// `page` ("options" or "popup"), given what the engine was told to want -
/// or `None` if there is no such page, the extension is not enabled, or
/// `page` names neither.
fn wanted_page_url(wanted: &[store::Wanted], id: &str, page: &str) -> Option<String> {
    wanted
        .iter()
        .find(|extension| extension.id == id && extension.enabled)
        .and_then(|extension| match page {
            "options" => extension.options_page.as_ref(),
            "popup" => extension.popup_page.as_ref(),
            _ => None,
        })
        .map(|page| page_url(id, page))
}

/// Opens an extension's options page as a tab of `context`, for the request
/// its own menu made (the engine asked for it under its own address). The
/// same checks as `extensions.open`: not in a private window, an extension
/// that runs, and a page the manifest named.
pub(crate) fn open_options_tab(
    win: &mut BrowserWindow,
    core: &mut Core,
    id: &str,
    context: &str,
) -> bool {
    if win.private || core.extension_problems.contains_key(id) {
        return false;
    }
    let url = wanted_page_url(&core.extensions_wanted, id, "options")
        .filter(|url| core.is_offered_extension_page(url));
    let Some(url) = url else {
        return false;
    };
    win.open_tab(core, &url, InsertAt::End, true, None, context);
    true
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
        // The extension a page of a store asked for, once, and the store.
        "extensions.take_offer" => Some(Ok(match win.store_offer.take() {
            Some(offer) => json!({ "id": offer.id, "store": offer.store.map(Store::source) }),
            None => json!({ "id": null, "store": null }),
        })),
        // Settings asks for an extension of the Chrome Web Store to be
        // offered (the recommended ones are there): the page of extensions
        // does that, the way it offers any other.
        "extensions.suggest" => {
            let by_id = parse!(ById);
            if !super::id::is_valid_id(&by_id.id) {
                return Some(Err(CmdError::invalid("not the identifier of an extension")));
            }
            win.store_offer = Some(Reference {
                id: by_id.id,
                store: Some(Store::ChromeWebStore),
            });
            win.open_internal(core, crate::navigation::InternalPage::Extensions);
            // An open page of extensions takes the offer now.
            win.broadcast_page_event("extensions.offer", &Value::Null);
            Some(Ok(Value::Null))
        }
        // The extensions of another browser that settings handed over
        // (`migration.extensions_take`), once: what each is, where it is to
        // be fetched from, and whether it was on there. The folder of an
        // unpacked one stays with the host.
        "extensions.take_import" => Some(Ok(match core.migration.extensions.take() {
            Some(handover) => handover.told(),
            None => json!({ "browser": null, "items": [] }),
        })),
        // An unpacked extension of what was handed over, read from its
        // folder - the one the other browser recorded, never one a page
        // names - and offered like a package.
        "extensions.import_folder" => {
            let by_id = parse!(ById);
            let Some(folder) = core
                .migration
                .extensions
                .folder(&by_id.id)
                .map(Path::to_path_buf)
            else {
                return Some(Err(CmdError::not_found(
                    "no unpacked extension of that identifier was handed over",
                )));
            };
            let reader = Reader::new(core);
            let handed = on_own_thread("velocity-extension-read", responder, move |responder| {
                reader.read_folder(folder, responder)
            });
            if let Err(responder) = handed {
                responder.send(Err(no_thread()));
            }
            None
        }
        "extensions.list" => {
            let revision = core.extension_rev;
            if raw.get("if_same").and_then(Value::as_u64) == Some(revision) {
                return Some(Ok(json!({"unchanged":true,"revision":revision})));
            }
            let state = ListState::of(core);
            if let Some(filter) = raw.get("filter").filter(|f| f.is_object()) {
                let text = filter["text"].as_str().unwrap_or_default().to_owned();
                let mode = filter["mode"].as_str().unwrap_or_default().to_owned();
                let problems_first = filter["problems_first"].as_bool().unwrap_or(false);
                let recent = filter["recent"].as_bool().unwrap_or(false);
                core.db_reply(responder, move |conn| {
                    let mut ids = store::matching_ids(conn, &text, &mode, recent, |id| {
                        state.missing.contains(id) || state.problems.contains_key(id)
                    })?;
                    if problems_first {
                        ids.sort_by_cached_key(|id| {
                            if state.missing.contains(id) {
                                0
                            } else if state.problems.contains_key(id) {
                                1
                            } else {
                                2
                            }
                        });
                    }
                    Ok(json!({"revision":revision,"ids":ids}))
                });
                return None;
            }
            let root = store::root_of(core.profile_paths.dir());
            if let Some(id) = raw.get("details").and_then(Value::as_str) {
                if !is_valid_id(id) {
                    return Some(Err(CmdError::not_found("no such extension")));
                }
                let id = id.to_owned();
                core.db_reply(responder, move |conn| {
                    let Some(ext) = store::get(conn, &id)? else {
                        return Err(CmdError::not_found("no such extension"));
                    };
                    let mut details = json!({
                        "id": ext.id, "version": ext.version,
                        "updated_at": ext.updated_at, "revision": revision,
                    });
                    attach_pages(&mut details, &ext, &root);
                    details["assessment"] = ext.assessment;
                    super::permissions::project(&mut details["assessment"]);
                    details["sites"] = json!(ext.sites);
                    Ok(details)
                });
                return None;
            }
            let expanded = raw.get("expanded").and_then(Value::as_array).map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .filter(|id| is_valid_id(id))
                    .map(str::to_owned)
                    .collect::<std::collections::HashSet<_>>()
            });
            core.db_reply(responder, move |conn| {
                let installed = match &expanded {
                    Some(ids) => store::list_cards(conn, ids)?,
                    None => store::list(conn)?,
                };
                let mut list = project_list(&installed, &state, expanded.as_ref());
                with_pages(&mut list, &installed, &root);
                list["revision"] = revision.into();
                Ok(list)
            });
            None
        }

        // ---- updates ---------------------------------------------------------
        // Asks the Chrome Web Store whether the extensions installed from it
        // have newer versions, without fetching any package: the answer is
        // the ids with the version each could be brought to. Updating one
        // is fetching it again (`extensions.fetch`), as the user would.
        "extensions.check_updates" => {
            if matches!(
                core.settings.proxy_mode,
                crate::proxy::config::ProxyMode::System | crate::proxy::config::ProxyMode::Pac
            ) {
                return Some(Err(error(
                    "download_route_unknown",
                    "with the system proxy settings or a PAC script the browser cannot ask the store the way tabs go",
                )));
            }
            let from_store: Vec<(String, String)> = core
                .extensions_installed
                .iter()
                .filter(|extension| extension.source == Store::ChromeWebStore.source())
                .map(|extension| (extension.id.clone(), extension.version.clone()))
                .collect();
            if from_store.is_empty() {
                return Some(Ok(json!({ "checked": 0, "updates": [] })));
            }
            let version = crate::webview::engine_version();
            let checked = from_store.len();
            core.proxy.download_with(
                move |fetcher| async move {
                    let mut updates = Vec::new();
                    let mut failed = 0usize;
                    let mut last_err = None;
                    for (id, current) in from_store {
                        match webstore::check_chrome_update(
                            &fetcher,
                            &id,
                            Some(&current),
                            version.as_deref(),
                        )
                        .await
                        {
                            Ok(webstore::ChromeUpdate::Available(package)) => {
                                updates.push(json!({ "id": id, "version": package.version }));
                            }
                            Ok(_) => {}
                            // One the store no longer has is left as it is.
                            Err(webstore::FetchError::NotInStore(_)) => {}
                            Err(err) => {
                                tracing::warn!(%id, %err, "extension update check failed");
                                failed += 1;
                                last_err = Some(err);
                            }
                        }
                    }
                    if failed == checked && updates.is_empty() {
                        if let Some(err) = last_err {
                            return Err(err);
                        }
                    }
                    Ok(updates)
                },
                move |checked_updates: Result<Vec<Value>, webstore::FetchError>| {
                    match checked_updates {
                        Ok(updates) => {
                            responder.send(Ok(json!({ "checked": checked, "updates": updates })))
                        }
                        Err(err) => responder.send(Err(error(err.code(), err))),
                    }
                },
            );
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
            let Ok(expected) = usize::try_from(begin.size) else {
                return Some(Err(error(
                    "extension_too_large",
                    "the file is empty or larger than a package may be",
                )));
            };
            let upload = Upload {
                id: token(),
                expected,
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
            if piece.data.len() > MAX_PIECE_BASE64_BYTES {
                core.extension_upload = None;
                return Some(Err(error(
                    "extension_upload_gone",
                    "a piece that does not fit",
                )));
            }
            let decoded = base64::engine::general_purpose::STANDARD.decode(piece.data.as_bytes());
            let fits = decoded.as_ref().is_ok_and(|bytes| {
                upload_piece_fits(upload.bytes.len(), bytes.len(), upload.expected)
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
            read_on_own_thread(
                Reader::new(core),
                upload.bytes,
                FROM_A_FILE,
                None,
                responder,
            );
            None
        }

        // ---- a package from a store -----------------------------------------
        // `text` is what the user pasted - a store's link, or an identifier -
        // or an identifier of the caller's, with the `store` it is in
        // ("chrome_web_store", "edge_addons"); an identifier with no store is
        // looked for in the Chrome Web Store first, then in Edge Add-ons.
        "extensions.fetch" => {
            #[derive(Deserialize)]
            struct Fetch {
                text: String,
                #[serde(default)]
                store: Option<String>,
            }
            let fetch = parse!(Fetch);
            let mut reference = match webstore::parse_reference(&fetch.text) {
                Ok(reference) => reference,
                Err(err) => return Some(Err(error(err.code(), err))),
            };
            if let Some(named) = fetch.store.as_deref() {
                let Some(named) = Store::from_source(named) else {
                    return Some(Err(CmdError::invalid("no such store")));
                };
                if reference.store.is_some_and(|store| store != named) {
                    return Some(Err(error(
                        "extension_bad_reference",
                        "the link is to another store than the one named",
                    )));
                }
                reference.store = Some(named);
            }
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
            let reader = Reader::new(core);
            let expected = reference.id.clone();
            core.proxy.download_with(
                move |fetcher| async move {
                    webstore::fetch(&fetcher, &reference, version.as_deref()).await
                },
                // This runs on a thread of the network runtime, which relays
                // the connections of proxied tabs too: the package is read
                // on a thread of its own.
                move |fetched: Result<webstore::Fetched, webstore::FetchError>| match fetched {
                    Ok(fetched) => read_on_own_thread(
                        reader,
                        fetched.bytes,
                        Provenance {
                            source: fetched.store.source(),
                            plain: fetched.plain,
                        },
                        Some(expected),
                        responder,
                    ),
                    Err(err) => responder.send(Err(error(err.code(), err))),
                },
            );
            None
        }

        // ---- the user's answer ----------------------------------------------
        "extensions.discard" => {
            let discard = parse!(ByTicket);
            core.extension_pending.remove(&discard.ticket);
            Some(Ok(Value::Null))
        }
        "extensions.install" => {
            let install = parse!(ByTicket);
            if core.extensions_held() {
                // The offer stays, for when nothing is held back any more.
                return Some(Err(held_error()));
            }
            // A ticket that is not there takes no other offer with it.
            let Some(pending) = core.extension_pending.remove(&install.ticket) else {
                return Some(Err(offer_gone()));
            };
            install_on_own_thread(
                core,
                vec![(install.ticket, pending, NewState::default())],
                responder,
                Answer::One,
            );
            None
        }
        // Several offers after one review, in the order given: each new one
        // starts on or off, on the toolbar or not, as the caller says (as it
        // was in the browser it comes from, say). The answer is the list,
        // with `installed: [{ticket, id}]` and `failed: [{ticket, code}]`.
        "extensions.install_many" => {
            #[derive(Deserialize)]
            struct Many {
                offers: Vec<ChosenOffer>,
            }
            #[derive(Deserialize)]
            struct ChosenOffer {
                ticket: String,
                #[serde(default = "yes")]
                enabled: bool,
                #[serde(default = "yes")]
                pinned: bool,
            }
            fn yes() -> bool {
                true
            }
            let many = parse!(Many);
            if many.offers.is_empty() || many.offers.len() > MAX_OFFERS {
                return Some(Err(CmdError::invalid("no offers, or more than may wait")));
            }
            if core.extensions_held() {
                return Some(Err(held_error()));
            }
            let mut chosen = Vec::new();
            let mut gone = Vec::new();
            for offer in many.offers {
                match core.extension_pending.remove(&offer.ticket) {
                    Some(pending) => {
                        let state = NewState {
                            enabled: offer.enabled,
                            pinned: offer.pinned,
                        };
                        chosen.push((offer.ticket, pending, state));
                    }
                    None => gone.push(offer.ticket),
                }
            }
            install_on_own_thread(core, chosen, responder, Answer::Many { gone });
            None
        }
        "extensions.set_enabled" => {
            #[derive(Deserialize)]
            struct Enable {
                id: String,
                enabled: bool,
                base: Option<u64>,
            }
            let enable = parse!(Enable);
            if !is_valid_id(&enable.id) {
                return Some(Err(CmdError::not_found("no such extension")));
            }
            let Enable { id, enabled, base } = enable;
            core.db_then(
                move |conn| store::set_enabled(conn, &id, enabled).map(|found| (id, found)),
                move |app, changed| match changed {
                    Ok((id, true)) => {
                        if let Some(base) = base {
                            app.sync_extensions(Box::new(move |app, _| {
                                let reply = enabled_delta(&app.core, &id, enabled, base);
                                responder.send(Ok(reply));
                            }));
                        } else {
                            reply_with_list(app, responder, json!({}));
                        }
                    }
                    Ok((_, false)) => responder.send(Err(CmdError::not_found("no such extension"))),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "extensions.set_sites" => {
            #[derive(Deserialize)]
            struct Sites {
                id: String,
                /// `None`: every site the extension asks for.
                sites: Option<Vec<String>>,
            }
            let asked = parse!(Sites);
            if !is_valid_id(&asked.id) {
                return Some(Err(CmdError::not_found("no such extension")));
            }
            let sites = match asked.sites {
                None => None,
                Some(list) => {
                    if list.len() > store::MAX_SITES {
                        return Some(Err(CmdError::invalid("too many sites")));
                    }
                    let mut hosts = Vec::with_capacity(list.len());
                    let mut seen = std::collections::HashSet::with_capacity(list.len());
                    for text in &list {
                        match store::site_host(text) {
                            Some(host) => {
                                if seen.insert(host.clone()) {
                                    hosts.push(host);
                                }
                            }
                            None => return Some(Err(CmdError::invalid("not a site"))),
                        }
                    }
                    Some(hosts)
                }
            };
            core.db_then(
                move |conn| store::set_sites(conn, &asked.id, sites.as_deref()),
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
            let db = core.db.clone();
            let id = remove.id;
            // Forget the row first and sync engines while `root/<id>` (and its
            // `manifest.json`) is still on disk so Chromium's removal page can
            // load without hitting `ERR_FILE_NOT_FOUND`. Delete the files only
            // after `default` has synced (and only when no other extension
            // context like `proxy:1` may still be removing it asynchronously;
            // otherwise `store::collect_garbage` removes leftovers at next start).
            let forget_id = id.clone();
            core.db_then(
                move |conn| store::forget(conn, &forget_id),
                move |app, removed| match removed {
                    Ok(true) => {
                        app.sync_extensions(Box::new(move |app, _report: &EngineReport| {
                            let defer_files = has_other_extension_context(
                                app.core
                                    .contexts
                                    .iter()
                                    .map(|(name, ctx)| (name.as_str(), ctx.extensions)),
                            );
                            if !defer_files {
                                let root = root.clone();
                                let db = db.clone();
                                let id = id.clone();
                                let _ = std::thread::Builder::new()
                                    .name("velocity-extension-remove".into())
                                    .spawn(move || {
                                        // Re-check under `one_change_at_a_time` so a
                                        // concurrent reinstall of the same id is never
                                        // deleted out from under itself.
                                        let _ = store::remove_with(&root, &id, {
                                            let id = id.clone();
                                            move || {
                                                db.call(move |conn| {
                                                    Ok(store::get(conn, &id)?.is_none())
                                                })
                                            }
                                        });
                                    });
                            }
                            let state = ListState::of(&app.core);
                            app.core.db_reply(responder, move |conn| {
                                Ok(list_of(&store::list(conn)?, &state))
                            });
                        }))
                    }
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
            if !is_valid_id(&open.id) {
                return Some(Err(error(
                    "extension_page_unavailable",
                    "this extension has no such page, or does not run",
                )));
            }
            if win.private {
                return Some(Err(error(
                    "extension_private",
                    "extensions do not run in private windows",
                )));
            }
            // Not for an extension the engine refused: it has none of its
            // pages, the same as open_extension_popup's own popup_url().
            if core.extension_problems.contains_key(&open.id) {
                return Some(Err(error(
                    "extension_page_unavailable",
                    "this extension has no such page, or does not run",
                )));
            }
            // The address is put together here, from what the extension's
            // manifest named when it was installed: a page cannot ask for
            // any other.
            let url = wanted_page_url(&core.extensions_wanted, &open.id, &open.page)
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
            if !is_valid_id(&popup.id) {
                return Some(Err(CmdError::invalid("invalid extension id")));
            }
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
            let state = core.extension_state();
            let can_click_action = !win.private
                && state.running
                && !state.held
                && !core.extension_problems.contains_key(&popup.id)
                && core
                    .extensions_installed
                    .iter()
                    .any(|ext| ext.id == popup.id && ext.enabled && ext.popup_page.is_none());
            if can_click_action {
                let Some(tab) = win.strip.active() else {
                    return Some(Err(CmdError::not_found("no active tab")));
                };
                let click = crate::app::shell::state::ExtensionClick::from_tab(popup.id, tab);
                core.extension_action_clicks.push((click, responder));
                core.queue(crate::app::shell::state::AppAction::ExtensionWindows);
                return None;
            }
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

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(id: &str, enabled: bool) -> store::Wanted {
        store::Wanted {
            id: id.into(),
            directory: "1".into(),
            path: PathBuf::new(),
            enabled,
            options_page: Some("options.html".into()),
            popup_page: Some("popup.html".into()),
            sites: None,
        }
    }

    #[test]
    fn wanted_page_url_resolves_an_enabled_extensions_own_pages() {
        let list = [wanted("abc", true)];
        assert_eq!(
            wanted_page_url(&list, "abc", "options"),
            Some("chrome-extension://abc/options.html".into())
        );
        assert_eq!(
            wanted_page_url(&list, "abc", "popup"),
            Some("chrome-extension://abc/popup.html".into())
        );
    }

    #[test]
    fn wanted_page_url_is_none_for_anything_that_does_not_match() {
        let list = [wanted("abc", true), wanted("disabled", false)];
        assert_eq!(wanted_page_url(&list, "missing", "options"), None);
        assert_eq!(wanted_page_url(&list, "disabled", "options"), None);
        assert_eq!(wanted_page_url(&list, "abc", "not-a-page"), None);
    }

    fn installed(id: &str, enabled: bool) -> Installed {
        Installed {
            id: id.into(),
            name: "Example".into(),
            version: "1.0".into(),
            description: String::new(),
            enabled,
            pinned: false,
            sites: None,
            directory: "1".into(),
            origin: "zip".into(),
            source: String::new(),
            verified: false,
            manifest_version: 3,
            assessment: Value::Null,
            options_page: None,
            popup_page: None,
            icon: None,
            installed_at: 0,
            updated_at: 0,
        }
    }

    fn state(allowed: bool, held: bool, problems: &[(&str, &str)]) -> ListState {
        ListState {
            missing: Default::default(),
            allowed,
            held,
            revision: 0,
            problems: problems
                .iter()
                .map(|(id, why)| (id.to_string(), why.to_string()))
                .collect(),
        }
    }

    #[test]
    fn list_of_reports_the_problem_the_engine_gave_for_a_refused_extension() {
        let list = [installed("ok", true), installed("refused", true)];
        let value = list_of(&list, &state(true, false, &[("refused", "0x80004005")]));
        let by_id = |id: &str| {
            value["extensions"]
                .as_array()
                .unwrap()
                .iter()
                .find(|e| e["id"] == id)
                .unwrap()
        };
        assert_eq!(by_id("ok")["problem"], Value::Null);
        assert_eq!(by_id("refused")["problem"], "0x80004005");
    }

    #[test]
    fn missing_files_need_repair_instead_of_another_restart() {
        let mut current = state(false, false, &[]);
        current.missing.insert("lost".into());
        let installed = [installed("lost", true), installed("ready", true)];
        let missing = list_of(&installed[..1], &current);
        assert_eq!(missing["restart_needed"], false);
        assert_eq!(missing["extensions"][0]["files_missing"], true);
        assert_eq!(list_of(&installed, &current)["restart_needed"], true);
    }

    #[test]
    fn list_of_says_a_restart_is_needed_only_when_something_enabled_awaits_one() {
        let enabled = [installed("a", true)];
        let disabled = [installed("a", false)];
        assert_eq!(
            list_of(&enabled, &state(false, false, &[]))["restart_needed"],
            true
        );
        assert_eq!(
            list_of(&disabled, &state(false, false, &[]))["restart_needed"],
            false
        );
        // Already running: no restart is waited on regardless.
        assert_eq!(
            list_of(&enabled, &state(true, false, &[]))["restart_needed"],
            false
        );
    }

    #[test]
    fn other_extension_contexts_defer_immediate_file_deletion() {
        assert!(!has_other_extension_context([("default", true)]));
        assert!(!has_other_extension_context([
            ("default", true),
            ("private:1", false),
        ]));
        assert!(has_other_extension_context([
            ("default", true),
            ("proxy:1", true),
        ]));
        assert!(has_other_extension_context([("proxy:2", true)]));
    }

    #[test]
    fn upload_piece_fits_checks_chunk_cap_and_overflow() {
        assert!(upload_piece_fits(0, PIECE_BYTES, PIECE_BYTES));
        assert!(!upload_piece_fits(0, PIECE_BYTES + 1, PIECE_BYTES * 2));
        assert!(!upload_piece_fits(usize::MAX - 4, 8, usize::MAX));
        assert!(!upload_piece_fits(100, 10, 105));
    }

    #[test]
    fn read_manifest_bounded_strips_bom_and_rejects_oversized_files() {
        let dir = tempfile::tempdir().unwrap();
        let valid = dir.path().join("manifest.json");
        std::fs::write(
            &valid,
            "\u{feff}{\"homepage_url\":\"https://example.com/\"}",
        )
        .unwrap();
        let parsed = read_manifest_bounded(&valid, 128).expect("valid BOM manifest");
        assert_eq!(parsed["homepage_url"], "https://example.com/");
        assert!(read_manifest_bounded(&valid, 8).is_none());

        let invalid_utf8 = dir.path().join("bad.json");
        std::fs::write(&invalid_utf8, [0xff, 0xfe, 0x00]).unwrap();
        assert!(read_manifest_bounded(&invalid_utf8, 64).is_none());
    }

    #[test]
    fn with_pages_ignores_invalid_dir_and_reads_valid_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let id = "nngceckbapebfimnlniiiahkandclblb";
        let ext_dir = dir.path().join(id).join("1.0");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"homepage_url":"https://bitwarden.com/","update_url":"https://clients2.google.com/service/update2/crx"}"#,
        )
        .unwrap();

        let mut good = installed(id, true);
        good.directory = "1.0".into();
        good.verified = true;
        let mut bad_dir = installed(id, true);
        bad_dir.directory = "../escape".into();
        bad_dir.verified = true;
        let bad_id = installed("not-an-id", true);

        let list = [good, bad_dir, bad_id];
        let mut value = list_of(&list, &state(true, false, &[]));
        with_pages(&mut value, &list, dir.path());
        let rows = value["extensions"].as_array().unwrap();
        assert_eq!(rows[0]["homepage_url"], "https://bitwarden.com/");
        assert_eq!(
            rows[0]["store_url"],
            format!("https://chromewebstore.google.com/detail/{id}")
        );
        assert_eq!(rows[1]["homepage_url"], Value::Null);
        assert_eq!(rows[1]["store_url"], Value::Null);
        assert_eq!(rows[2]["homepage_url"], Value::Null);
        assert_eq!(rows[2]["store_url"], Value::Null);
    }

    #[test]
    fn list_of_reflects_held_state_and_allowed_flag() {
        let list = [installed("a", true)];
        let held = list_of(&list, &state(true, true, &[]));
        assert_eq!(held["held"], true);
        assert_eq!(held["running"], true);
        assert_eq!(held["restart_needed"], false);

        let disallowed = list_of(&list, &state(false, false, &[]));
        assert_eq!(disallowed["running"], false);
        assert_eq!(disallowed["held"], false);
    }

    #[test]
    fn summary_stats_and_with_pages_skip_details_pending_entries() {
        let dir = tempfile::tempdir().unwrap();
        let id = "nngceckbapebfimnlniiiahkandclblb";
        let ext_dir = dir.path().join(id).join("1.0");
        std::fs::create_dir_all(&ext_dir).unwrap();
        std::fs::write(
            ext_dir.join("manifest.json"),
            r#"{"homepage_url":"https://bitwarden.com/"}"#,
        )
        .unwrap();

        let mut pending = installed(id, true);
        pending.directory = "1.0".into();
        let disabled = installed("b", false);
        let mut st = state(true, false, &[(id, "refused")]);
        st.missing.insert(id.into());
        st.missing.insert("b".into());

        let list = [pending, disabled];
        let expanded = std::collections::HashSet::from(["b".to_string()]);
        let cards = project_list(&list, &st, Some(&expanded));
        assert_eq!(cards["extensions"][0]["details_pending"], true);
        assert!(cards["extensions"][0].get("assessment").is_none());
        assert!(cards["extensions"][0].get("sites").is_none());
        let mut value = list_of(&list, &st);
        assert_eq!(cards["extensions"][1], value["extensions"][1]);
        assert_eq!(cards["stats"], value["stats"]);
        // Same extension both missing and errored counts once in stats.problem.
        assert_eq!(
            value["stats"],
            json!({"total": 2, "enabled": 1, "disabled": 1, "problem": 2})
        );

        value["extensions"][0]["details_pending"] = Value::Bool(true);
        with_pages(&mut value, &list, dir.path());
        assert!(value["extensions"][0].get("homepage_url").is_none());
        assert!(value["extensions"][0].get("store_url").is_none());
    }
}
