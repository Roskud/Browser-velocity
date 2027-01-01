//! Settings, history, bookmarks and downloads commands.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{db, done, to_value, unknown, Caller, Handled};
use crate::{
    app::shell::{
        state::{AppAction, LiveDownload, Responder},
        App, Core, UserEvent,
    },
    bookmarks,
    browser::window::BrowserWindow,
    downloads::{self, OpenDecision},
    history,
    navigation::{InternalPage, SearchEngine},
    security::Principal,
    settings::{Settings, RESTART_KEYS},
    storage::now_ms,
    ui::ipc::{args, CmdError, CmdResult},
};

/// Whether `principal` may set `key` through `settings.set`. The capability
/// table lets the Proxy and Privacy pages call the command at all (each
/// owns a few settings of its own), but that is not the same as owning
/// every setting there is: a page may set only its own, the same way
/// `settings.reset` already keeps its hands off proxy_ keys for a reason
/// of its own. The Settings page, which the rest of this file's "reset
/// everything but proxy_" logic already treats as the owner of the whole
/// list, may set anything.
fn may_set_setting(principal: Principal, key: &str) -> bool {
    match principal {
        Principal::Page(InternalPage::Settings) => true,
        Principal::Page(InternalPage::Proxy) => key.starts_with("proxy_"),
        Principal::Page(InternalPage::Privacy) => matches!(
            key,
            "adblock_enabled"
                | "tracking_prevention"
                | "webrtc_policy"
                | "block_notification_requests"
        ),
        _ => false,
    }
}

macro_rules! parse {
    ($raw:expr) => {
        match args($raw) {
            Ok(value) => value,
            Err(err) => return Some(Err(err)),
        }
    };
}

fn deleted_if_current(removed: bool) -> CmdResult {
    if removed {
        Ok(Value::Null)
    } else {
        Err(CmdError::new("history_changed", "History changed"))
    }
}

fn bookmark_error(err: bookmarks::BookmarkError) -> CmdError {
    use bookmarks::BookmarkError as E;
    match err {
        E::NotFound => CmdError::not_found("bookmark not found"),
        E::UrlNotAllowed => {
            CmdError::new("url_not_allowed", "this kind of URL cannot be bookmarked")
        }
        // A code of its own: the page says why, not "try again" - trying
        // again cannot help.
        E::Cycle => CmdError::new("bookmark_cycle", err.to_string()),
        E::RootIsFixed | E::ParentNotFolder => CmdError::invalid(err.to_string()),
        E::Storage(err) => err.into(),
    }
}

#[derive(Default)]
struct MissingFavicons {
    hosts: std::collections::HashSet<String>,
    urls: Vec<String>,
}

impl MissingFavicons {
    fn push(&mut self, host: &str, url: &str) {
        if !host.is_empty() && !self.hosts.contains(host) {
            self.hosts.insert(host.to_string());
            self.urls.push(url.to_string());
        }
    }
}

fn unique_non_empty_hosts<'a>(hosts: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    let hosts = hosts.into_iter();
    let capacity = hosts.size_hint().0.min(500);
    let mut seen = std::collections::HashSet::with_capacity(capacity);
    let mut out = Vec::with_capacity(capacity);
    for host in hosts {
        if !host.is_empty() && seen.insert(host) {
            out.push(host.to_string());
        }
    }
    out
}

fn collect_bookmark_tree_hosts(nodes: &[bookmarks::BookmarkNode], out: &mut Vec<String>) {
    fn visit(nodes: &[bookmarks::BookmarkNode], seen: &mut std::collections::HashSet<String>) {
        for node in nodes {
            if let Some(url) = node.bookmark.url.as_deref() {
                let host = crate::navigation::host_of(url);
                if !host.is_empty() {
                    seen.insert(host);
                }
            }
            visit(&node.children, seen);
        }
    }
    let mut seen = std::collections::HashSet::new();
    visit(nodes, &mut seen);
    out.extend(seen);
}

/// Legacy callers get inline icons. Grouped callers share one dictionary
/// across all rows, including nested bookmark folders.
struct RowIcons(Option<serde_json::Map<String, Value>>);

impl RowIcons {
    fn new(grouped: bool) -> Self {
        Self(grouped.then(serde_json::Map::new))
    }

    fn attach(&mut self, row: &mut Value, host: &str, data: Option<&str>) {
        if let Some(icons) = &mut self.0 {
            if row.get("host").is_none() {
                row["host"] = host.into();
            }
            if !host.is_empty() && !icons.contains_key(host) {
                if let Some(data) = data {
                    icons.insert(host.into(), data.into());
                }
            }
        } else {
            row["favicon"] = data.into();
        }
    }

    fn finish(self, items: Value) -> Value {
        if let Some(icons) = self.0 {
            let mut reply = json!({});
            reply["items"] = items;
            reply["icons"] = Value::Object(icons);
            reply
        } else {
            items
        }
    }
}

/// Build the row on the database worker. Move the owned strings into JSON
/// before returning to the UI thread, which owns the live favicon cache.
use crate::history::view::history_reply_with;
#[cfg(test)]
use crate::history::view::history_row;

fn history_reply(
    core: &Core,
    items: Vec<Value>,
    grouped: bool,
    compact: bool,
    days: Vec<(usize, String)>,
) -> Value {
    history_reply_with(items, grouped, compact, days, |host| {
        core.favicon_for_host(host).map(AsRef::as_ref)
    })
}

/// Share one image even across aliases (www, CDN and sibling hosts).
/// Only opt-in pages understand aliases. Move the original strings once.
fn compact_icons(reply: &mut Value) {
    let Some(icons) = reply.get_mut("icons").and_then(Value::as_object_mut) else {
        return;
    };
    if icons.is_empty() {
        return;
    }
    let mut unique = std::collections::HashMap::<String, String>::with_capacity(icons.len());
    let mut aliases = serde_json::Map::new();
    for (host, data) in std::mem::take(icons) {
        if let Value::String(data) = data {
            if data.is_empty() {
                continue;
            }
            match unique.entry(data) {
                std::collections::hash_map::Entry::Vacant(slot) => {
                    slot.insert(host);
                }
                std::collections::hash_map::Entry::Occupied(slot) => {
                    aliases.insert(host, slot.get().as_str().into());
                }
            }
        }
    }
    icons.extend(
        unique
            .into_iter()
            .map(|(data, host)| (host, Value::String(data))),
    );
    if !aliases.is_empty() {
        reply["aliases"] = Value::Object(aliases);
    }
}

fn bookmark_anchor_cursor(
    conn: &rusqlite::Connection,
    folder_id: i64,
    after: i64,
) -> crate::storage::Result<Option<(i64, i64)>> {
    use rusqlite::OptionalExtension;
    let position = conn
        .prepare_cached("SELECT position FROM bookmarks WHERE parent_id = ?1 AND id = ?2")?
        .query_row([folder_id, after], |row| row.get::<_, i64>(0))
        .optional()?;
    Ok(position.map(|pos| (pos, after)))
}

#[cfg(test)]
fn newtab_reply<'a>(
    sites: Vec<history::NewTabSite>,
    grouped: bool,
    lookup: impl FnMut(&history::NewTabSite) -> Option<&'a str>,
) -> Value {
    crate::browser::newtab::project(sites, grouped, &Value::Null, lookup)
}

fn attach_bookmark_tree_favicons<'a>(
    value: &mut Value,
    lookup: &impl Fn(&str) -> Option<&'a str>,
    missing: &mut Option<MissingFavicons>,
    icons: &mut RowIcons,
) {
    for node in value.as_array_mut().into_iter().flatten() {
        if let Some(url) = node["url"].as_str() {
            let host = crate::navigation::host_of(url);
            let favicon = lookup(&host);
            if favicon.is_none() {
                if let Some(missing) = missing.as_mut() {
                    missing.push(&host, url);
                }
            }
            icons.attach(node, &host, favicon);
        }
        if let Some(children) = node.get_mut("children") {
            attach_bookmark_tree_favicons(children, lookup, missing, icons);
        }
    }
}

/// Applies a settings change: validate, persist, update the running state.
/// Returns whether a restart is needed for it to take effect.
/// Tells every New Tab page that is open that the shortcuts changed: the
/// one that changed them and the others, in this window or another.
fn newtab_changed(app: &App) {
    for win in app.windows.values() {
        win.broadcast_page_event("newtab.changed", &json!({}));
    }
}

/// Runs a change of the New Tab shortcuts on the database thread, answers
/// with its result and, when it worked, tells the open New Tab pages.
fn newtab_write<F>(core: &Core, responder: Responder, work: F) -> Handled
where
    F: FnOnce(&mut rusqlite::Connection) -> Result<Value, CmdError> + Send + 'static,
{
    core.db_then(
        move |conn| Ok(work(conn)),
        move |app, result: crate::storage::Result<Result<Value, CmdError>>| {
            let reply = result.map_err(CmdError::from).and_then(|reply| reply);
            if reply.is_ok() {
                newtab_changed(app);
            }
            responder.send(reply);
        },
    );
    None
}

fn save_keys_atomic(
    conn: &rusqlite::Connection,
    settings: &Settings,
    keys: &[String],
    savepoint: &str,
) -> crate::storage::Result<()> {
    let begin = format!("SAVEPOINT {savepoint}");
    let release = format!("RELEASE {savepoint}");
    let rollback = format!("ROLLBACK TO {savepoint}; RELEASE {savepoint}");
    conn.execute_batch(&begin)?;
    let outcome = (|| -> crate::storage::Result<()> {
        for key in keys {
            settings
                .save_key(conn, key)
                .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?;
        }
        Ok(())
    })();
    if outcome.is_ok() {
        if let Err(err) = conn.execute_batch(&release) {
            let _ = conn.execute_batch(&rollback);
            return Err(err.into());
        }
    } else {
        let _ = conn.execute_batch(&rollback);
    }
    outcome
}

struct SettingsBatch {
    updated: Settings,
    changed_keys: Vec<String>,
    noted_restart: bool,
}

fn apply_settings_patch(
    current: &Settings,
    pairs: impl IntoIterator<Item = (&'static str, Value)>,
) -> Result<Option<SettingsBatch>, CmdError> {
    let entries = pairs.into_iter().map(|(k, v)| (k.to_string(), v));
    let (updated, changed_keys) = current.with_many(entries).map_err(|err| match err {
        crate::settings::SettingsError::InvalidValue { .. } => {
            CmdError::new("setting_invalid", err.to_string())
        }
        other => CmdError::invalid(other.to_string()),
    })?;
    if changed_keys.is_empty() {
        Ok(None)
    } else {
        let noted_restart = changed_keys
            .iter()
            .any(|key| RESTART_KEYS.contains(&key.as_str()));
        Ok(Some(SettingsBatch {
            updated,
            changed_keys,
            noted_restart,
        }))
    }
}

fn compute_settings_reset(current: &Settings) -> Option<SettingsBatch> {
    let reset_map = current.reset_values();
    if let Ok((updated, changed_keys)) = current.with_many(reset_map.clone()) {
        if changed_keys.is_empty() {
            return None;
        }
        let noted_restart = changed_keys
            .iter()
            .any(|key| RESTART_KEYS.contains(&key.as_str()));
        return Some(SettingsBatch {
            updated,
            changed_keys,
            noted_restart,
        });
    }
    let mut updated = current.clone();
    let mut changed_keys = Vec::with_capacity(reset_map.len());
    let mut noted_restart = false;
    for (key, value) in reset_map {
        match updated.with(&key, value) {
            Ok(next) => {
                if next != updated {
                    updated = next;
                    noted_restart |= RESTART_KEYS.contains(&key.as_str());
                    changed_keys.push(key);
                }
            }
            Err(err) => {
                tracing::warn!(
                    key = %key,
                    %err,
                    "failed to apply default value during settings reset"
                );
            }
        }
    }
    (!changed_keys.is_empty()).then_some(SettingsBatch {
        updated,
        changed_keys,
        noted_restart,
    })
}

fn commit_settings_batch(
    win: &mut BrowserWindow,
    core: &mut Core,
    batch: SettingsBatch,
    label: &'static str,
    savepoint: &'static str,
) -> bool {
    core.settings = batch.updated.clone();
    let saved_keys = batch.changed_keys.clone();
    let updated = batch.updated;
    core.db.execute(label, move |conn| {
        save_keys_atomic(conn, &updated, &saved_keys, savepoint)
    });
    if batch.noted_restart {
        core.restart_pending = true;
    }
    let restart = batch.noted_restart
        || (batch.changed_keys.iter().any(|k| k.starts_with("proxy_"))
            && core.proxy.restart_wanted(&core.settings));
    win.mark_dirty();
    core.queue(AppAction::SettingsChanged {
        keys: batch.changed_keys,
    });
    restart
}

fn merge_live_favicons<'a>(
    hosts: Vec<String>,
    icons: &mut std::collections::HashMap<String, String>,
    lookup: impl Fn(&str) -> Option<&'a str>,
) {
    for host in hosts {
        if let Some(icon) = lookup(&host) {
            if icons.get(&host).map(String::as_str) != Some(icon) {
                let icon = icon.to_string();
                icons.insert(host, icon);
            }
        }
    }
}

pub fn set_setting(
    win: &mut BrowserWindow,
    core: &mut Core,
    key: &str,
    value: Value,
) -> Result<bool, CmdError> {
    let updated = core.settings.with(key, value).map_err(|err| match err {
        crate::settings::SettingsError::InvalidValue { .. } => {
            CmdError::new("setting_invalid", err.to_string())
        }
        other => CmdError::invalid(other.to_string()),
    })?;
    if updated == core.settings {
        return Ok(false);
    }
    core.settings = updated.clone();
    let saved_key = key.to_string();
    core.db.execute("save setting", move |conn| {
        updated
            .save_key(conn, &saved_key)
            .map_err(|err| crate::storage::Error::Invalid(err.to_string()))
    });
    let noted = RESTART_KEYS.contains(&key);
    if noted {
        core.restart_pending = true;
    }
    // The proxy settings may call for a restart too; that is not noted down
    // but asked each time, because changing the setting back undoes it.
    let restart = noted || (key.starts_with("proxy_") && core.proxy.restart_wanted(&core.settings));
    win.mark_dirty();
    core.queue(AppAction::SettingsChanged {
        keys: vec![key.to_string()],
    });
    Ok(restart)
}

/// Shows the system's folder picker for the download folder, and saves the
/// folder chosen as one typed into the field would be: the same check, the
/// same notice to every window. Answers `{ "path": ... }`, `null` when the
/// picker was closed without a choice. (Only the settings page may ask: the
/// capability table says so.)
fn choose_download_dir(win: &mut BrowserWindow, core: &mut Core, responder: Responder) -> Handled {
    // The picker belongs to the browser window, as a dialog of it would.
    #[cfg(windows)]
    let owner = {
        use tao::platform::windows::WindowExtWindows;
        win.window.hwnd()
    };
    #[cfg(not(windows))]
    let owner = 0;
    let window = win.id();
    let events = core.events.clone();
    let start = core.download_dir();
    let started = crate::app::shell::platform::pick_folder(owner, &start, move |picked| {
        // Back on the window's thread: settings live there.
        let task = move |app: &mut App| {
            let reply = match picked {
                Ok(None) => Ok(json!({ "path": null })),
                Ok(Some(folder)) => {
                    // A window closed meanwhile took its page along.
                    let Some(win) = app.windows.get_mut(&window) else {
                        return;
                    };
                    let path = folder.to_string_lossy().into_owned();
                    if crate::settings::is_download_folder(&path) {
                        set_setting(win, &mut app.core, "download_dir", json!(path))
                            .map(|_| json!({ "path": path }))
                    } else {
                        // The picker offers the network too; downloads stay
                        // on this computer's drives (`Settings::validate`).
                        // Said in words of its own: nothing was typed wrong.
                        Err(CmdError::new(
                            "network_folder",
                            "downloads are saved to a drive of this computer",
                        ))
                    }
                }
                Err(err) => Err(CmdError::internal(err)),
            };
            responder.send(reply);
        };
        let _ = events.send_event(UserEvent::Task(Box::new(task)));
    });
    match started {
        Ok(()) => None,
        Err(err) if err.kind() == std::io::ErrorKind::Unsupported => Some(Err(
            CmdError::unsupported("there is no folder picker on this system"),
        )),
        // One picker at a time for all the windows: the one open is in
        // another window (this window's button waits while its own opens).
        // A code of its own, so that the page can say where it is.
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Some(Err(CmdError::new(
            "folder_picker_open",
            "a folder picker is already open",
        ))),
        Err(err) => Some(Err(CmdError::internal(err))),
    }
}

/// What the settings page shows about the default browser:
/// `{ "supported": bool, "is_default": bool | null }`. Windows is asked on a
/// thread of its own; the answer comes when it has said.
fn default_browser_state(responder: Responder) -> Handled {
    let supported = crate::app::default_browser::supported();
    if !supported {
        return Some(Ok(json!({ "supported": false, "is_default": null })));
    }
    crate::app::shell::platform::ask_default_browser(move |is_default| {
        responder.send(Ok(json!({ "supported": true, "is_default": is_default })));
    });
    None
}

/// Registers the browser with Windows and opens the page of Windows
/// Settings where the user makes it the default (an application cannot do
/// that itself). Answers `{ "opened": true }` once Settings was asked to
/// open; the page asks again for the state when it is shown again.
fn make_default_browser(responder: Responder) -> Handled {
    if !crate::app::default_browser::supported() {
        return Some(Err(CmdError::unsupported(
            "there is no default browser to choose on this system",
        )));
    }
    crate::app::shell::platform::make_default_browser(move |outcome| {
        responder.send(match outcome {
            Ok(()) => Ok(json!({ "opened": true })),
            Err(err) => {
                tracing::warn!(error = %err, "could not offer to make the browser the default");
                Err(CmdError::internal(err))
            }
        });
    });
    None
}

fn settings_payload(core: &Core) -> Value {
    json!({
        "search_index": 1,
        "values": core.settings,
        "defaults": Settings::default(),
        "restart_keys": RESTART_KEYS,
        "restart_pending": core.restart_wanted(),
        "accents": crate::settings::ACCENTS,
        "languages": crate::settings::LANGUAGES,
        "search_engines": SearchEngine::all_builtin(),
        "newtab_widgets": crate::settings::NEWTAB_WIDGETS,
        "download_dir": core.download_dir().to_string_lossy(),
        "language": core.language,
        // What "the language of Windows" means for translations here.
        "translate_system": crate::app::shell::state::translate_target(
            &Settings::default(),
            &core.language,
        ),
    })
}

/// Start of a "clear the last ..." range, in Unix ms.
fn range_start(range: &str) -> Option<i64> {
    const HOUR: i64 = 3_600_000;
    let now = now_ms();
    Some(match range {
        "hour" => now - HOUR,
        "day" => now - 24 * HOUR,
        "week" => now - 7 * 24 * HOUR,
        "month" => now - 30 * 24 * HOUR,
        "all" => 0,
        _ => return None,
    })
}

/// The currency the rates widget shows rates in: the user's choice, or
/// the one of the interface's language.
pub(super) fn rates_base(core: &Core) -> String {
    if core.settings.newtab_currency.is_empty() {
        crate::widgets::currency_for_language(&core.language).to_string()
    } else {
        core.settings.newtab_currency.clone()
    }
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    caller: &Caller,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    // Capture the requesting window's privacy mode before asynchronous DB work.
    let prefetch_icons = core.settings.may_prefetch_site_icons(win.private);
    match command {
        // ---- settings ----------------------------------------------------
        "settings.get" => Some(Ok(settings_payload(core))),
        "settings.search" => {
            use crate::settings::search::{Index, Request};
            let request: Request = parse!(raw);
            let Some(tab) = caller.tab else {
                return Some(Err(CmdError::forbidden()));
            };
            if let Some(catalog) = request.catalog {
                win.settings_index = Index::build(catalog, request.elsewhere)
                    .map(|index| (tab, request.revision, index));
            }
            let plan = win
                .settings_index
                .as_ref()
                .filter(|(id, rev, _)| *id == tab && *rev == request.revision)
                .and_then(|(_, _, index)| index.search(&request.query, request.revision));
            Some(Ok(plan.unwrap_or(Value::Null)))
        }
        "settings.set" => {
            #[derive(Deserialize)]
            struct Set {
                key: String,
                value: Value,
            }
            let set: Set = parse!(raw);
            if !may_set_setting(caller.principal, &set.key) {
                return Some(Err(CmdError::forbidden()));
            }
            Some(
                set_setting(win, core, &set.key, set.value)
                    .map(|restart| json!({ "restart_required": restart })),
            )
        }
        "settings.set_many" => {
            #[derive(Deserialize)]
            struct SetMany {
                values: serde_json::Map<String, Value>,
            }
            let body: SetMany = parse!(raw);
            if body.values.is_empty() {
                return Some(Ok(json!({ "restart_required": false, "changed": [] })));
            }
            for key in body.values.keys() {
                if !may_set_setting(caller.principal, key) {
                    return Some(Err(CmdError::forbidden()));
                }
            }
            let entries: Vec<(String, Value)> = body.values.into_iter().collect();
            let (updated, changed_keys) = match core.settings.with_many(entries) {
                Ok(pair) => pair,
                Err(err) => {
                    return Some(Err(match err {
                        crate::settings::SettingsError::InvalidValue { .. } => {
                            CmdError::new("setting_invalid", err.to_string())
                        }
                        other => CmdError::invalid(other.to_string()),
                    }));
                }
            };
            if changed_keys.is_empty() {
                return Some(Ok(json!({ "restart_required": false, "changed": [] })));
            }
            let noted_restart = changed_keys
                .iter()
                .any(|key| RESTART_KEYS.contains(&key.as_str()));
            let changed = changed_keys.clone();
            let restart = commit_settings_batch(
                win,
                core,
                SettingsBatch {
                    updated,
                    changed_keys,
                    noted_restart,
                },
                "save settings batch",
                "settings_set_many",
            );
            Some(Ok(
                json!({ "restart_required": restart, "changed": changed }),
            ))
        }
        "settings.reset" => {
            // Appearance and behaviour only: proxy configuration and the
            // shared new-tab note are excluded by reset_values(), so write
            // only changed keys atomically inside one savepoint rather than
            // calling save_all() (which could overwrite a concurrent note edit).
            let restart = compute_settings_reset(&core.settings).is_some_and(|batch| {
                commit_settings_batch(win, core, batch, "reset settings", "settings_reset")
            });
            Some(Ok(json!({ "restart_required": restart })))
        }
        "settings.reset_section" => {
            #[derive(Deserialize)]
            struct Section {
                section: String,
            }
            let req: Section = parse!(raw);
            let Some(values) = core.settings.section_reset_values(&req.section) else {
                return Some(Err(CmdError::invalid("unknown settings section")));
            };
            let pairs: Vec<(String, Value)> = values
                .into_iter()
                .filter(|(k, _)| may_set_setting(caller.principal, k))
                .collect();
            let restart = if pairs.is_empty() {
                false
            } else {
                let (updated, changed_keys) = match core.settings.with_many(pairs) {
                    Ok(res) => res,
                    Err(err) => return Some(Err(CmdError::invalid(err.to_string()))),
                };
                if changed_keys.is_empty() {
                    false
                } else {
                    let noted_restart = changed_keys
                        .iter()
                        .any(|key| RESTART_KEYS.contains(&key.as_str()));
                    commit_settings_batch(
                        win,
                        core,
                        SettingsBatch {
                            updated,
                            changed_keys,
                            noted_restart,
                        },
                        "reset settings section",
                        "settings_reset_section",
                    )
                }
            };
            Some(Ok(json!({ "restart_required": restart })))
        }
        "settings.export" => {
            let mut map = serde_json::Map::new();
            if let Ok(Value::Object(all)) = serde_json::to_value(&core.settings) {
                for (k, v) in all {
                    if !k.starts_with("proxy_") && k != "newtab_note" {
                        map.insert(k, v);
                    }
                }
            }
            Some(Ok(json!({
                "format": "velocity-settings",
                "version": 1,
                "settings": Value::Object(map),
            })))
        }
        "settings.import" => {
            #[derive(Deserialize)]
            struct Import {
                #[serde(default)]
                settings: serde_json::Map<String, Value>,
            }
            let body: Import = parse!(raw);
            if body.settings.is_empty() {
                return Some(Ok(json!({ "restart_required": false, "changed": 0 })));
            }
            let entries: Vec<(String, Value)> = body
                .settings
                .into_iter()
                .filter(|(k, _)| {
                    !k.starts_with("proxy_")
                        && k != "newtab_note"
                        && may_set_setting(caller.principal, k)
                })
                .collect();
            if entries.is_empty() {
                return Some(Ok(json!({ "restart_required": false, "changed": 0 })));
            }
            let (updated, changed_keys) = match core.settings.with_many(entries) {
                Ok(pair) => pair,
                Err(err) => {
                    return Some(Err(match err {
                        crate::settings::SettingsError::InvalidValue { .. } => {
                            CmdError::new("setting_invalid", err.to_string())
                        }
                        other => CmdError::invalid(other.to_string()),
                    }));
                }
            };
            let count = changed_keys.len();
            if count == 0 {
                return Some(Ok(json!({ "restart_required": false, "changed": 0 })));
            }
            let noted_restart = changed_keys
                .iter()
                .any(|key| RESTART_KEYS.contains(&key.as_str()));
            let restart = commit_settings_batch(
                win,
                core,
                SettingsBatch {
                    updated,
                    changed_keys,
                    noted_restart,
                },
                "import settings",
                "settings_import",
            );
            Some(Ok(json!({ "restart_required": restart, "changed": count })))
        }
        "settings.choose_download_dir" => choose_download_dir(win, core, responder),
        "settings.default_browser" => default_browser_state(responder),
        "settings.make_default_browser" => make_default_browser(responder),
        "search.engines" => Some(Ok(json!({
            "engines": SearchEngine::all_builtin(),
            "current": core.search_engine(),
        }))),

        // ---- history -----------------------------------------------------
        // ---- new tab widgets ------------------------------------------------
        "newtab.widgets" => Some(Ok(json!({
            "widgets": core.settings.newtab_widgets,
            "available": crate::settings::NEWTAB_WIDGETS,
            "city": core.settings.newtab_weather_city,
            "note": if win.private { "" } else { core.settings.newtab_note.as_str() },
            "currency": rates_base(core),
            "currencies": crate::widgets::CURRENCIES,
        }))),
        "newtab.set_currency" => {
            #[derive(Deserialize)]
            struct Currency {
                currency: String,
            }
            let asked: Currency = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            if let Err(err) = set_setting(win, core, "newtab_currency", json!(asked.currency)) {
                return Some(Err(err));
            }
            done()
        }
        "newtab.rates" => {
            let base = rates_base(core);
            if let Some(rates) = crate::widgets::kept_rates(&base) {
                return Some(to_value(rates));
            }
            let Some(address) = crate::widgets::rates_url(&base) else {
                return Some(Err(CmdError::invalid("no such currency")));
            };
            // By the route of the user's ordinary tabs, as the weather.
            core.proxy.download_in(
                crate::tabs::DEFAULT_CONTEXT,
                address,
                "Velocity-Browser",
                crate::widgets::WEATHER_MAX_ANSWER_BYTES,
                crate::widgets::WEATHER_TIMEOUT,
                move |answer| {
                    let rates = match answer {
                        Ok(bytes) => crate::widgets::parse_rates(&base, &bytes),
                        Err(err) => {
                            tracing::debug!(error = %err, "the exchange rates could not be reached");
                            None
                        }
                    };
                    match rates {
                        Some(rates) => {
                            crate::widgets::keep_rates(&rates);
                            responder.send(to_value(rates));
                        }
                        None => responder.send(Err(CmdError::new(
                            "unreachable",
                            "the exchange rates could not be had",
                        ))),
                    }
                },
            );
            None
        }
        "newtab.set_note" => {
            #[derive(Deserialize)]
            struct Note {
                text: String,
                expected: String,
            }
            if win.private {
                return Some(Err(CmdError::invalid(
                    "notes are unavailable in private windows",
                )));
            }
            let Note { text, expected } = parse!(raw);
            if text.chars().count() > crate::settings::NEWTAB_NOTE_MAX_CHARS {
                return Some(Err(CmdError::invalid("note too long")));
            }
            core.db_then(
                move |conn| {
                    let conflict = Settings::save_note(conn, &expected, &text)?;
                    Ok((text, conflict))
                },
                move |app, result| {
                    responder.send(result.map_err(CmdError::from).map(|(text, conflict)| {
                        if let Some(current) = conflict {
                            return json!({"conflict":current});
                        }
                        if app.core.settings.newtab_note != text {
                            app.core.settings.newtab_note = text;
                            for win in app.windows.values().filter(|w| !w.private) {
                                win.broadcast_page_event("newtab.note_changed", &Value::Null);
                            }
                        }
                        Value::Null
                    }));
                },
            );
            None
        }
        "newtab.set_widgets" => {
            #[derive(Deserialize)]
            struct Widgets {
                widgets: Vec<String>,
                #[serde(default)]
                city: Option<String>,
            }
            let asked: Widgets = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            let mut pairs = Vec::with_capacity(2);
            pairs.push(("newtab_widgets", json!(asked.widgets)));
            if let Some(city) = asked.city {
                pairs.push(("newtab_weather_city", json!(city.trim())));
            }
            match apply_settings_patch(&core.settings, pairs) {
                Ok(Some(batch)) => {
                    commit_settings_batch(win, core, batch, "set newtab widgets", "newtab_widgets");
                }
                Ok(None) => {}
                Err(err) => return Some(Err(err)),
            }
            done()
        }
        "newtab.system" => Some(Ok(crate::widgets::system_load())),
        "newtab.weather" => {
            let city = core.settings.newtab_weather_city.clone();
            if city.trim().is_empty() {
                return Some(Err(CmdError::new("no_city", "no place was named")));
            }
            if let Some(weather) = crate::widgets::kept_weather(&city) {
                return Some(to_value(weather));
            }
            let Some(address) = crate::widgets::geocode_url(&city, &core.language) else {
                return Some(Err(CmdError::new("no_city", "no place was named")));
            };
            let events = core.events.clone();
            // Both requests go by the route of the user's ordinary tabs.
            core.proxy.download_in(
                crate::tabs::DEFAULT_CONTEXT,
                address,
                "Velocity-Browser",
                crate::widgets::WEATHER_MAX_ANSWER_BYTES,
                crate::widgets::WEATHER_TIMEOUT,
                move |found| {
                    let place = match found {
                        Ok(bytes) => match crate::widgets::parse_place(&bytes) {
                            Some(place) => place,
                            None => {
                                return responder.send(Err(CmdError::new(
                                    "place_not_found",
                                    "no such place",
                                )))
                            }
                        },
                        Err(err) => {
                            tracing::debug!(error = %err, "the weather's place could not be looked up");
                            return responder.send(Err(CmdError::new("unreachable", "the weather service could not be reached")));
                        }
                    };
                    let Some(forecast) = crate::widgets::forecast_url(&place) else {
                        return responder.send(Err(CmdError::new("unreachable", "no forecast")));
                    };
                    let _ = events.send_event(UserEvent::Task(Box::new(move |app: &mut App| {
                        app.core.proxy.download_in(
                            crate::tabs::DEFAULT_CONTEXT,
                            forecast,
                            "Velocity-Browser",
                            crate::widgets::WEATHER_MAX_ANSWER_BYTES,
                            crate::widgets::WEATHER_TIMEOUT,
                            move |answer| {
                                let weather = match answer {
                                    Ok(bytes) => crate::widgets::parse_weather(place, &bytes),
                                    Err(err) => {
                                        tracing::debug!(error = %err, "the weather forecast could not be reached");
                                        None
                                    }
                                };
                                match weather {
                                    Some(weather) => {
                                        crate::widgets::keep_weather(&city, &weather);
                                        responder.send(to_value(weather));
                                    }
                                    None => responder.send(Err(CmdError::new(
                                        "unreachable",
                                        "the weather service could not be reached",
                                    ))),
                                }
                            },
                        );
                    })));
                },
            );
            None
        }
        "newtab.sites" => {
            let window = win.id();
            let base = raw.get("base").and_then(Value::as_u64);
            let grouped = raw.get("grouped_icons").and_then(Value::as_bool) == Some(true);
            let known = raw.get("known").cloned().unwrap_or_default();
            // Only what the user added by hand: never sites from the history.
            core.db_then(
                |conn| {
                    let sites = history::list_newtab_sites(conn)?;
                    let hosts = unique_non_empty_hosts(sites.iter().map(|site| site.host.as_str()));
                    let icons = history::favicons_of(conn, &hosts)?;
                    Ok((sites, icons))
                },
                move |app, result| {
                    responder.send(result.map_err(CmdError::from).map(|(sites, icons)| {
                        let mut missing = MissingFavicons::default();
                        let cache = app
                            .windows
                            .get_mut(&window)
                            .map(|w| &mut w.shortcut_snapshot);
                        let core = &app.core;
                        let reply = crate::browser::newtab::project_versioned(
                            sites,
                            grouped,
                            &known,
                            cache,
                            base,
                            |site| {
                                let icon = core
                                    .favicon_for_host(&site.host)
                                    .map(AsRef::as_ref)
                                    .or_else(|| icons.get(&site.host).map(String::as_str));
                                if prefetch_icons && icon.is_none() {
                                    missing.push(&site.host, &site.url);
                                }
                                icon
                            },
                        );
                        if !missing.urls.is_empty() {
                            app.core.prefetch_missing_favicons(missing.urls);
                        }
                        reply
                    }))
                },
            );
            None
        }
        "newtab.add_site" => {
            #[derive(Deserialize)]
            struct AddSite {
                #[serde(default)]
                title: String,
                url: String,
            }
            let add: AddSite = parse!(raw);
            let Some(normalized) = history::normalize_newtab_url(&add.url) else {
                return Some(Err(CmdError::new(
                    "url_not_allowed",
                    "please enter a valid web address",
                )));
            };
            let title = add.title;
            let now = now_ms();
            core.db_then(
                move |conn| {
                    let site = history::add_newtab_site(conn, &title, &normalized, now)?;
                    let stored = match &site {
                        Some(s) => history::favicons_of(conn, std::slice::from_ref(&s.host))?,
                        None => std::collections::HashMap::new(),
                    };
                    Ok((site, stored))
                },
                move |app, result| match result {
                    Ok((Some(site), stored)) => {
                        let favicon = app
                            .core
                            .favicon_for_host(&site.host)
                            .map(AsRef::as_ref)
                            .or_else(|| stored.get(&site.host).map(String::as_str))
                            .map(str::to_owned);
                        if prefetch_icons && favicon.is_none() {
                            app.core.prefetch_missing_favicons([site.url.clone()]);
                        }
                        newtab_changed(app);
                        responder.send(Ok(json!({
                            "id": site.id,
                            "title": site.title,
                            "url": site.url,
                            "host": site.host,
                            "position": site.position,
                            "favicon": favicon,
                        })));
                    }
                    Ok((None, _)) => responder.send(Err(CmdError::new(
                        "url_not_allowed",
                        "please enter a valid web address",
                    ))),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "newtab.update_site" => {
            #[derive(Deserialize)]
            struct UpdateSite {
                id: i64,
                #[serde(default)]
                title: String,
                url: String,
            }
            let upd: UpdateSite = parse!(raw);
            let Some(normalized) = history::normalize_newtab_url(&upd.url) else {
                return Some(Err(CmdError::new(
                    "url_not_allowed",
                    "please enter a valid web address",
                )));
            };
            let title = upd.title;
            newtab_write(
                core,
                responder,
                move |conn| match history::update_newtab_site(conn, upd.id, &title, &normalized)? {
                    Ok(updated) => Ok(json!({ "updated": updated })),
                    Err(code) => Err(CmdError::new(code, "please enter a valid web address")),
                },
            )
        }
        "newtab.delete_site" => {
            #[derive(Deserialize)]
            struct DeleteSite {
                id: i64,
            }
            let del: DeleteSite = parse!(raw);
            newtab_write(core, responder, move |conn| {
                Ok(json!({ "deleted": history::delete_newtab_site(conn, del.id)? }))
            })
        }
        "newtab.move_site" => {
            #[derive(Deserialize)]
            struct MoveSite {
                id: i64,
                index: usize,
            }
            let mv: MoveSite = parse!(raw);
            newtab_write(core, responder, move |conn| {
                Ok(json!({ "moved": history::move_newtab_site(conn, mv.id, mv.index)? }))
            })
        }
        "onboarding.state" => {
            let proxies: Vec<Value> = core
                .proxy
                .profiles()
                .iter()
                // One switched off in the Proxy Manager is not offered as
                // the connection for every site.
                .filter(|p| p.enabled)
                .map(|p| {
                    json!({
                        "id": p.id,
                        "name": p.name,
                        "kind": p.kind,
                        "is_vpn_key": p.kind.is_key(),
                        "host": p.host,
                        "port": p.port,
                    })
                })
                .collect();
            Some(Ok(json!({
                "completed": core.settings.onboarding_completed,
                "theme": core.settings.theme,
                "proxy_mode": core.settings.proxy_mode,
                "proxy_active_id": core.settings.proxy_active_id,
                "proxy_kill_switch": core.settings.proxy_kill_switch,
                "proxy_failover_enabled": core.settings.proxy_failover.enabled,
                "proxy_engine": core.settings.proxy_engine,
                "notify_proxy_issues": core.settings.notify_proxy_issues,
                "proxy_connect_on_start": core.settings.proxy_connect_on_start,
                "proxies": proxies,
            })))
        }
        "onboarding.apply" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct OnboardingApply {
                completed: Option<bool>,
                theme: Option<Value>,
                proxy_mode: Option<Value>,
                proxy_active_id: Option<Value>,
                proxy_kill_switch: Option<bool>,
                proxy_failover_enabled: Option<bool>,
                proxy_engine: Option<Value>,
                notify_proxy_issues: Option<bool>,
                proxy_connect_on_start: Option<bool>,
            }
            let body: OnboardingApply = parse!(raw);
            let mut pairs: Vec<(&'static str, Value)> = Vec::new();
            if let Some(theme) = body.theme {
                pairs.push(("theme", theme));
            }
            if let Some(active) = body.proxy_active_id {
                pairs.push(("proxy_auto_country", Value::Null));
                pairs.push(("proxy_active_id", active));
            }
            if let Some(mode) = body.proxy_mode {
                pairs.push(("proxy_mode", mode));
            }
            if let Some(ks) = body.proxy_kill_switch {
                pairs.push(("proxy_kill_switch", json!(ks)));
            }
            if let Some(fo) = body.proxy_failover_enabled {
                let mut failover = core.settings.proxy_failover.clone();
                failover.enabled = fo;
                pairs.push(("proxy_failover", json!(failover)));
            }
            if let Some(engine) = body.proxy_engine {
                pairs.push(("proxy_engine", engine));
            }
            if let Some(notify) = body.notify_proxy_issues {
                pairs.push(("notify_proxy_issues", json!(notify)));
            }
            if let Some(connect) = body.proxy_connect_on_start {
                pairs.push(("proxy_connect_on_start", json!(connect)));
            }
            if let Some(done_flag) = body.completed {
                pairs.push(("onboarding_completed", json!(done_flag)));
            }
            let restart = match apply_settings_patch(&core.settings, pairs) {
                Ok(Some(batch)) => commit_settings_batch(
                    win,
                    core,
                    batch,
                    "apply onboarding settings",
                    "onboarding_apply",
                ),
                Ok(None) => false,
                Err(err) => return Some(Err(err)),
            };
            Some(Ok(json!({ "restart": restart })))
        }
        "history.query" => {
            let picker = caller.principal == Principal::Overlay;
            if picker && win.private {
                return Some(Ok(json!([])));
            }
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Query {
                scope: history::Scope,
                text: String,
                /// The time and the id of the last visit the page shows:
                /// the next page begins after it, even among visits of the
                /// same millisecond.
                before: Option<i64>,
                before_id: Option<i64>,
                limit: u32,
                /// When true, return `{ items, icons }` with unique host
                /// favicons stored once instead of repeating `favicon` per row.
                grouped_icons: bool,
                url_refs: bool,
                mode: Option<String>,
            }
            let query: Query = parse!(raw);
            let limit = if query.limit == 0 {
                150
            } else {
                query.limit.min(500)
            };
            // Without an id, the next page begins below that millisecond.
            let before = query
                .before
                .map(|time| (time, query.before_id.unwrap_or(i64::MIN)));
            if picker {
                let window = win.id();
                let scope = query.scope;
                core.db_then(
                    move |conn| history::saved_matches(conn, &query.text, scope),
                    move |app, result| {
                        responder.send(result.map_err(CmdError::from).map(|items| {
                            let Some(win) = app.windows.get(&window).filter(|win| !win.private)
                            else {
                                return json!([]);
                            };
                            let open = win.strip.tabs().iter().map(|tab| tab.url.as_str());
                            let closed = win
                                .strip
                                .closed()
                                .take(crate::tabs::CLOSED_TABS_LIMIT)
                                .map(|tab| tab.url.as_str());
                            let rows = history::visible_matches(items, scope, open.chain(closed));
                            let mut icons = RowIcons::new(query.grouped_icons);
                            let items = rows
                                .into_iter()
                                .map(|item| {
                                    let mut row = json!(item);
                                    icons.attach(
                                        &mut row,
                                        &item.host,
                                        app.core.favicon_for_host(&item.host).map(AsRef::as_ref),
                                    );
                                    row
                                })
                                .collect();
                            icons.finish(Value::Array(items))
                        }))
                    },
                );
                return None;
            }
            let grouped_icons = query.grouped_icons;
            let compact = grouped_icons && query.mode.is_some();
            core.db_then(
                move |conn| {
                    history::view::window(
                        conn,
                        &query.text,
                        before,
                        limit,
                        query.mode.as_deref().unwrap_or_default(),
                        compact,
                    )
                },
                move |app, result| {
                    responder.send(result.map_err(CmdError::from).map(|window| {
                        let mut reply = history_reply(
                            &app.core,
                            window.items,
                            grouped_icons,
                            compact,
                            window.days,
                        );
                        if compact && query.url_refs {
                            history::view::compact_urls(&mut reply);
                        }
                        if let Some(stats) = window.stats {
                            reply["stats"] = stats;
                        }
                        reply
                    }))
                },
            );
            None
        }
        "history.delete_visit" => {
            #[derive(Deserialize)]
            struct Visit {
                id: i64,
                stamp: String,
            }
            let visit: Visit = parse!(raw);
            core.db_then(
                move |conn| {
                    Ok(deleted_if_current(history::delete_displayed(
                        conn,
                        &[visit.id],
                        &[visit.stamp],
                    )?))
                },
                move |app, result| match result {
                    Ok(Ok(val)) => {
                        app.core.queue(AppAction::HistoryChanged);
                        responder.send(Ok(val));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "history.delete_selected" => {
            #[derive(Deserialize)]
            struct Selection {
                ids: Vec<i64>,
                stamps: Vec<String>,
            }
            let selection: Selection = parse!(raw);
            core.db_then(
                move |conn| {
                    Ok(deleted_if_current(history::delete_displayed(
                        conn,
                        &selection.ids,
                        &selection.stamps,
                    )?))
                },
                move |app, result| match result {
                    Ok(Ok(val)) => {
                        app.core.queue(AppAction::HistoryChanged);
                        responder.send(Ok(val));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "history.delete_url" => {
            #[derive(Deserialize)]
            struct Page {
                id: i64,
                url: String,
            }
            let page: Page = parse!(raw);
            core.db_then(
                move |conn| {
                    Ok(deleted_if_current(history::delete_displayed_url(
                        conn, page.id, &page.url,
                    )?))
                },
                move |app, result| match result {
                    Ok(Ok(val)) => {
                        app.core.queue(AppAction::HistoryChanged);
                        responder.send(Ok(val));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "history.delete_host" => {
            #[derive(Deserialize)]
            struct Host {
                host: String,
            }
            let host: Host = parse!(raw);
            let target = host.host.trim().to_string();
            if target.is_empty() {
                return Some(Err(CmdError::invalid("host is empty")));
            }
            core.db_then(
                move |conn| history::delete_host(conn, &target),
                move |app, result| match result {
                    Ok(removed) => {
                        if removed > 0 {
                            app.core.queue(AppAction::HistoryChanged);
                        }
                        responder.send(Ok(json!({ "removed": removed })));
                    }
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "history.top_sites" => {
            #[derive(Deserialize, Default)]
            struct Top {
                limit: Option<u32>,
            }
            let top: Top = parse!(raw);
            let limit = top.limit.unwrap_or(8).clamp(1, 24);
            db(core, responder, move |conn| {
                let sites = history::top_sites(conn, limit)?;
                let hosts: Vec<String> = sites.iter().map(|s| s.host.clone()).collect();
                let icons = history::favicons_of(conn, &hosts)?;
                Ok(json!({
                    "sites": sites.into_iter().map(|s| {
                        let icon = icons.get(&s.host).cloned();
                        json!({
                            "id": s.id,
                            "url": s.url,
                            "title": s.title,
                            "host": s.host,
                            "visits": s.visit_count,
                            "favicon": icon,
                        })
                    }).collect::<Vec<_>>()
                }))
            })
        }
        "history.clear" => {
            #[derive(Deserialize)]
            struct Clear {
                range: String,
            }
            let clear: Clear = parse!(raw);
            let Some(from) = range_start(&clear.range) else {
                return Some(Err(CmdError::invalid("unknown range")));
            };
            if from == 0 {
                core.clear_records(true, false, false, move |_, result| {
                    responder.send(result.map(|()| json!({"removed": 0})))
                });
            } else {
                core.db_then(
                    move |conn| history::delete_range(conn, from, i64::MAX),
                    move |app, result| {
                        responder.send(result.map_err(CmdError::from).map(|removed| {
                            app.core.metrics.clear_navigations();
                            if removed > 0 {
                                app.core.queue(AppAction::HistoryChanged);
                            }
                            json!({ "removed": removed })
                        }));
                    },
                );
            }
            None
        }
        "history.stats" => db(core, responder, |conn| Ok(history::view::stats(conn)?)),

        // ---- bookmarks ---------------------------------------------------
        // Preserve the legacy full-list command. Only the toolbar's live
        // snapshot is capped.
        "bookmarks.bar" => db(core, responder, |conn| {
            let items = bookmarks::children(conn, bookmarks::BAR_ID).map_err(bookmark_error)?;
            Ok(Value::Array(items.into_iter().map(|item| json!({
                "id": item.id, "title": item.title, "url": item.url, "is_folder": item.is_folder
            })).collect()))
        }),
        "bookmarks.view" => {
            #[derive(Deserialize)]
            struct Folder {
                id: i64,
                offset: Option<u32>,
                after: Option<i64>,
            }
            let refs = raw.get("url_refs").and_then(Value::as_bool) == Some(true);
            let folder: Folder = parse!(raw);
            core.db_then(
                move |conn| {
                    let (page, more) = match if folder.offset.is_some() {
                        // Resolve the anchor on the DB worker. Earlier siblings
                        // may have been deleted or renumbered since the last page.
                        let cursor = if let Some(after) = folder.after {
                            let Some(cursor) = bookmark_anchor_cursor(conn, folder.id, after)?
                            else {
                                return Ok(Ok(None));
                            };
                            Some(cursor)
                        } else {
                            None
                        };
                        bookmarks::view::page_window(conn, folder.id, folder.offset, cursor)
                    } else {
                        bookmarks::view::page(conn, folder.id).map(|page| (page, false))
                    } {
                        Ok(page) => page,
                        Err(err) => return Ok(Err(bookmark_error(err))),
                    };
                    let hosts = page.hosts();
                    let icons = history::favicons_of(conn, &hosts)?;
                    Ok(Ok(Some((page, hosts, icons, more))))
                },
                move |app, result| {
                    let reply = match result {
                        Ok(Ok(None)) => Ok(json!({"stale":true})),
                        Ok(Ok(Some((page, hosts, mut icons, more)))) => {
                            merge_live_favicons(hosts, &mut icons, |host| {
                                app.core.favicon_for_host(host).map(AsRef::as_ref)
                            });
                            if prefetch_icons {
                                let mut missing = MissingFavicons::default();
                                for item in &page.items {
                                    if !item.host.is_empty() && !icons.contains_key(&item.host) {
                                        if let Some(url) = item.url.as_deref() {
                                            missing.push(&item.host, url);
                                        }
                                    }
                                }
                                if !missing.urls.is_empty() {
                                    app.core.prefetch_missing_favicons(missing.urls);
                                }
                            }
                            to_value(page).map(|mut view| {
                                view["icons"] = Value::Object(
                                    icons
                                        .into_iter()
                                        .map(|(host, data)| (host, Value::String(data)))
                                        .collect(),
                                );
                                if folder.offset.is_some() {
                                    view["more"] = more.into();
                                    compact_icons(&mut view);
                                    bookmarks::view::index_sites(&mut view);
                                    if refs {
                                        history::view::compact_urls(&mut view);
                                    }
                                }
                                view
                            })
                        }
                        Ok(Err(err)) => Err(err),
                        Err(err) => Err(err.into()),
                    };
                    responder.send(reply);
                },
            );
            None
        }
        "bookmarks.tree" => {
            let grouped = raw.get("grouped_icons").and_then(Value::as_bool) == Some(true);
            core.db_then(
                |conn| {
                    let tree = match bookmarks::tree(conn) {
                        Ok(tree) => tree,
                        Err(err) => return Ok(Err(bookmark_error(err))),
                    };
                    let mut hosts = Vec::new();
                    collect_bookmark_tree_hosts(&tree, &mut hosts);
                    let icons = history::favicons_of(conn, &hosts)?;
                    Ok(Ok((tree, icons)))
                },
                move |app, result| {
                    let reply = match result {
                        Ok(Ok((tree, icons))) => to_value(tree).map(|mut value| {
                            let mut missing = prefetch_icons.then(MissingFavicons::default);
                            let mut output = RowIcons::new(grouped);
                            attach_bookmark_tree_favicons(
                                &mut value,
                                &|host| {
                                    app.core
                                        .favicon_for_host(host)
                                        .map(AsRef::as_ref)
                                        .or_else(|| icons.get(host).map(String::as_str))
                                },
                                &mut missing,
                                &mut output,
                            );
                            if let Some(missing) = missing.filter(|m| !m.urls.is_empty()) {
                                app.core.prefetch_missing_favicons(missing.urls);
                            }
                            output.finish(value)
                        }),
                        Ok(Err(err)) => Err(err),
                        Err(err) => Err(err.into()),
                    };
                    responder.send(reply);
                },
            );
            None
        }
        "bookmarks.children" => {
            let grouped = raw.get("grouped_icons").and_then(Value::as_bool) == Some(true);
            #[derive(Deserialize)]
            struct Id {
                id: i64,
                offset: Option<u32>,
            }
            let id: Id = parse!(raw);
            if let Some(offset) = id.offset {
                core.db_then(
                    move |conn| {
                        let menu = match bookmarks::view::menu_page(conn, id.id, offset) {
                            Ok(menu) => menu,
                            Err(err) => return Ok(Err(bookmark_error(err))),
                        };
                        let hosts = menu.hosts();
                        let icons = history::favicons_of(conn, &hosts)?;
                        Ok(Ok((menu, hosts, icons)))
                    },
                    move |app, result| {
                        let reply = match result {
                            Ok(Ok((menu, hosts, mut icons))) => {
                                merge_live_favicons(hosts, &mut icons, |host| {
                                    app.core.favicon_for_host(host).map(AsRef::as_ref)
                                });
                                if prefetch_icons {
                                    let mut missing = MissingFavicons::default();
                                    for row in &menu.items {
                                        if !icons.contains_key(&row.host) {
                                            if let Some(url) = row.url.as_deref() {
                                                missing.push(&row.host, url);
                                            }
                                        }
                                    }
                                    if !missing.urls.is_empty() {
                                        app.core.prefetch_missing_favicons(missing.urls);
                                    }
                                }
                                Ok(json!({"items": menu.items, "next_offset":menu.next_offset, "icons":icons}))
                            }
                            Ok(Err(err)) => Err(err),
                            Err(err) => Err(err.into()),
                        };
                        responder.send(reply);
                    }
                );
                return None;
            }
            // With the icons of the sites, as the bookmarks bar has them.
            core.db_then(
                move |conn| {
                    let children = match bookmarks::children(conn, id.id) {
                        Ok(children) => children,
                        Err(err) => return Ok(Err(bookmark_error(err))),
                    };
                    let mut unique_hosts = std::collections::HashSet::new();
                    for item in &children {
                        if let Some(url) = item.url.as_deref() {
                            let host = crate::navigation::host_of(url);
                            if !host.is_empty() {
                                unique_hosts.insert(host);
                            }
                        }
                    }
                    let hosts: Vec<String> = unique_hosts.into_iter().collect();
                    let icons = history::favicons_of(conn, &hosts)?;
                    Ok(Ok((children, icons)))
                },
                move |app, result| {
                    let reply = match result {
                        Ok(Ok((children, icons))) => to_value(children).map(|mut list| {
                            let mut missing = MissingFavicons::default();
                            let mut output = RowIcons::new(grouped);
                            for item in list.as_array_mut().into_iter().flatten() {
                                let url = item["url"].as_str().unwrap_or_default();
                                let host = crate::navigation::host_of(url);
                                let icon = app
                                    .core
                                    .favicon_for_host(&host)
                                    .map(AsRef::as_ref)
                                    .or_else(|| icons.get(&host).map(String::as_str));
                                if prefetch_icons && icon.is_none() {
                                    missing.push(&host, url);
                                }
                                output.attach(item, &host, icon);
                            }
                            if !missing.urls.is_empty() {
                                app.core.prefetch_missing_favicons(missing.urls);
                            }
                            output.finish(list)
                        }),
                        Ok(Err(err)) => Err(err),
                        Err(err) => Err(err.into()),
                    };
                    responder.send(reply);
                },
            );
            None
        }
        "bookmarks.item" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            db(core, responder, move |conn| {
                to_value(bookmarks::get(conn, id.id).map_err(bookmark_error)?)
            })
        }
        "bookmarks.folders" => {
            let exclude = raw.get("exclude").and_then(Value::as_i64);
            db(core, responder, move |conn| {
                to_value(bookmarks::view::destinations(conn, exclude).map_err(bookmark_error)?)
            })
        }
        "bookmarks.add" => {
            #[derive(Deserialize)]
            struct Add {
                parent_id: i64,
                title: String,
                #[serde(default)]
                url: Option<String>,
            }
            let add: Add = parse!(raw);
            mutate_bookmarks(core, responder, move |conn| {
                let id = bookmarks::add(conn, add.parent_id, &add.title, add.url.as_deref(), None)
                    .map_err(bookmark_error)?;
                Ok(json!({ "id": id }))
            })
        }
        "bookmarks.update" => {
            #[derive(Deserialize)]
            struct Update {
                id: i64,
                #[serde(default)]
                title: Option<String>,
                #[serde(default)]
                url: Option<String>,
                #[serde(default)]
                parent_id: Option<i64>,
            }
            let update: Update = parse!(raw);
            // The new name and the new folder together, or neither.
            mutate_bookmarks(core, responder, move |conn| {
                bookmarks::edit(
                    conn,
                    update.id,
                    update.title.as_deref(),
                    update.url.as_deref(),
                    update.parent_id,
                )
                .map_err(bookmark_error)?;
                Ok(Value::Null)
            })
        }
        "bookmarks.remove" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            core.db_then(
                move |conn| Ok(bookmarks::remove_with_snapshot(conn, id.id)),
                move |app, result| match result {
                    Ok(Ok(snapshot)) => {
                        let title = snapshot
                            .entries
                            .first()
                            .map(|e| e.title.clone())
                            .unwrap_or_default();
                        let is_folder = snapshot.entries.first().is_some_and(|e| e.is_folder);
                        let undo_id = app.core.push_bookmark_undo(snapshot);
                        app.core.queue(AppAction::BookmarksChanged);
                        responder.send(Ok(json!({
                            "undo_id": undo_id,
                            "title": title,
                            "is_folder": is_folder,
                        })));
                    }
                    Ok(Err(err)) => responder.send(Err(bookmark_error(err))),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "bookmarks.restore" => {
            #[derive(Deserialize)]
            struct Undo {
                undo_id: u64,
            }
            let undo: Undo = parse!(raw);
            let Some(snapshot) = core.take_bookmark_undo(undo.undo_id) else {
                return Some(Err(CmdError::not_found("nothing to restore")));
            };
            let fallback = snapshot.clone();
            core.db_then(
                move |conn| Ok(bookmarks::restore_snapshot(conn, &snapshot)),
                move |app, result| match result {
                    Ok(Ok(id)) => {
                        app.core.queue(AppAction::BookmarksChanged);
                        responder.send(Ok(json!({ "id": id })));
                    }
                    Ok(Err(err)) => {
                        app.core.bookmark_undo.push((undo.undo_id, fallback));
                        responder.send(Err(bookmark_error(err)));
                    }
                    Err(err) => {
                        app.core.bookmark_undo.push((undo.undo_id, fallback));
                        responder.send(Err(err.into()));
                    }
                },
            );
            None
        }
        "bookmarks.remove_many" => {
            #[derive(Deserialize)]
            struct Ids {
                ids: Vec<i64>,
            }
            let ids: Ids = parse!(raw);
            if ids.ids.len() > 2_000 {
                return Some(Err(CmdError::invalid("too many bookmark ids")));
            }
            mutate_bookmarks(core, responder, move |conn| {
                let removed = bookmarks::remove_many(conn, &ids.ids).map_err(bookmark_error)?;
                Ok(json!({ "removed": removed }))
            })
        }
        "bookmarks.sort" => {
            #[derive(Deserialize)]
            struct Sort {
                id: i64,
                order: bookmarks::SortOrder,
            }
            let sort: Sort = parse!(raw);
            mutate_bookmarks(core, responder, move |conn| {
                let changed =
                    bookmarks::sort_folder(conn, sort.id, sort.order).map_err(bookmark_error)?;
                Ok(json!({ "changed": changed }))
            })
        }
        "bookmarks.duplicates" => {
            #[derive(Deserialize, Default)]
            struct Opts {
                #[serde(default)]
                keep_bar: bool,
            }
            let opts: Opts = parse!(raw);
            db(core, responder, move |conn| {
                let groups =
                    bookmarks::find_duplicates(conn, opts.keep_bar).map_err(bookmark_error)?;
                let extra: usize = groups.iter().map(|g| g.items.len().saturating_sub(1)).sum();
                Ok(json!({ "groups": groups, "extra": extra }))
            })
        }
        "bookmarks.move" => {
            #[derive(Deserialize)]
            struct Move {
                id: i64,
                parent_id: i64,
                #[serde(default)]
                position: Option<i64>,
            }
            let mv: Move = parse!(raw);
            mutate_bookmarks(core, responder, move |conn| {
                bookmarks::move_to(conn, mv.id, mv.parent_id, mv.position)
                    .map_err(bookmark_error)?;
                Ok(Value::Null)
            })
        }
        "bookmarks.import" => {
            #[derive(Deserialize)]
            struct Import {
                html: String,
            }
            let import: Import = parse!(raw);
            // (No size check here: a message the bridge accepted is at most
            // `MAX_MESSAGE_BYTES` long, and the page reports larger files
            // itself before sending them.)
            mutate_bookmarks(core, responder, move |conn| {
                // All or nothing: a broken file must not leave half an import.
                let tx = conn.transaction().map_err(crate::storage::Error::from)?;
                let stats = bookmarks::import_html(&tx, &import.html, bookmarks::OTHER_ID)
                    .map_err(bookmark_error)?;
                tx.commit().map_err(crate::storage::Error::from)?;
                to_value(stats)
            })
        }
        "bookmarks.export" => db(core, responder, |conn| {
            Ok(json!({ "html": bookmarks::export_html(conn).map_err(bookmark_error)? }))
        }),
        "bookmarks.search" => {
            #[derive(Deserialize)]
            struct Search {
                text: String,
                #[serde(default)]
                grouped: bool,
                mode: Option<String>,
                before: Option<(i64, i64)>,
            }
            let refs = raw.get("url_refs").and_then(Value::as_bool) == Some(true);
            let search: Search = parse!(raw);
            core.db_then(
                move |conn| {
                    Ok(match search.mode.as_deref() {
                        Some(mode) if search.grouped => bookmarks::view::SearchPage::window(
                            conn,
                            &search.text,
                            mode,
                            search.before,
                        )
                        .map(|(page, more)| (page, Some(more))),
                        _ => bookmarks::view::SearchPage::load(conn, &search.text)
                            .map(|page| (page, None)),
                    })
                },
                move |app, result| {
                    let reply = match result {
                        Ok(Ok((mut page, more))) => {
                            page.prefer_live_icons(|host| {
                                app.core.favicon_for_host(host).map(AsRef::as_ref)
                            });
                            if search.grouped {
                                to_value(page).map(|mut view| {
                                    if let Some(more) = more {
                                        view["more"] = more.into();
                                        compact_icons(&mut view);
                                        bookmarks::view::index_sites(&mut view);
                                        if refs {
                                            history::view::compact_urls(&mut view);
                                        }
                                    }
                                    view
                                })
                            } else {
                                to_value(page.legacy())
                            }
                        }
                        Ok(Err(err)) => Err(bookmark_error(err)),
                        Err(err) => Err(err.into()),
                    };
                    responder.send(reply);
                },
            );
            None
        }

        // ---- downloads ---------------------------------------------------
        "downloads.list" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct List {
                text: String,
                limit: u32,
                offset: u32,
                before: Option<(i64, i64)>,
                recent: bool,
                filter: Option<downloads::ListFilter>,
                known: Option<Vec<(i64, String)>>,
            }
            let list: List = parse!(raw);
            let limit = downloads_list_limit(list.limit);
            // A window lists the downloads of its own kind: what was
            // downloaded in a private window is not shown in an ordinary one.
            let private = win.private;
            if list.recent {
                let live: Vec<_> = core
                    .downloads_live
                    .iter()
                    .filter(|(_, row)| row.private == private)
                    .map(|(&id, _)| id)
                    .collect();
                return db(core, responder, move |conn| {
                    Ok(Value::Array(
                        downloads::recent(conn, private, &live)?
                            .iter()
                            .map(downloads::view::row)
                            .collect(),
                    ))
                });
            }
            db(core, responder, move |conn| {
                if let Some(filter) = list.filter {
                    let items = downloads::list_filtered(
                        conn,
                        &list.text,
                        limit,
                        list.offset,
                        private,
                        list.before,
                        &filter,
                    )?;
                    let days = history::day_boundaries(conn, items.iter().map(|d| d.started_at))?;
                    let has_finished = downloads::has_finished_for_mode(conn, private)?;
                    let mut reply = json!({"days":days,"queue":downloads::view::summary(&items),"has_finished":has_finished});
                    reply["items"] = Value::Array(match list.known {
                        Some(known) => downloads::page_delta(&items, &known),
                        None => items.iter().map(downloads::view::row).collect(),
                    });
                    return Ok(reply);
                }
                Ok(Value::Array(
                    downloads::list_before(
                        conn,
                        &list.text,
                        limit,
                        list.offset,
                        private,
                        list.before,
                    )?
                    .iter()
                    .map(downloads::view::row)
                    .collect(),
                ))
            })
        }
        "downloads.open" | "downloads.show" => {
            #[derive(Deserialize)]
            struct Open {
                id: i64,
                /// Set by the UI after the user confirmed opening a file type
                /// that can run code.
                #[serde(default)]
                confirmed: bool,
            }
            let open: Open = parse!(raw);
            let show = command == "downloads.show";
            let private = win.private;
            // Reading file metadata on a disconnected drive can block. Only
            // retrieve the database record here. The shell thread validates
            // it, checks the file and performs the requested operation.
            core.db.spawn(
                move |conn| downloads::get(conn, open.id),
                move |found| {
                    let download = match found {
                        Ok(item) => item,
                        Err(err) => return responder.send(Err(err.into())),
                    };
                    use crate::app::shell::platform;
                    platform::on_shell_thread(
                        move || {
                            let path =
                                match download_to_open(download, open.confirmed, show, private) {
                                    Ok(path) => path,
                                    Err(err) => return Ok(Err(err)),
                                };
                            Ok(shell_reply(
                                platform::open_download_now(&path, show),
                                "file_missing",
                            ))
                        },
                        move |result| {
                            responder
                                .send(result.unwrap_or_else(|err| Err(CmdError::internal(err))))
                        },
                    );
                },
            );
            None
        }
        "downloads.open_dir" => {
            // The shell's answer is the reply. The window waits neither for
            // it nor for a look at the folder: one on a drive that is gone
            // can keep whoever looks waiting for long.
            let dir = core.download_dir();
            crate::app::shell::platform::open_download_dir(&dir, move |opened| {
                responder.send(shell_reply(opened, "folder_missing"))
            });
            None
        }
        "downloads.cancel" | "downloads.pause" | "downloads.resume" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            if !live_in_mode(core.downloads_live.get(&id.id), win.private) {
                return Some(Err(CmdError::not_found("download not found")));
            }
            let action = match command {
                "downloads.pause" => crate::webview::host::DownloadAction::Pause,
                "downloads.resume" => crate::webview::host::DownloadAction::Resume,
                _ => crate::webview::host::DownloadAction::Cancel,
            };
            core.queue(AppAction::ControlDownload { row: id.id, action });
            done()
        }
        "downloads.retry" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            if live_in_mode(core.downloads_live.get(&id.id), win.private) {
                return Some(Err(CmdError::invalid("the download is still running")));
            }
            let window = win.id();
            let private = win.private;
            // The downloads page retries in its own tab: a response that is
            // downloaded leaves the page where it is (as any download does),
            // and one that turns out to be a page shows why the file is not
            // there any more. The download bubble has no tab of its own; it
            // opens the address in a new one. A download made in a tab bound
            // to a proxy is asked for again in a new tab of that context -
            // through that proxy, never by the default route - and one made
            // in a private window only from a private window.
            let tab = caller.tab;
            core.db_then(
                move |conn| Ok(download_retry_target(conn, id.id, private)),
                move |app, found| {
                    let (url, context) = match found {
                        Ok(Ok(found)) => found,
                        Ok(Err(err)) => return responder.send(Err(err)),
                        Err(err) => return responder.send(Err(err.into())),
                    };
                    let Some(win) = app.windows.get_mut(&window) else {
                        return responder.send(Ok(Value::Null));
                    };
                    let core = &mut app.core;
                    let own_tab = tab.filter(|tab| {
                        win.strip
                            .get(*tab)
                            .is_some_and(|tab| tab.context == context)
                    });
                    match own_tab {
                        Some(tab) => win.navigate_display(core, tab, &url, false, false),
                        None if context == crate::tabs::DEFAULT_CONTEXT => win.open_url(
                            core,
                            &url,
                            crate::browser::window::Disposition::Foreground,
                            None,
                        ),
                        None => {
                            win.open_tab(
                                core,
                                &url,
                                crate::tabs::InsertAt::AfterActive,
                                true,
                                None,
                                &context,
                            );
                        }
                    }
                    responder.send(Ok(Value::Null));
                },
            );
            None
        }
        "downloads.remove" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            if live_in_mode(core.downloads_live.get(&id.id), win.private) {
                return Some(Err(CmdError::invalid("the download is still running")));
            }
            let private = win.private;
            core.db_then(
                move |conn| Ok(remove_download(conn, id.id, private)),
                move |app, result| match result {
                    Ok(Ok(())) => {
                        app.core.queue(AppAction::DownloadsChanged { private });
                        responder.send(Ok(Value::Null));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "downloads.clear" => {
            #[derive(Deserialize, Default)]
            struct Clear {
                #[serde(default)]
                state: Option<String>,
                #[serde(default)]
                range: Option<String>,
            }
            let clear: Clear = parse!(raw);
            let private = win.private;
            let from_range = match clear.range.as_deref() {
                None | Some("") => None,
                Some("all") => Some(0),
                Some(name) => match range_start(name) {
                    Some(from) => Some(from),
                    None => return Some(Err(CmdError::invalid("unknown range"))),
                },
            };
            core.db_then(
                move |conn| {
                    if let Some(from) = from_range {
                        if from == 0 {
                            Ok(downloads::clear_by_state_for_mode(
                                conn,
                                private,
                                Some("all"),
                            ))
                        } else {
                            downloads::clear_range_for_mode(conn, private, from, i64::MAX).map(Ok)
                        }
                    } else {
                        Ok(downloads::clear_by_state_for_mode(
                            conn,
                            private,
                            clear.state.as_deref(),
                        ))
                    }
                },
                move |app, result| match result {
                    Ok(Ok(removed)) => {
                        if removed > 0 {
                            app.core.queue(AppAction::DownloadsChanged { private });
                        }
                        responder.send(Ok(json!({ "removed": removed })));
                    }
                    Ok(Err(msg)) => responder.send(Err(CmdError::invalid(msg))),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "downloads.retry_failed" => {
            let window = win.id();
            let private = win.private;
            core.db_then(
                move |conn| downloads::retryable_failed_targets(conn, private, 10),
                move |app, result| {
                    let targets = match result {
                        Ok(targets) => targets,
                        Err(err) => return responder.send(Err(err.into())),
                    };
                    let Some(win) = app.windows.get_mut(&window) else {
                        return responder.send(Ok(json!({ "count": 0 })));
                    };
                    let core = &mut app.core;
                    let count = targets.len();
                    for (url, context) in targets {
                        if context == crate::tabs::DEFAULT_CONTEXT {
                            win.open_url(
                                core,
                                &url,
                                crate::browser::window::Disposition::Background,
                                None,
                            );
                        } else {
                            win.open_tab(
                                core,
                                &url,
                                crate::tabs::InsertAt::AfterActive,
                                false,
                                None,
                                &context,
                            );
                        }
                    }
                    responder.send(Ok(json!({ "count": count })));
                },
            );
            None
        }
        _ => unknown(command),
    }
}

/// Runs a bookmark mutation, then refreshes bookmark state everywhere.
fn mutate_bookmarks<F>(core: &Core, responder: Responder, work: F) -> Handled
where
    F: FnOnce(&mut rusqlite::Connection) -> CmdResult + Send + 'static,
{
    core.db_then(
        move |conn| Ok(work(conn)),
        move |app, result| {
            let reply = match result {
                Ok(reply) => reply,
                Err(err) => Err(err.into()),
            };
            if reply.is_ok() {
                app.core.queue(AppAction::BookmarksChanged);
            }
            responder.send(reply);
        },
    );
    None
}

/// The file of a finished download, to be opened - when the open policy
/// lets it be - or, with `show_in_folder`, shown in its folder.
fn download_to_open(
    download: Option<downloads::Download>,
    confirmed: bool,
    show_in_folder: bool,
    private: bool,
) -> Result<std::path::PathBuf, CmdError> {
    let download = download.ok_or_else(|| CmdError::not_found("download not found"))?;
    if download.private != private {
        return Err(CmdError::not_found("download not found"));
    }
    let path = std::path::PathBuf::from(&download.path);
    let decision = downloads::open_decision(&download);
    if decision == OpenDecision::Refuse {
        return Err(CmdError::invalid("the download is not complete"));
    }
    if !path.is_absolute() || !path.is_file() {
        return Err(CmdError::new("file_missing", "the file is no longer there"));
    }
    if show_in_folder {
        return Ok(path);
    }
    if !confirmed && decision == OpenDecision::Confirm {
        return Err(CmdError::new(
            "confirm_required",
            "this file type can run programs; confirm before opening",
        ));
    }
    Ok(path)
}

/// Retrying is navigation, not a transfer yet: the server may return a login
/// page or the window may close. Keep the original record and its route.
/// The download handler records a new attempt only when a file is offered.
fn download_retry_target(
    conn: &rusqlite::Connection,
    id: i64,
    private: bool,
) -> Result<(String, String), CmdError> {
    let download = downloads::get(conn, id)?
        .filter(|item| item.private == private)
        .ok_or_else(|| CmdError::not_found("download not found"))?;
    if !downloads::retryable(&download) {
        return Err(CmdError::invalid("this download cannot be started again"));
    }
    Ok((download.url, download.context))
}

/// Removes a finished download only if it belongs to the caller's window mode.
fn remove_download(conn: &rusqlite::Connection, id: i64, private: bool) -> Result<(), CmdError> {
    let download =
        downloads::get(conn, id)?.ok_or_else(|| CmdError::not_found("download not found"))?;
    if download.private != private {
        return Err(CmdError::not_found("download not found"));
    }
    // The live handle can disappear before the final state reaches storage.
    if download.state.is_active() {
        return Err(CmdError::invalid("the download is still running"));
    }
    downloads::remove(conn, id)?;
    Ok(())
}

// A window may control transfers from other windows of its own mode.
// A foreign live row must be indistinguishable from a missing one.
fn live_in_mode(transfer: Option<&LiveDownload>, private: bool) -> bool {
    transfer.is_some_and(|item| item.private == private)
}

/// The reply to a request the shell answered. A file or folder that is not
/// there is said so with `missing` (the code the page has words for);
/// anything else that went wrong, as the shell put it.
fn shell_reply(opened: std::io::Result<()>, missing: &str) -> CmdResult {
    match opened {
        Ok(()) => Ok(Value::Null),
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {
            Err(CmdError::new(missing, err.to_string()))
        }
        Err(err) => Err(CmdError::internal(err)),
    }
}

/// Caps `downloads.list` page size to match `history.query`.
fn downloads_list_limit(requested: u32) -> u32 {
    if requested == 0 {
        200
    } else {
        requested.min(500)
    }
}

#[cfg(test)]
mod download_tests {
    use super::{
        download_retry_target, download_to_open, downloads_list_limit, remove_download, shell_reply,
    };
    use crate::{
        downloads::{self, DownloadState},
        storage::{open_memory_connection, PROFILE_SCHEMA},
    };

    #[test]
    fn download_controls_only_see_transfers_in_the_callers_mode() {
        for private in [false, true] {
            let item = super::LiveDownload {
                private,
                ..Default::default()
            };
            assert!(super::live_in_mode(Some(&item), private));
            assert!(!super::live_in_mode(Some(&item), !private));
            assert!(!super::live_in_mode(None, private));
        }
    }

    #[test]
    fn what_the_shell_says_reaches_the_page() {
        assert_eq!(
            shell_reply(Ok(()), "file_missing"),
            Ok(serde_json::Value::Null)
        );
        // Not there: in the page's words for a file, or for the folder.
        let gone = || std::io::Error::new(std::io::ErrorKind::NotFound, "ShellExecute (3)");
        assert_eq!(
            shell_reply(Err(gone()), "folder_missing").unwrap_err().code,
            "folder_missing"
        );
        assert_eq!(
            shell_reply(Err(gone()), "file_missing").unwrap_err().code,
            "file_missing"
        );
        // Anything else as a failure, with the shell's own account.
        let refused = shell_reply(
            Err(std::io::Error::other("ShellExecute failed (5)")),
            "file_missing",
        )
        .unwrap_err();
        assert_eq!(refused.code, "internal");
        assert!(refused.message.contains("(5)"));
    }

    #[test]
    fn a_download_is_handed_to_the_shell_only_as_the_open_policy_allows() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let record = |name: &str, state: DownloadState| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            let path = path.to_string_lossy().into_owned();
            let id =
                downloads::insert(&conn, "https://example.com/f", &path, "", 1, false).unwrap();
            downloads::finish(&conn, id, state, None, None).unwrap();
            id
        };
        let report = record("report.pdf", DownloadState::Completed);
        let setup = record("setup.exe", DownloadState::Completed);
        let broken = record("broken.zip", DownloadState::Interrupted);
        let code = |id, confirmed, show| {
            download_to_open(downloads::get(&conn, id).unwrap(), confirmed, show, false)
                .unwrap_err()
                .code
        };

        assert!(
            download_to_open(downloads::get(&conn, report).unwrap(), false, false, false)
                .unwrap()
                .ends_with("report.pdf")
        );
        // A program: only once the user said yes - but it may always be
        // shown in its folder.
        assert_eq!(code(setup, false, false), "confirm_required");
        assert!(
            download_to_open(downloads::get(&conn, setup).unwrap(), true, false, false)
                .unwrap()
                .ends_with("setup.exe")
        );
        assert!(
            download_to_open(downloads::get(&conn, setup).unwrap(), false, true, false).is_ok()
        );
        assert_eq!(code(broken, true, false), "invalid_argument");
        assert_eq!(code(broken, true, true), "invalid_argument");
        assert_eq!(code(9999, true, false), "not_found");
        // A file that is gone is said so before the shell is asked.
        std::fs::remove_file(dir.path().join("report.pdf")).unwrap();
        assert_eq!(code(report, false, false), "file_missing");
        assert_eq!(code(report, false, true), "file_missing");
        std::fs::create_dir(dir.path().join("report.pdf")).unwrap();
        assert_eq!(code(report, false, false), "file_missing");
        assert_eq!(code(report, false, true), "file_missing");
    }

    #[test]
    fn retry_keeps_the_interrupted_record_and_its_private_proxy_route() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let origin = downloads::Origin {
            private: true,
            context: "proxy-7".into(),
        };
        let url = "https://example.com/archive.zip";
        downloads::insert_with_id(&conn, 7, url, "archive.zip", "", 100, &origin).unwrap();
        assert_eq!(
            download_retry_target(&conn, 7, true).unwrap_err().code,
            "invalid_argument"
        );
        downloads::finish(&conn, 7, DownloadState::Interrupted, None, None).unwrap();
        assert_eq!(
            download_retry_target(&conn, 7, false).unwrap_err().code,
            "not_found"
        );
        assert_eq!(
            download_retry_target(&conn, 7, true).unwrap(),
            (url.into(), origin.context)
        );
        assert_eq!(
            downloads::get(&conn, 7).unwrap().unwrap().state,
            DownloadState::Interrupted
        );
    }

    #[test]
    fn private_downloads_are_isolated_across_open_show_remove_and_clear() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let record = |name: &str, state: DownloadState, private: bool| {
            let path = dir.path().join(name);
            std::fs::write(&path, b"x").unwrap();
            let path = path.to_string_lossy().into_owned();
            let id =
                downloads::insert(&conn, "https://example.com/f", &path, "", 1, private).unwrap();
            if state != DownloadState::InProgress {
                downloads::finish(&conn, id, state, None, None).unwrap();
            }
            id
        };

        let normal_done = record("normal.pdf", DownloadState::Completed, false);
        let private_done = record("private.pdf", DownloadState::Completed, true);
        let private_running = record("private-active.bin", DownloadState::InProgress, true);
        let paused = record("paused.bin", DownloadState::Paused, false);
        assert!(remove_download(&conn, private_running, true).is_err());
        assert!(remove_download(&conn, paused, false).is_err());
        assert!(downloads::get(&conn, paused).unwrap().is_some());

        // Cross-mode open, show-in-folder, and remove are all rejected as not_found.
        assert_eq!(
            download_to_open(
                downloads::get(&conn, private_done).unwrap(),
                false,
                false,
                false
            )
            .unwrap_err()
            .code,
            "not_found"
        );
        assert_eq!(
            download_to_open(
                downloads::get(&conn, private_done).unwrap(),
                false,
                true,
                false
            )
            .unwrap_err()
            .code,
            "not_found"
        );
        assert_eq!(
            download_to_open(
                downloads::get(&conn, normal_done).unwrap(),
                false,
                false,
                true
            )
            .unwrap_err()
            .code,
            "not_found"
        );
        assert_eq!(
            remove_download(&conn, private_done, false)
                .unwrap_err()
                .code,
            "not_found"
        );
        assert_eq!(
            remove_download(&conn, normal_done, true).unwrap_err().code,
            "not_found"
        );

        // Same-mode clear removes only finished rows of that mode.
        assert_eq!(downloads::clear_finished_for_mode(&conn, true).unwrap(), 1);
        assert!(downloads::get(&conn, private_done).unwrap().is_none());
        assert!(downloads::get(&conn, private_running).unwrap().is_some());
        assert!(downloads::get(&conn, normal_done).unwrap().is_some());

        // Same-mode remove deletes the matching download.
        assert!(remove_download(&conn, normal_done, false).is_ok());
        assert!(downloads::get(&conn, normal_done).unwrap().is_none());
    }

    #[test]
    fn downloads_list_limit_defaults_and_caps() {
        assert_eq!(downloads_list_limit(0), 200);
        assert_eq!(downloads_list_limit(101), 101);
        assert_eq!(downloads_list_limit(500), 500);
        assert_eq!(downloads_list_limit(u32::MAX), 500);
    }
}

#[cfg(test)]
mod settings_tests {
    use super::may_set_setting;
    use crate::{navigation::InternalPage, security::Principal};

    #[test]
    fn the_settings_page_may_set_anything() {
        let settings = Principal::Page(InternalPage::Settings);
        for key in ["homepage", "proxy_kill_switch", "webrtc_policy", "made_up"] {
            assert!(may_set_setting(settings, key), "{key}");
        }
    }

    #[test]
    fn the_proxy_page_may_set_only_its_own_proxy_prefixed_keys() {
        let proxy = Principal::Page(InternalPage::Proxy);
        for key in [
            "proxy_kill_switch",
            "proxy_rotation",
            "proxy_engine",
            "proxy_pac_url",
        ] {
            assert!(may_set_setting(proxy, key), "{key}");
        }
        // Not its own: the exact settings the hard rules protect, which
        // have nothing to do with the Proxy page's own job.
        for key in ["webrtc_policy", "tracking_prevention", "homepage"] {
            assert!(!may_set_setting(proxy, key), "{key}");
        }
    }

    #[test]
    fn the_privacy_page_may_set_only_its_own_named_keys() {
        let privacy = Principal::Page(InternalPage::Privacy);
        for key in [
            "adblock_enabled",
            "tracking_prevention",
            "webrtc_policy",
            "block_notification_requests",
        ] {
            assert!(may_set_setting(privacy, key), "{key}");
        }
        // Not its own: a proxy setting the hard rules protect, which has
        // nothing to do with the Privacy page's own job.
        for key in ["proxy_kill_switch", "proxy_mode", "homepage"] {
            assert!(!may_set_setting(privacy, key), "{key}");
        }
    }

    #[test]
    fn no_other_principal_may_set_any_setting_at_all() {
        for principal in [
            Principal::Chrome,
            Principal::Overlay,
            Principal::Page(InternalPage::NewTab),
            Principal::Page(InternalPage::About),
            Principal::Web,
        ] {
            for key in ["homepage", "proxy_kill_switch", "webrtc_policy"] {
                assert!(!may_set_setting(principal, key), "{principal:?} / {key}");
            }
        }
    }

    #[test]
    fn settings_batch_validates_all_deduplicates_and_rolls_back_atomically() {
        use super::{apply_settings_patch, compute_settings_reset, save_keys_atomic};
        use crate::{
            proxy::config::ProxyMode,
            settings::{Settings, Theme},
            storage::{open_memory_connection, PROFILE_SCHEMA},
        };
        use serde_json::json;

        let base = Settings::default();
        // Unchanged values produce no batch (zero DB write / event).
        assert!(apply_settings_patch(&base, [("theme", json!("system"))])
            .unwrap()
            .is_none());

        // An invalid key later in the batch rejects the whole patch.
        assert!(apply_settings_patch(
            &base,
            [("theme", json!("dark")), ("homepage", json!("ftp://bad"))]
        )
        .is_err());

        // Valid batch deduplicates repeated keys and tracks RESTART_KEYS.
        let batch = apply_settings_patch(
            &base,
            [
                ("theme", json!("dark")),
                ("theme", json!("light")),
                ("hardware_acceleration", json!(false)),
            ],
        )
        .unwrap()
        .unwrap();
        assert!(batch.noted_restart);
        assert_eq!(batch.changed_keys, vec!["theme", "hardware_acceleration"]);
        assert_eq!(batch.updated.theme, Theme::Light);

        // Savepoint rollback leaves existing rows untouched on trigger failure.
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        base.save_key(&conn, "theme").unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_hw_accel BEFORE INSERT ON settings
             WHEN NEW.key = 'hardware_acceleration'
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(
            save_keys_atomic(&conn, &batch.updated, &batch.changed_keys, "test_batch").is_err()
        );
        let reloaded = Settings::load(&conn).unwrap();
        assert_eq!(reloaded.theme, Theme::System);
        assert!(reloaded.hardware_acceleration);

        // Reset preserves newtab_note and proxy_* while reverting other keys.
        let customized = Settings {
            theme: Theme::Dark,
            newtab_note: "keep me".into(),
            proxy_mode: ProxyMode::Fixed,
            proxy_active_id: Some(42),
            hardware_acceleration: false,
            ..Settings::default()
        };
        let reset = compute_settings_reset(&customized).unwrap();
        assert!(reset.noted_restart);
        assert_eq!(reset.updated.theme, Theme::System);
        assert_eq!(reset.updated.newtab_note, "keep me");
        assert_eq!(reset.updated.proxy_mode, ProxyMode::Fixed);
        assert_eq!(reset.updated.proxy_active_id, Some(42));
        assert!(reset.updated.hardware_acceleration);
        assert!(!reset.changed_keys.iter().any(|k| k == "newtab_note"));
        assert!(!reset.changed_keys.iter().any(|k| k.starts_with("proxy_")));
        assert!(compute_settings_reset(&reset.updated).is_none());
    }
}

#[cfg(test)]
mod bookmark_tests {
    use super::{collect_bookmark_tree_hosts, MissingFavicons};
    use crate::{
        bookmarks,
        storage::{open_memory_connection, PROFILE_SCHEMA},
    };

    #[test]
    fn missing_favicons_deduplicates_by_host_and_ignores_empty_host() {
        let mut missing = MissingFavicons::default();
        missing.push("", "velocity://settings");
        missing.push("example.com", "https://example.com/a");
        missing.push("example.com", "https://example.com/b");
        missing.push("rust-lang.org", "https://rust-lang.org/");
        assert_eq!(
            missing.urls,
            vec![
                "https://example.com/a".to_string(),
                "https://rust-lang.org/".to_string(),
            ]
        );
    }

    #[test]
    fn collect_bookmark_tree_hosts_deduplicates_nested_nodes() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let folder = bookmarks::add(&conn, bookmarks::BAR_ID, "Dev", None, None).unwrap();
        bookmarks::add(
            &conn,
            bookmarks::BAR_ID,
            "A",
            Some("https://example.com/1"),
            None,
        )
        .unwrap();
        bookmarks::add(&conn, folder, "B", Some("https://example.com/2"), None).unwrap();
        bookmarks::add(&conn, folder, "C", Some("https://docs.rs/tokio"), None).unwrap();
        let tree = bookmarks::tree(&conn).unwrap();
        let mut hosts = Vec::new();
        collect_bookmark_tree_hosts(&tree, &mut hosts);
        hosts.sort();
        assert_eq!(
            hosts,
            vec!["docs.rs".to_string(), "example.com".to_string()]
        );
    }

    #[test]
    fn merge_live_favicons_overrides_stale_icons_without_replacing_identical_entries() {
        let mut icons = std::collections::HashMap::new();
        icons.insert("same.example".to_string(), "data:same".to_string());
        icons.insert("stale.example".to_string(), "data:old".to_string());

        super::merge_live_favicons(
            vec![
                "same.example".into(),
                "stale.example".into(),
                "fresh.example".into(),
                "missing.example".into(),
            ],
            &mut icons,
            |host| match host {
                "same.example" => Some("data:same"),
                "stale.example" => Some("data:new"),
                "fresh.example" => Some("data:fresh"),
                _ => None,
            },
        );
        assert_eq!(
            icons.get("same.example").map(String::as_str),
            Some("data:same")
        );
        assert_eq!(
            icons.get("stale.example").map(String::as_str),
            Some("data:new")
        );
        assert_eq!(
            icons.get("fresh.example").map(String::as_str),
            Some("data:fresh")
        );
        assert!(!icons.contains_key("missing.example"));
    }

    #[test]
    fn unique_non_empty_hosts_deduplicates_preserving_first_seen_order() {
        let hosts = super::unique_non_empty_hosts([
            "",
            "example.com",
            "docs.rs",
            "example.com",
            "",
            "rust-lang.org",
            "docs.rs",
        ]);
        assert_eq!(hosts, vec!["example.com", "docs.rs", "rust-lang.org"]);
    }

    #[test]
    fn row_icons_and_newtab_reply_group_shared_hosts_and_preserve_legacy_shape() {
        let sites = vec![
            crate::history::NewTabSite {
                id: 1,
                title: "A1".into(),
                url: "https://a.example/1".into(),
                host: "a.example".into(),
                position: 0,
            },
            crate::history::NewTabSite {
                id: 2,
                title: "A2".into(),
                url: "https://a.example/2".into(),
                host: "a.example".into(),
                position: 1,
            },
            crate::history::NewTabSite {
                id: 3,
                title: "NoIcon".into(),
                url: "https://none.example/".into(),
                host: "none.example".into(),
                position: 2,
            },
        ];
        let lookup = |site: &crate::history::NewTabSite| {
            (site.host == "a.example").then_some("data:image/png;base64,SHARED")
        };

        let grouped = super::newtab_reply(sites.clone(), true, lookup);
        assert_eq!(grouped["icons"].as_object().unwrap().len(), 1);
        assert_eq!(
            grouped["icons"]["a.example"],
            "data:image/png;base64,SHARED"
        );
        assert!(grouped["items"][0].get("favicon").is_none());
        assert_eq!(grouped["items"][0]["host"], "a.example");
        assert_eq!(grouped["items"][2]["host"], "none.example");

        let legacy = super::newtab_reply(sites, false, lookup);
        let rows = legacy.as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0]["favicon"], "data:image/png;base64,SHARED");
        assert_eq!(rows[1]["favicon"], "data:image/png;base64,SHARED");
        assert!(rows[2]["favicon"].is_null());
    }
}

#[cfg(test)]
#[test]
fn shortcuts_group_icons_only_when_requested() {
    let sites: Vec<_> = (0..100)
        .map(|id| history::NewTabSite {
            id,
            title: id.to_string(),
            url: format!("https://example.org/{id}"),
            host: "example.org".into(),
            position: id,
        })
        .collect();
    let icon = "data:image/png;base64,AAAA";
    let legacy = newtab_reply(sites.clone(), false, |_| Some(icon));
    let grouped = newtab_reply(sites.clone(), true, |_| Some(icon));
    assert_eq!(legacy.to_string().matches(icon).count(), 100);
    assert_eq!(grouped.to_string().matches(icon).count(), 1);
    assert_eq!(grouped["icons"]["example.org"], icon);
    assert_eq!(grouped["items"].as_array().unwrap().len(), 100);
    assert!(grouped["items"][0].get("favicon").is_none());
    assert_eq!(newtab_reply(sites, true, |_| None)["icons"], json!({}));
}

#[cfg(test)]
#[test]
fn nested_bookmarks_share_one_dictionary_and_keep_legacy_shape() {
    for grouped in [false, true] {
        let mut tree =
            json!([{"url":"https://example.org/a"},{"children":[{"url":"https://example.org/b"}]}]);
        let mut output = RowIcons::new(grouped);
        attach_bookmark_tree_favicons(&mut tree, &|_| Some("data:icon"), &mut None, &mut output);
        let reply = output.finish(tree);
        if grouped {
            assert_eq!(reply["items"][1]["children"][0]["host"], "example.org");
            assert_eq!(reply["icons"]["example.org"], "data:icon");
            assert_eq!(reply.to_string().matches("data:icon").count(), 1);
        } else {
            assert_eq!(reply[1]["children"][0]["favicon"], "data:icon");
            assert!(reply[0].get("host").is_none());
        }
    }
}

#[cfg(test)]
#[test]
fn history_reply_groups_aliases_compact_and_skips_empty_icons() {
    let rows = vec![
        history_row(history::Visit {
            visit_id: 1,
            url_id: 10,
            url: "https://a.example/1".into(),
            title: "A1".into(),
            host: "a.example".into(),
            visit_time: 1000,
        }),
        history_row(history::Visit {
            visit_id: 2,
            url_id: 11,
            url: "https://www.a.example/2".into(),
            title: "A2".into(),
            host: "www.a.example".into(),
            visit_time: 900,
        }),
        history_row(history::Visit {
            visit_id: 3,
            url_id: 12,
            url: "https://empty.example/".into(),
            title: "Empty".into(),
            host: "empty.example".into(),
            visit_time: 800,
        }),
    ];
    let lookup = |host: &str| match host {
        "a.example" | "www.a.example" => Some("data:image/png;base64,SHARED"),
        "empty.example" => Some(""),
        _ => None,
    };

    let legacy = history_reply_with(rows.clone(), false, false, Vec::new(), lookup);
    assert_eq!(legacy[0]["favicon"], "data:image/png;base64,SHARED");
    assert!(legacy[2]["favicon"].is_null());

    let grouped = history_reply_with(rows.clone(), true, false, Vec::new(), lookup);
    assert_eq!(grouped["icons"].as_object().unwrap().len(), 2);
    assert!(grouped.get("aliases").is_none());
    assert!(grouped.get("days").is_none());

    let compact = history_reply_with(rows, true, true, vec![(0, "2026-12-29".into())], lookup);
    assert_eq!(compact["icons"].as_object().unwrap().len(), 1);
    assert_eq!(
        compact["icons"]["a.example"],
        "data:image/png;base64,SHARED"
    );
    assert_eq!(compact["aliases"]["www.a.example"], "a.example");
    assert!(compact["icons"].get("empty.example").is_none());
    assert!(compact["aliases"].get("empty.example").is_none());
    assert_eq!(compact["days"], json!([[0, "2026-12-29"]]));
}

#[cfg(test)]
#[test]
fn compact_icons_dedups_shared_data_and_drops_empty_entries() {
    let mut empty_reply = json!({ "icons": {} });
    compact_icons(&mut empty_reply);
    assert!(empty_reply.get("aliases").is_none());

    let mut reply = json!({
        "icons": {
            "a.example": "data:shared",
            "b.example": "data:shared",
            "c.example": "",
            "d.example": ""
        }
    });
    compact_icons(&mut reply);
    assert_eq!(reply["icons"], json!({ "a.example": "data:shared" }));
    assert_eq!(reply["aliases"], json!({ "b.example": "a.example" }));
}

#[cfg(test)]
#[test]
fn bookmark_anchor_cursor_returns_position_or_none_for_missing_or_moved_id() {
    let conn = crate::storage::open_memory_connection(&crate::storage::PROFILE_SCHEMA).unwrap();
    let other = bookmarks::add(&conn, bookmarks::BAR_ID, "Other", None, None).unwrap();
    let id_a = bookmarks::add(
        &conn,
        bookmarks::BAR_ID,
        "A",
        Some("https://a.example/"),
        None,
    )
    .unwrap();
    let id_b = bookmarks::add(&conn, other, "B", Some("https://b.example/"), None).unwrap();

    let (pos_a, got_id) = bookmark_anchor_cursor(&conn, bookmarks::BAR_ID, id_a)
        .unwrap()
        .unwrap();
    assert_eq!(got_id, id_a);
    assert!(pos_a >= 0);
    // Moved/wrong folder or deleted anchor returns None (triggers stale reload).
    assert_eq!(
        bookmark_anchor_cursor(&conn, bookmarks::BAR_ID, id_b).unwrap(),
        None
    );
    assert_eq!(
        bookmark_anchor_cursor(&conn, bookmarks::BAR_ID, 999_999).unwrap(),
        None
    );
}
