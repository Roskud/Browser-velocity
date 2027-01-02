//! IPC commands of the Proxy Manager.
//!
//! Who may call what is decided by the capability table before any of this
//! runs: everything here is reachable only from the Proxy Manager page, with
//! a few read-only or switching commands also open to the proxy popup.
//!
//! Passwords travel in one direction only: from the page (typed by the user)
//! to the vault. No command returns one - not even to the Proxy Manager
//! page. An export with passwords is written to a file by the browser
//! itself, after the user confirmed it in the browser's own notice bar; the
//! page that asked learns only that it happened.

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::{json, Value};

use super::keys;
use super::{
    import::{self, ExportEntry, ExportFormat, ImportOptions, ImportReport, ListFormat},
    model::{ProxyInput, ProxyKind},
    pac, portable, rules, service, store,
    upstream::{Credentials, Upstream},
    vless::subscription,
};
use crate::{
    app::shell::{state::Responder, Core, UserEvent},
    browser::{
        handlers::{set_setting, Caller, Handled},
        window::BrowserWindow,
    },
    security::{Secret, SecretVault},
    ui::ipc::{args, CmdError, CmdResult},
};

/// The site of the page in the active tab, how the rules treat it, and
/// whether they apply at all in the current mode.
fn site_of_active_tab(win: &BrowserWindow, core: &Core) -> Value {
    let Some(tab) = win.strip.active() else {
        return Value::Null;
    };
    if !crate::navigation::is_web_url(&tab.url) {
        return Value::Null;
    }
    let host = rules::normalize_destination(&crate::navigation::host_of(&tab.url));
    if host.is_empty() {
        return Value::Null;
    }
    let site = rules::quick_rule_site(&host).to_string();
    let rules_apply = matches!(
        core.settings.proxy_mode,
        crate::proxy::config::ProxyMode::Direct
            | crate::proxy::config::ProxyMode::Fixed
            | crate::proxy::config::ProxyMode::Rotation
    );
    let bound = tab.proxy_id().is_some();
    let rule = if rules_apply && !bound {
        let stored = core.proxy.rules();
        let compiled = rules::compile(stored);
        rules::first_match(&compiled, &host).map(|matched| {
            let own = stored
                .iter()
                .find(|rule| rule.id == matched.id)
                .is_some_and(|rule| rules::rule_patterns(&rule.pattern).any(|p| p == site));
            json!({
                "id": matched.id,
                "action": matched.action.as_str(),
                "proxy_id": matched.proxy_id,
                "proxy_pool": matched.proxy_pool,
                "pattern": matched.pattern.canonical(),
                // The rule names this very site, so it can be taken out of it.
                "own": own,
            })
        })
    } else {
        None
    };
    json!({
        "host": host,
        "site": site,
        "rule": rule,
        // A tab bound to a proxy, the system proxy and PAC ignore the rules.
        "bound": bound,
        "rules_apply": rules_apply,
    })
}

fn bounded_error_text(message: impl std::fmt::Display) -> String {
    const MAX_ERROR_CHARS: usize = 256;
    let text = message.to_string();
    match text.char_indices().nth(MAX_ERROR_CHARS) {
        Some((idx, _)) => text[..idx].to_string(),
        None => text,
    }
}

fn invalid(code: &str, message: impl std::fmt::Display) -> CmdError {
    CmdError::new(code, bounded_error_text(message))
}

/// What `proxy.explain` is asked about, out of a pasted URL as well as a
/// bare host. A bare host passes through as typed, case included:
/// `ProxyService::explain` normalizes (and lower-cases) whatever comes out
/// of this before matching or showing it, so there is no need to repeat
/// that here.
fn explain_host(raw: &str) -> String {
    let raw = raw.trim();
    match url::Url::parse(raw) {
        Ok(url) => url.host_str().unwrap_or("").to_string(),
        Err(_) => raw.to_string(),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ArchiveRequest {
    ids: Vec<i64>,
    subscriptions: Vec<portable::Selection>,
    #[serde(deserialize_with = "Option::deserialize")]
    password: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RestoreRequest {
    text: String,
    #[serde(deserialize_with = "Option::deserialize")]
    password: Option<String>,
    #[serde(default)]
    local_device: bool,
}

pub enum PendingExport {
    List {
        ids: Vec<i64>,
        format: ExportFormat,
    },
    Transfer {
        ids: Vec<i64>,
        links: Vec<portable::Selection>,
        password: Option<Secret>,
        folder: std::path::PathBuf,
    },
}

// Keep both disk I/O and password derivation off the UI and SQLite
// threads. Bound CPU work across all proxy manager windows.
fn transfer_worker(work: impl FnOnce() + Send + 'static) -> bool {
    use std::sync::atomic::{AtomicBool, Ordering};
    static BUSY: AtomicBool = AtomicBool::new(false);
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            BUSY.store(false, Ordering::Release);
        }
    }
    if BUSY.swap(true, Ordering::AcqRel) {
        return false;
    }
    let guard = Guard;
    std::thread::Builder::new()
        .name("proxy-transfer".into())
        .spawn(move || {
            let _guard = guard;
            work();
        })
        .is_ok()
}

pub fn save_archive(
    core: &Core,
    win: &BrowserWindow,
    ids: Vec<i64>,
    links: Vec<portable::Selection>,
    password: Option<Secret>,
    folder: std::path::PathBuf,
) {
    let events = core.events.clone();
    let window = win.id();
    let db = core.db.clone();
    let vault = core.vault.clone();
    if !transfer_worker(move || {
        let saved = db
            .call(move |conn| portable::collect(conn, vault.as_ref(), &ids, &links))
            .and_then(|a| a.encode(password.as_ref()))
            .and_then(|text| portable::save(&folder, &text).map_err(Into::into));
        let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
            if let Some(win) = app.windows.get(&window) {
                match saved {
                    Ok(path) => win.toast(
                        "ok",
                        "toast.archive_saved",
                        json!({"file":path.file_name().map(|n|n.to_string_lossy())}),
                    ),
                    Err(_) => win.toast("danger", "toast.export_failed", json!({})),
                }
            }
        })));
    }) {
        win.toast("danger", "pm.archive.busy", json!({}));
    }
}

fn restore_archive(core: &Core, responder: Responder, request: RestoreRequest) -> Handled {
    let events = core.events.clone();
    let password = request.password.map(Secret::new);
    if request.text.len() > portable::MAX_FILE
        || password
            .as_ref()
            .is_some_and(|p| !portable::valid_password(p.expose()))
    {
        return Some(Err(invalid("archive_invalid", "invalid proxy file")));
    }
    if !transfer_worker(move || {
        let Ok(archive) = portable::Archive::decode(&request.text, password.as_ref()) else {
            responder.send(Err(invalid("archive_invalid", "cannot open proxy file")));
            return;
        };
        let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
            let _ = mutate(&app.core, responder, move |conn, vault| {
                let report = archive
                    .restore(conn, vault, request.local_device)
                    .map_err(|_| invalid("archive_restore", "cannot restore proxy settings"))?;
                Ok(json!(report))
            });
        })));
    }) {
        return Some(Err(invalid("archive_busy", "transfer busy")));
    }
    None
}

/// Renders the proxy list. Returns the text, the number of entries and the
/// file extension that suits the format.
fn export_text(
    core: &Core,
    ids: &[i64],
    format: ExportFormat,
    include_passwords: bool,
) -> (String, usize, &'static str) {
    // A VPN key is not a line of any of these formats: it is left out.
    let selected: Option<std::collections::HashSet<i64>> =
        (!ids.is_empty()).then(|| ids.iter().copied().collect());
    let upstreams: Vec<_> = core
        .proxy
        .profiles()
        .iter()
        .filter(|p| selected.as_ref().is_none_or(|set| set.contains(&p.id)))
        .filter(|p| p.kind.has_form())
        .map(|p| (p, core.proxy.upstream(p.id)))
        .collect();
    let entries: Vec<ExportEntry<'_>> = upstreams
        .iter()
        .map(|(profile, upstream)| ExportEntry {
            name: &profile.name,
            kind: profile.kind,
            host: &profile.host,
            port: profile.port,
            username: &profile.username,
            password: include_passwords
                .then(|| {
                    upstream
                        .as_ref()
                        .and_then(|u| u.credentials.as_ref())
                        .map(|c| &c.password)
                })
                .flatten()
                .filter(|password| !password.is_empty()),
            group: &profile.group,
            favorite: profile.favorite,
        })
        .collect();
    (
        import::export_list(&entries, format),
        entries.len(),
        if format == ExportFormat::Json {
            "json"
        } else {
            "txt"
        },
    )
}

/// Writes the export the user confirmed - passwords included - to a new file
/// in the download folder. Returns the file's path and the number of
/// entries. The text never leaves the browser's own code.
pub fn write_confirmed_export(
    core: &Core,
    ids: &[i64],
    format: ExportFormat,
) -> std::io::Result<(std::path::PathBuf, usize)> {
    let (mut text, count, extension) = export_text(core, ids, format, true);
    let folder = core.download_dir();
    std::fs::create_dir_all(&folder)?;
    let stamp = crate::storage::now_ms() / 1000;
    let mut result = Err(std::io::Error::other("no free file name"));
    for attempt in 0..20 {
        let name = if attempt == 0 {
            format!("velocity-proxies-{stamp}.{extension}")
        } else {
            format!("velocity-proxies-{stamp}-{attempt}.{extension}")
        };
        let path = folder.join(name);
        // Never over an existing file.
        match std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)
        {
            Ok(mut file) => {
                use std::io::Write;
                result = file.write_all(text.as_bytes()).map(|()| (path, count));
                break;
            }
            Err(err) if err.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(err) => {
                result = Err(err);
                break;
            }
        }
    }
    zeroize::Zeroize::zeroize(&mut text);
    if result.is_ok() {
        tracing::info!(count, "proxy list exported with passwords");
    }
    result
}

/// Runs a change on the database worker, re-reads the proxy configuration in
/// the same job and applies it on the UI thread before answering.
fn mutate<F>(core: &Core, responder: Responder, work: F) -> Handled
where
    F: FnOnce(&mut Connection, &dyn SecretVault) -> CmdResult + Send + 'static,
{
    let vault = core.vault.clone();
    core.db_then(
        move |conn| {
            let reply = work(conn, vault.as_ref());
            let data = service::load(conn, vault.as_ref())?;
            Ok((reply, data))
        },
        move |app, result| match result {
            Ok((reply, data)) => {
                app.core.proxy.set_data(data, &app.core.settings);
                app.proxy_configuration_changed();
                responder.send(reply);
            }
            Err(err) => responder.send(Err(err.into())),
        },
    );
    None
}

#[derive(Deserialize)]
struct Ids {
    #[serde(default)]
    ids: Vec<i64>,
}

#[derive(Deserialize)]
struct KeysArgs {
    /// VPN keys as pasted, or as a subscription address returned them.
    text: String,
    /// The user agreed to keys that switch off certificate verification.
    #[serde(default)]
    allow_insecure: bool,
    #[serde(default)]
    group: String,
    /// Where the keys came from, when it was a subscription: it is kept, to
    /// bring the keys up to date by itself.
    #[serde(default)]
    subscription: Option<SubscriptionArgs>,
}

/// A subscription as the key dialog fetched it.
#[derive(Deserialize)]
struct SubscriptionArgs {
    url: String,
    #[serde(default)]
    device: bool,
    #[serde(default)]
    trusted: Option<String>,
    /// What the panel said about it with the list.
    #[serde(default)]
    meta: Option<SubscriptionMetaArgs>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct SubscriptionMetaArgs {
    title: Option<String>,
    upload: Option<u64>,
    download: Option<u64>,
    total: Option<u64>,
    expire: Option<u64>,
    update_hours: Option<u32>,
}

/// What a text of VPN keys holds, for the page to show before anything is
/// stored. Nothing secret is in it: neither user ids nor keys.
fn keys_preview(text: &str, allow_insecure: bool) -> Value {
    let read = keys::read_limited(text, allow_insecure);
    let subscription = keys::subscription_address(text);
    let list: Vec<Value> = read
        .keys
        .iter()
        .take(100)
        .map(|key| match &key.outcome {
            Ok(server) => json!({
                "line": key.line,
                "ok": true,
                "kind": server.kind().as_str(),
                "name": server.name(),
                "host": server.host(),
                "port": server.port(),
                "summary": server.summary(),
                "notes": server.notes(),
            }),
            Err(err) => json!({
                "line": key.line,
                "ok": false,
                "code": err.code(),
                "subject": err.subject(),
                "message": err.to_string(),
            }),
        })
        .collect();
    let (mut usable, mut needs_consent) = (0usize, 0usize);
    for key in &read.keys {
        match &key.outcome {
            Ok(_) => usable += 1,
            Err(err) if err.code() == "insecure_needs_consent" => needs_consent += 1,
            Err(_) => {}
        }
    }
    json!({
        "subscription": subscription.is_some(),
        "device_eligible": subscription.is_some_and(|url| url.scheme() == "https"),
        "total": read.keys.len(),
        "usable": usable,
        "truncated": read.truncated,
        "limit": keys::MAX_KEYS,
        "needs_consent": needs_consent,
        "keys": list,
    })
}

#[derive(Deserialize)]
struct ImportArgs {
    text: String,
    /// One of the list formats, or `json` for a Velocity export.
    format: String,
    #[serde(default)]
    kind: ProxyKind,
    #[serde(default)]
    group: String,
}

/// Parses an import request. The format is always the one the user chose.
fn parse_import(request: &ImportArgs) -> Result<ImportReport, CmdError> {
    if request.text.len() > 4 * 1024 * 1024 {
        return Err(invalid("too_large", "the list is too large"));
    }
    if request.format == "json" {
        return import::parse_json(&request.text, &request.group)
            .map_err(|err| invalid("bad_file", err));
    }
    let format: ListFormat = serde_json::from_value(Value::String(request.format.clone()))
        .map_err(|_| invalid("bad_format", "unknown list format"))?;
    Ok(import::parse_list(
        &request.text,
        &ImportOptions {
            format,
            kind: request.kind,
            group: request.group.clone(),
        },
    ))
}

fn import_summary(report: &ImportReport) -> Value {
    json!({
        "accepted": report.accepted.len(),
        "duplicates": report.duplicates,
        "truncated": report.truncated,
        "rejected_count": report.rejected.len(),
        // Enough to show what is wrong without flooding the page.
        "rejected": report.rejected.iter().take(50).collect::<Vec<_>>(),
        "sample": report
            .accepted
            .iter()
            .take(5)
            .map(|draft| json!({
                "kind": draft.kind,
                "host": draft.host,
                "port": draft.port,
                "username": draft.username,
                "has_password": matches!(draft.password, super::model::PasswordChange::Set(_)),
            }))
            .collect::<Vec<_>>(),
    })
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    _caller: &Caller,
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
    match command {
        "proxy.parse_line" => {
            #[derive(Deserialize)]
            struct Line {
                text: String,
            }
            let line = parse!(Line);
            Some(Ok(
                json!({ "proxy": import::parse_single_line(&line.text) }),
            ))
        }
        "proxy.presets" => Some(Ok(super::presets::catalog_payload())),
        "proxy.group_status" => {
            #[derive(Deserialize)]
            struct Changed {
                revision: u64,
                ids: Vec<i64>,
            }
            let changed = parse!(Changed);
            Some(Ok(core.proxy.group_updates(changed.revision, &changed.ids)))
        }
        "proxy.filter" => {
            #[derive(Deserialize)]
            struct Filter {
                offset: Option<usize>,
                limit: Option<usize>,
                revision: u64,
                text: String,
                group: String,
                favorites: bool,
            }
            let filter = parse!(Filter);
            if filter.revision != core.proxy.manager_revision() {
                return Some(Ok(json!({"stale":true})));
            }
            let ids = core
                .proxy
                .matching_ids(&filter.text, &filter.group, filter.favorites);
            if filter.offset.is_none() && filter.limit.is_none() {
                return Some(Ok(json!({"ids":ids})));
            }
            let start = filter.offset.unwrap_or_default().min(ids.len());
            let limit = filter.limit.map_or(ids.len(), |n| n.clamp(1, 500));
            let end = start.saturating_add(limit).min(ids.len());
            Some(Ok(
                json!({"ids":&ids[start..end],"offset":start,"limit":limit,"total":ids.len(),"revision":filter.revision}),
            ))
        }
        "proxy.state" => {
            if raw.get("quick").and_then(Value::as_bool) == Some(true) {
                return Some(Ok(core.proxy.quick_state(
                    &core.settings,
                    site_of_active_tab(win, core),
                    core.proxy_summary(win.strip.active()),
                )));
            }
            let mut state = if raw.get("indexed").and_then(Value::as_bool) == Some(true) {
                core.proxy.manager_state(&core.settings, true)
            } else {
                core.proxy.state(&core.settings)
            };
            if let Some(object) = state.as_object_mut() {
                if raw.get("editor").and_then(Value::as_bool) == Some(true) {
                    object.insert("editor".into(), super::model::editor_options());
                }
                object.insert("restart_pending".into(), core.restart_wanted().into());
                // The route of the page in the active tab, which a site
                // rule may have chosen: the route popup says so.
                object.insert("page".into(), core.proxy_summary(win.strip.active()));
                // The site in the active tab and the rule it has, for the
                // route popup to send it through a proxy in one click.
                object.insert("site".into(), site_of_active_tab(win, core));
                object.insert(
                    "vault".into(),
                    json!({
                        "description": core.vault.description(),
                        "persistent": core.vault.is_persistent(),
                    }),
                );
            }
            if raw.get("wire").and_then(Value::as_u64) == Some(1)
                && state.get("filter_rev").is_some()
            {
                state = core
                    .proxy
                    .manager_delta(state, raw.get("base").and_then(Value::as_u64));
            }
            Some(Ok(state))
        }

        // ---- proxies -----------------------------------------------------
        "proxy.add" | "proxy.update" => {
            #[derive(Deserialize)]
            struct Save {
                #[serde(default)]
                id: Option<i64>,
                proxy: ProxyInput,
            }
            let save = parse!(Save);
            let update = command == "proxy.update";
            let id = match (update, save.id) {
                (true, Some(id)) => Some(id),
                (true, None) => return Some(Err(CmdError::invalid("missing id"))),
                (false, _) => None,
            };
            let mut input = save.proxy;
            if !update && input.password.is_none() {
                // A new proxy has no stored password to keep.
                input.password = Some(String::new());
            }
            let mut draft = match input.validate() {
                Ok(draft) => draft,
                Err(err) => return Some(Err(invalid(err.code(), err))),
            };
            if draft.kind.is_key() && !update {
                return Some(Err(invalid(
                    "key_needs_link",
                    "a VPN key is added by its link",
                )));
            }
            mutate(core, responder, move |conn, vault| match id {
                Some(id) => {
                    // A VPN key is what its link says: only how it is
                    // listed can be edited here. And nothing else turns
                    // into a key.
                    match store::get(conn, id)? {
                        Some(stored) if stored.kind.is_key() => {
                            draft.kind = stored.kind;
                            draft.host = stored.host;
                            draft.port = stored.port;
                            draft.username = String::new();
                            draft.password = super::model::PasswordChange::Keep;
                        }
                        Some(_) if draft.kind.is_key() => {
                            return Err(invalid(
                                "key_needs_link",
                                "a VPN key is added by its link",
                            ));
                        }
                        _ => {}
                    }
                    // Retargeting a save onto another proxy's exact identity
                    // is refused here just as it is when adding one - unless
                    // what it now matches is the row being saved itself.
                    if !draft.kind.is_key() {
                        if let Some(existing) = store::find_identity(
                            conn,
                            draft.kind,
                            &draft.host,
                            draft.port,
                            &draft.username,
                        )? {
                            if existing != id {
                                return Err(CmdError::new(
                                    "duplicate",
                                    format!("this proxy is already in the list (#{existing})"),
                                ));
                            }
                        }
                    }
                    if store::update(conn, vault, id, &draft)? {
                        Ok(json!({ "id": id }))
                    } else {
                        Err(CmdError::not_found("the proxy no longer exists"))
                    }
                }
                None => {
                    if let Some(existing) = store::find_identity(
                        conn,
                        draft.kind,
                        &draft.host,
                        draft.port,
                        &draft.username,
                    )? {
                        return Err(CmdError::new(
                            "duplicate",
                            format!("this proxy is already in the list (#{existing})"),
                        ));
                    }
                    Ok(json!({ "id": store::insert(conn, vault, &draft)? }))
                }
            })
        }
        "proxy.delete" => {
            #[derive(Deserialize)]
            struct DeleteProxies {
                ids: Vec<i64>,
                #[serde(default)]
                resolutions: Vec<store::RuleResolution>,
            }
            let body = parse!(DeleteProxies);
            let ids = body.ids;
            if ids.is_empty() {
                return Some(Ok(json!({ "deleted": 0 })));
            }
            // The separate storage of tabs bound to these proxies goes with
            // them (once the rows are gone, and not while a tab still uses
            // it: then it is removed at the next start). Settings that pointed
            // at deleted proxies are cleared only after the DB delete succeeds.
            let gone = ids.clone();
            let resolutions = body.resolutions;
            let vault = core.vault.clone();
            core.db_then(
                move |conn| {
                    let deleted = store::delete_with_resolution(conn, &ids, &resolutions)?;
                    Ok((deleted, service::load(conn, vault.as_ref())?))
                },
                move |app, result| match result {
                    Ok((deleted, data)) => {
                        let deleted_set: std::collections::HashSet<i64> =
                            gone.iter().copied().collect();
                        let mut changed_keys = Vec::new();
                        if app
                            .core
                            .settings
                            .proxy_active_id
                            .is_some_and(|id| deleted_set.contains(&id))
                        {
                            if let Ok(updated) =
                                app.core.settings.with("proxy_active_id", Value::Null)
                            {
                                app.core.settings = updated;
                                changed_keys.push("proxy_active_id".to_string());
                            }
                        }
                        if let super::config::RotationPool::List { ids: pool_ids } =
                            &app.core.settings.proxy_rotation.pool
                        {
                            if pool_ids.iter().any(|id| deleted_set.contains(id)) {
                                let mut rotation = app.core.settings.proxy_rotation.clone();
                                if let super::config::RotationPool::List { ids: next_ids } =
                                    &mut rotation.pool
                                {
                                    next_ids.retain(|id| !deleted_set.contains(id));
                                }
                                if let Ok(value) = serde_json::to_value(rotation) {
                                    if let Ok(updated) =
                                        app.core.settings.with("proxy_rotation", value)
                                    {
                                        app.core.settings = updated;
                                        changed_keys.push("proxy_rotation".to_string());
                                    }
                                }
                            }
                        }
                        if app
                            .core
                            .settings
                            .proxy_failover
                            .backups
                            .iter()
                            .any(|id| deleted_set.contains(id))
                        {
                            let mut failover = app.core.settings.proxy_failover.clone();
                            failover.backups.retain(|id| !deleted_set.contains(id));
                            if let Ok(value) = serde_json::to_value(failover) {
                                if let Ok(updated) = app.core.settings.with("proxy_failover", value)
                                {
                                    app.core.settings = updated;
                                    changed_keys.push("proxy_failover".to_string());
                                }
                            }
                        }
                        if !changed_keys.is_empty() {
                            let updated = app.core.settings.clone();
                            let saved_keys = changed_keys.clone();
                            app.core
                                .db
                                .execute("clear deleted proxy refs", move |conn| {
                                    for key in &saved_keys {
                                        updated.save_key(conn, key).map_err(|err| {
                                            crate::storage::Error::Invalid(err.to_string())
                                        })?;
                                    }
                                    Ok(())
                                });
                            app.core
                                .queue(crate::app::shell::state::AppAction::SettingsChanged {
                                    keys: changed_keys,
                                });
                        }
                        app.core.proxy.set_data(data, &app.core.settings);
                        app.core.remove_proxy_stores(&gone);
                        app.proxy_configuration_changed();
                        responder.send(Ok(json!({ "deleted": deleted })));
                    }
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "proxy.set_favorite" => {
            #[derive(Deserialize)]
            struct Favorite {
                ids: Vec<i64>,
                favorite: bool,
            }
            let favorite = parse!(Favorite);
            mutate(core, responder, move |conn, _| {
                store::set_favorite(conn, &favorite.ids, favorite.favorite)?;
                Ok(Value::Null)
            })
        }
        "proxy.set_enabled" => {
            #[derive(Deserialize)]
            struct Enabled {
                ids: Vec<i64>,
                enabled: bool,
            }
            let body = parse!(Enabled);
            // The proxy chosen for every site is not switched off from under
            // the user: everything would stop loading at once (or, without a
            // mandatory proxy, quietly go direct). Another proxy or route is
            // chosen first.
            if !body.enabled
                && core.settings.proxy_mode == super::config::ProxyMode::Fixed
                && core.settings.proxy_auto_country.is_none()
                && core
                    .settings
                    .proxy_active_id
                    .is_some_and(|id| body.ids.contains(&id))
            {
                return Some(Err(CmdError::new(
                    "proxy_selected",
                    "the selected proxy cannot be switched off; choose another first",
                )));
            }
            mutate(core, responder, move |conn, _| {
                Ok(json!({ "changed": store::set_enabled(conn, &body.ids, body.enabled)? }))
            })
        }
        "proxy.subscription_refresh" => {
            #[derive(Deserialize)]
            struct Refresh {
                id: i64,
            }
            let refresh = parse!(Refresh);
            // Fetched and applied by the application (database, network,
            // database again); answered when it is done.
            let _ = core
                .events
                .send_event(crate::app::shell::UserEvent::Task(Box::new(
                    move |app: &mut crate::app::shell::App| {
                        app.refresh_subscription(refresh.id, Some(responder))
                    },
                )));
            None
        }
        "proxy.subscription_auto" => {
            #[derive(Deserialize)]
            struct Auto {
                id: i64,
                enabled: bool,
            }
            let auto = parse!(Auto);
            mutate(core, responder, move |conn, _| {
                Ok(
                    json!({ "changed": super::subscriptions::set_auto_update(conn, auto.id, auto.enabled)? }),
                )
            })
        }
        "proxy.subscription_delete" => {
            #[derive(Deserialize)]
            struct Delete {
                id: i64,
            }
            let delete = parse!(Delete);
            mutate(core, responder, move |conn, vault| {
                Ok(json!({ "deleted": super::subscriptions::delete(conn, vault, delete.id)? }))
            })
        }
        "proxy.set_group" => {
            #[derive(Deserialize)]
            struct Group {
                ids: Vec<i64>,
                group: String,
            }
            let group = parse!(Group);
            mutate(core, responder, move |conn, _| {
                store::set_group(conn, &group.ids, &group.group)?;
                Ok(Value::Null)
            })
        }
        "proxy.move" => {
            #[derive(Deserialize)]
            struct Move {
                id: i64,
                index: usize,
            }
            let mv = parse!(Move);
            mutate(core, responder, move |conn, _| {
                store::move_to(conn, mv.id, mv.index)?;
                Ok(Value::Null)
            })
        }
        "proxy.history" => {
            #[derive(Deserialize)]
            struct History {
                id: i64,
            }
            let history = parse!(History);
            let summary = raw.get("summary").and_then(Value::as_bool) == Some(true);
            core.db_reply(responder, move |conn| {
                let checks = store::checks(conn, history.id, store::CHECK_HISTORY)?;
                Ok(if summary {
                    super::model::check_history(&checks)
                } else {
                    json!(checks)
                })
            });
            None
        }

        // ---- import / export ----------------------------------------------
        "proxy.import_preview" => {
            let request = parse!(ImportArgs);
            Some(parse_import(&request).map(|report| import_summary(&report)))
        }
        "proxy.import" => {
            let request = parse!(ImportArgs);
            let report = match parse_import(&request) {
                Ok(report) => report,
                Err(err) => return Some(Err(err)),
            };
            let summary = import_summary(&report);
            mutate(core, responder, move |conn, vault| {
                let outcome = store::import(conn, vault, &report.accepted)?;
                let mut reply = summary;
                if let Some(object) = reply.as_object_mut() {
                    object.insert("added".into(), outcome.added.into());
                    object.insert("existing".into(), outcome.existing.into());
                    object.insert("ids".into(), json!(outcome.ids));
                }
                Ok(reply)
            })
        }
        // ---- VPN keys ---------------------------------------------------
        "proxy.key_preview" => {
            let request = parse!(KeysArgs);
            Some(Ok(keys_preview(&request.text, request.allow_insecure)))
        }
        "proxy.key_add" => {
            let request = parse!(KeysArgs);
            let read = keys::read_limited(&request.text, request.allow_insecure);
            let total = read.keys.len();
            let accepted: Vec<_> = read
                .keys
                .into_iter()
                .filter_map(|key| key.outcome.ok())
                .collect();
            if accepted.is_empty() {
                return Some(Err(invalid(
                    "no_keys",
                    "the text holds no key that can be used",
                )));
            }
            let rejected = total - accepted.len();
            let truncated = read.truncated;
            if let Some(source) = request.subscription {
                // Keys of a subscription: the subscription is kept, and its
                // keys are linked to it, to be updated in place from now on.
                let Some(address) = keys::subscription_address(&source.url) else {
                    return Some(Err(invalid(
                        "bad_address",
                        "this is not an http(s) address",
                    )));
                };
                if source
                    .trusted
                    .as_deref()
                    .is_some_and(|text| subscription::parse_fingerprint(text).is_none())
                {
                    return Some(Err(CmdError::invalid("bad fingerprint")));
                }
                let meta = source.meta.unwrap_or_default();
                let meta = subscription::SubscriptionMeta {
                    title: meta.title,
                    upload: meta.upload,
                    download: meta.download,
                    total: meta.total,
                    expire: meta.expire,
                    update_hours: meta
                        .update_hours
                        .filter(|hours| (1..=24 * 31).contains(hours)),
                };
                let allow_insecure = request.allow_insecure;
                let group = request.group;
                let pools = if truncated {
                    None
                } else {
                    super::subformat::observed_xray_pools(&request.text)
                };
                return mutate(core, responder, move |conn, vault| {
                    let now = crate::storage::now_ms();
                    let url = address.to_string();
                    let id = super::subscriptions::remember(
                        conn,
                        vault,
                        &super::subscriptions::NewSubscription {
                            url: &url,
                            device: source.device,
                            trusted: source.trusted.as_deref(),
                            allow_insecure,
                            group: &group,
                        },
                        now,
                    )?;
                    let applied = super::subscriptions::apply_with_pools(
                        conn,
                        vault,
                        id,
                        &accepted,
                        rejected,
                        &meta,
                        &group,
                        now,
                        if truncated {
                            super::subscriptions::Feed::Truncated
                        } else {
                            super::subscriptions::Feed::Complete(pools.as_deref())
                        },
                    )?
                    .map_err(|code| invalid(code, "the text holds no key that can be used"))?;
                    Ok(json!({
                        "added": applied.added,
                        "updated": applied.updated,
                        "existing": applied.existing,
                        "rejected": rejected,
                        "truncated": truncated,
                        "limit": keys::MAX_KEYS,
                        "ids": applied.ids,
                        "subscription_id": id,
                    }))
                });
            }
            mutate(core, responder, move |conn, vault| {
                let outcome = store::save_keys(conn, vault, &accepted, &request.group)?;
                Ok(json!({
                    "added": outcome.added,
                    "updated": outcome.updated,
                    "existing": outcome.existing,
                    "rejected": rejected,
                    "truncated": truncated,
                    "limit": keys::MAX_KEYS,
                    "ids": outcome.ids,
                }))
            })
        }
        "proxy.key_fetch" => {
            #[derive(Deserialize)]
            struct Fetch {
                url: String,
                /// The fingerprint of a certificate the user chose to
                /// accept for this address, as it was shown to them.
                #[serde(default)]
                trusted: Option<String>,
                /// Whether the fetch tells the server which device this is
                /// (the user's choice, given with the address).
                #[serde(default)]
                device: bool,
            }
            let fetch = parse!(Fetch);
            let Some(address) = keys::subscription_address(&fetch.url) else {
                return Some(Err(invalid(
                    "bad_address",
                    "this is not an http(s) address",
                )));
            };
            let trusted = match fetch.trusted.as_deref() {
                None => None,
                Some(text) => match subscription::parse_fingerprint(text) {
                    Some(fingerprint) => Some(fingerprint),
                    None => return Some(Err(CmdError::invalid("bad fingerprint"))),
                },
            };
            let device = if fetch.device && address.scheme() == "https" {
                match crate::proxy::device::DeviceHeaders::for_this_install(core.paths.root()) {
                    Ok(headers) => Some(headers),
                    Err(_) => {
                        return Some(Err(invalid(
                            "device_id",
                            "the identifier of this installation could not be kept",
                        )))
                    }
                }
            } else {
                None
            };
            let plain = address.scheme() == "http";
            core.proxy
                .fetch_keys(address, trusted, device, move |result| {
                    responder.send(match result {
                        Ok(fetched) => {
                            let mut payload = json!({
                                "text": fetched.text,
                                "unprotected": plain,
                            });
                            if !fetched.meta.is_empty() {
                                payload["meta"] = json!({
                                    "title": fetched.meta.title,
                                    "upload": fetched.meta.upload,
                                    "download": fetched.meta.download,
                                    "total": fetched.meta.total,
                                    "expire": fetched.meta.expire,
                                    "update_hours": fetched.meta.update_hours,
                                });
                            }
                            Ok(payload)
                        }
                        // Not a failure to report and forget: a question for
                        // the user, with what they would be trusting.
                        Err(subscription::FetchError::Untrusted {
                            fingerprint,
                            detail,
                        }) => Ok(json!({
                            "untrusted": {
                                "fingerprint": subscription::format_fingerprint(&fingerprint),
                                "detail": detail,
                            }
                        })),
                        Err(err) => Err(invalid(err.code(), err)),
                    });
                });
            None
        }
        "proxy.archive_export" => {
            let request = parse!(ArchiveRequest);
            let password = request.password.map(Secret::new);
            let known_subs: std::collections::HashSet<i64> =
                core.proxy.subscriptions().iter().map(|s| s.id).collect();
            if password
                .as_ref()
                .is_some_and(|p| !portable::valid_password(p.expose()))
                || !portable::check_selection(&request.ids, &request.subscriptions)
                || request
                    .subscriptions
                    .iter()
                    .any(|choice| !known_subs.contains(&choice.id))
            {
                return Some(Err(invalid(
                    "archive_invalid",
                    "check the selected entries and password",
                )));
            }
            let selected: std::collections::HashSet<_> = request.ids.iter().copied().collect();
            let count = core
                .proxy
                .profiles()
                .iter()
                .filter(|p| {
                    p.kind.has_form() && p.subscription_id.is_none() && selected.contains(&p.id)
                })
                .count();
            if count != request.ids.len() {
                return Some(Err(invalid("archive_invalid", "selection changed")));
            }

            win.ask_export_with_passwords(
                core,
                PendingExport::Transfer {
                    ids: request.ids,
                    links: request.subscriptions,
                    password,
                    folder: core.download_dir(),
                },
                count,
            );
            Some(Ok(json!({"confirm":true})))
        }
        "proxy.archive_import" => restore_archive(core, responder, parse!(RestoreRequest)),
        "proxy.export" => {
            #[derive(Deserialize)]
            struct Export {
                #[serde(default)]
                ids: Vec<i64>,
                format: ExportFormat,
                #[serde(default)]
                include_passwords: bool,
            }
            let export = parse!(Export);
            if export.include_passwords {
                // Passwords are not handed to a page, whichever page asks.
                // The browser asks the user in its own notice bar, and if
                // the answer is yes, writes the file itself.
                let (_, count, _) = export_text(core, &export.ids, export.format, false);
                if count == 0 {
                    return Some(Err(CmdError::not_found("nothing to export")));
                }
                win.ask_export_with_passwords(
                    core,
                    PendingExport::List {
                        ids: export.ids,
                        format: export.format,
                    },
                    count,
                );
                return Some(Ok(json!({ "confirm": true, "count": count })));
            }
            let (text, count, extension) = export_text(core, &export.ids, export.format, false);
            Some(Ok(json!({
                "text": text,
                "count": count,
                "extension": extension,
            })))
        }
        "proxy.pac" => {
            if !pac::rules_exportable(core.proxy.rules()) {
                return Some(Err(CmdError::unsupported(
                    "A routing rule has a pattern (such as an IPv6 network) that PAC cannot express.",
                )));
            }
            let default = match core.settings.proxy_mode {
                super::config::ProxyMode::Fixed => core
                    .settings
                    .proxy_active_id
                    .and_then(|id| core.proxy.profile(id)),
                _ => None,
            };
            Some(Ok(json!({
                "text": pac::generate(
                    core.proxy.rules(),
                    core.proxy.profiles(),
                    default,
                    core.settings.proxy_bypass_lan,
                ),
            })))
        }

        // ---- switching ----------------------------------------------------
        "proxy.activate" => {
            #[derive(Deserialize)]
            struct Activate {
                id: i64,
                country: Option<crate::proxy::config::CountryKey>,
            }
            let mut activate = parse!(Activate);
            let mut probes = Vec::new();
            if let Some(key) = &activate.country {
                probes = core.proxy.country_ids(key);
                if !probes.contains(&activate.id) {
                    return Some(Err(CmdError::not_found("the subscription group changed")));
                }
                activate.id = probes[0];
            }
            if !core.proxy.exists(activate.id) {
                return Some(Err(CmdError::not_found("the proxy no longer exists")));
            }
            // Choosing a proxy that was switched off is asking for it: it is
            // switched on again - before it is selected, so that the router
            // never sees it selected while still off (which would refuse
            // every connection, or without a mandatory proxy send them
            // directly, until the database answered).
            let enabled_now = !core.proxy.is_enabled(activate.id);
            if enabled_now {
                let id = activate.id;
                core.proxy.mark_enabled(id, true);
                core.db.execute("switch a proxy on", move |conn| {
                    store::set_enabled(conn, &[id], true).map(|_| ())
                });
                core.proxy.apply_settings(&core.settings);
            }
            let mut restart = false;
            for (key, value) in [
                ("proxy_auto_country", json!(activate.country)),
                ("proxy_active_id", json!(activate.id)),
                ("proxy_mode", json!("fixed")),
            ] {
                match set_setting(win, core, key, value) {
                    Ok(needs) => restart |= needs,
                    Err(err) => return Some(Err(err)),
                }
            }
            if !probes.is_empty() {
                core.proxy.check(&probes);
            }
            Some(Ok(json!({ "restart": restart, "enabled": enabled_now })))
        }
        "proxy.set_mode" => {
            #[derive(Deserialize)]
            struct Mode {
                mode: Value,
            }
            let mode = parse!(Mode);
            Some(
                set_setting(win, core, "proxy_mode", mode.mode)
                    .map(|restart| json!({ "restart": restart })),
            )
        }
        "proxy.rotate_now" => Some(Ok(json!({ "name": core.rotate_proxy() }))),

        // ---- checks -------------------------------------------------------
        "proxy.test" => {
            let mut ids = parse!(Ids).ids;
            if ids.is_empty() {
                ids = core.proxy.profiles().iter().map(|p| p.id).collect();
            }
            let started = core.proxy.check(&ids);
            win.mark_dirty();
            let mut reply = json!({ "started": started, "check_deltas": true });
            if raw.get("batch").and_then(Value::as_bool) == Some(true) {
                reply["batch"] = core.proxy.track_checks(&started).into();
            }
            Some(Ok(reply))
        }
        "proxy.test_draft" => {
            #[derive(Deserialize)]
            struct Draft {
                /// The proxy being edited, if it is a saved one: its stored
                /// password is used when none was typed.
                #[serde(default)]
                id: Option<i64>,
                proxy: ProxyInput,
            }
            let draft = parse!(Draft);
            // A VPN key has no form to test: it is checked as it is stored.
            if let Some(stored) = draft
                .id
                .and_then(|id| core.proxy.upstream(id))
                .filter(|stored| stored.kind.is_key())
            {
                core.proxy
                    .check_route(Some((*stored).clone()), move |result| {
                        responder.send(serde_json::to_value(result).map_err(CmdError::internal));
                    });
                return None;
            }
            let typed = draft.proxy.password.clone();
            let valid = match draft.proxy.validate() {
                Ok(valid) => valid,
                Err(err) => return Some(Err(invalid(err.code(), err))),
            };
            // The stored password is used for the proxy it was stored for
            // and for nothing else: a draft that points somewhere else (or
            // names another user) is tested with what was typed, or with no
            // password at all.
            let stored = draft
                .id
                .and_then(|id| core.proxy.upstream(id))
                .filter(|stored| {
                    stored.kind == valid.kind
                        && stored.host.eq_ignore_ascii_case(&valid.host)
                        && stored.port == valid.port
                        && stored
                            .credentials
                            .as_ref()
                            .is_some_and(|c| c.username == valid.username)
                });
            let credentials = if valid.username.is_empty() {
                None
            } else {
                let password = match typed {
                    Some(password) => Secret::new(password),
                    None => stored
                        .as_ref()
                        .and_then(|u| u.credentials.as_ref())
                        .map(|c| c.password.clone())
                        .unwrap_or_default(),
                };
                Some(Credentials {
                    username: valid.username.clone(),
                    password,
                })
            };
            let upstream = Upstream {
                id: draft.id.unwrap_or(0),
                name: valid.name,
                kind: valid.kind,
                host: valid.host,
                port: valid.port,
                credentials,
                vless: None,
                hysteria2: None,
            };
            core.proxy.check_route(Some(upstream), move |result| {
                responder.send(serde_json::to_value(result).map_err(CmdError::internal));
            });
            None
        }
        "proxy.check_direct" => {
            // Shows the address sites see without a proxy. Only ever started
            // by an explicit click; with a mandatory proxy the page warns
            // first, because this request does not go through it.
            core.proxy.check_route(None, move |result| {
                responder.send(serde_json::to_value(result).map_err(CmdError::internal));
            });
            None
        }

        // ---- rules --------------------------------------------------------
        "proxy.rules_add" => {
            #[derive(Deserialize)]
            struct Batch {
                #[serde(default)]
                split: bool,
                rules: Vec<store::RuleInput>,
            }
            let batch = parse!(Batch);
            if batch.rules.is_empty() {
                return Some(Err(CmdError::invalid("missing rules")));
            }
            mutate(core, responder, move |conn, _| {
                let rules = if batch.split {
                    let [input] = batch.rules.as_slice() else {
                        return Err(CmdError::invalid("expected one merged preset"));
                    };
                    store::split_preset(input).map_err(|err| invalid(err.code(), err))?
                } else {
                    batch.rules
                };
                match store::insert_rules(conn, &rules)? {
                    Ok(()) => Ok(json!({ "added": rules.len() })),
                    Err(err) => Err(invalid(err.code(), err)),
                }
            })
        }
        "proxy.rule_add" | "proxy.rule_update" => {
            #[derive(Deserialize)]
            struct Save {
                #[serde(default)]
                id: Option<i64>,
                rule: store::RuleInput,
            }
            let save = parse!(Save);
            let update = command == "proxy.rule_update";
            if update && save.id.is_none() {
                return Some(Err(CmdError::invalid("missing id")));
            }
            mutate(core, responder, move |conn, _| {
                let outcome = match save.id.filter(|_| update) {
                    Some(id) => store::update_rule(conn, id, &save.rule)?.map(|found| (id, found)),
                    None => store::insert_rule(conn, &save.rule)?.map(|id| (id, true)),
                };
                match outcome {
                    Ok((id, true)) => Ok(json!({ "id": id })),
                    Ok((_, false)) => Err(CmdError::not_found("the rule no longer exists")),
                    Err(err) => Err(invalid(err.code(), err)),
                }
            })
        }
        "proxy.site_route" => {
            #[derive(Deserialize)]
            struct SiteRoute {
                site: String,
                /// The proxy for the site; none takes the site out of the
                /// rules that name it.
                #[serde(default)]
                proxy_id: Option<i64>,
                #[serde(default)]
                proxy_pool: Option<rules::RulePool>,
            }
            let route = parse!(SiteRoute);
            if route.proxy_id.is_some() && route.proxy_pool.is_some() {
                return Some(Err(CmdError::invalid("ambiguous site route")));
            }
            let site = match rules::Pattern::parse(&route.site) {
                Ok(pattern @ (rules::Pattern::Domain(_) | rules::Pattern::Ip(_))) => {
                    pattern.canonical()
                }
                Ok(_) => return Some(Err(CmdError::invalid("not the name of a site"))),
                Err(err) => return Some(Err(invalid("rule_pattern", err))),
            };
            let window = win.id();
            let tab = win.strip.active().map(|tab| tab.id);
            let reload_site = site.clone();
            let vault = core.vault.clone();
            core.db_then(
                move |conn| {
                    let changed = match route.proxy_pool {
                        Some(pool) => store::route_site_pool(conn, &site, pool)?,
                        None => store::route_site(conn, &site, route.proxy_id)?,
                    };
                    let reply = match changed {
                        Ok(changed) => Ok(json!({ "changed": changed })),
                        Err(err) => Err(invalid(err.code(), err)),
                    };
                    let data = service::load(conn, vault.as_ref())?;
                    Ok((reply, data))
                },
                move |app, result| match result {
                    Ok((reply, data)) => {
                        app.core.proxy.set_data(data, &app.core.settings);
                        app.proxy_configuration_changed();
                        // The page is loaded again on its new route, if it
                        // is still the site the user chose it for.
                        if reply.is_ok() {
                            if let (Some(win), Some(tab)) = (app.windows.get_mut(&window), tab) {
                                let same_site = win.strip.get(tab).is_some_and(|tab| {
                                    let host = rules::normalize_destination(
                                        &crate::navigation::host_of(&tab.url),
                                    );
                                    rules::quick_rule_site(&host) == reload_site
                                });
                                if same_site {
                                    win.reload_tab(&mut app.core, tab, false);
                                }
                            }
                        }
                        responder.send(reply);
                    }
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "proxy.rule_delete" => {
            #[derive(Deserialize)]
            struct Delete {
                id: i64,
            }
            let delete = parse!(Delete);
            mutate(core, responder, move |conn, _| {
                Ok(json!({ "deleted": store::delete_rule(conn, delete.id)? }))
            })
        }
        "proxy.rules_delete" => {
            let ids = parse!(Ids).ids;
            if ids.is_empty()
                || ids.len() > store::MAX_RULES as usize
                || ids.iter().any(|id| *id <= 0)
            {
                return Some(Err(CmdError::invalid(
                    "expected a bounded list of site rule IDs",
                )));
            }
            let vault = core.vault.clone();
            core.db_then(
                move |conn| {
                    let deleted = store::delete_rules(conn, &ids)?;
                    let data = if deleted > 0 {
                        Some(service::load(conn, vault.as_ref())?)
                    } else {
                        None
                    };
                    Ok((deleted, data))
                },
                move |app, result| match result {
                    Ok((deleted, data)) => {
                        if let Some(data) = data {
                            app.core.proxy.set_data(data, &app.core.settings);
                            app.proxy_configuration_changed();
                        }
                        responder.send(Ok(json!({ "deleted": deleted })));
                    }
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "proxy.rule_move" => {
            #[derive(Deserialize)]
            struct Move {
                id: i64,
                index: usize,
            }
            let mv = parse!(Move);
            mutate(core, responder, move |conn, _| {
                store::move_rule(conn, mv.id, mv.index)?;
                Ok(Value::Null)
            })
        }
        "proxy.explain" => {
            #[derive(Deserialize)]
            struct Explain {
                host: String,
            }
            let explain = parse!(Explain);
            let host = explain_host(&explain.host);
            if host.is_empty() || host.len() > 255 {
                return Some(Err(CmdError::invalid("enter a host name")));
            }
            let mut explained = core.proxy.explain(&host);
            if let Some(object) = explained.as_object_mut() {
                // Rules only take effect while the gateway serves this run.
                object.insert(
                    "effective".into(),
                    core.proxy.default_gateway_port().is_some().into(),
                );
            }
            Some(Ok(explained))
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
    use crate::proxy::{
        import::Rejected,
        model::{PasswordChange, ProxyDraft},
    };

    #[test]
    fn explain_host_takes_the_host_out_of_a_pasted_url() {
        assert_eq!(explain_host(" example.com "), "example.com");
        assert_eq!(explain_host("https://example.com/watch?v=1"), "example.com");
        assert_eq!(explain_host("https://example.com:8443/"), "example.com");
    }

    #[test]
    fn explain_host_keeps_a_bare_host_as_typed_when_it_is_not_a_url() {
        // No scheme for url::Url to parse, so it passes through verbatim;
        // ProxyService::explain is what lower-cases it before matching.
        assert_eq!(explain_host("YouTube.com"), "YouTube.com");
    }

    #[test]
    fn explain_host_rejects_nothing_itself_leaving_that_to_the_caller() {
        // Empty and over-long inputs are turned down by the caller
        // (`host.is_empty() || host.len() > 255`), not by this function.
        assert_eq!(explain_host("   "), "");
    }

    fn draft(host: &str, has_password: bool) -> ProxyDraft {
        ProxyDraft {
            name: String::new(),
            kind: ProxyKind::Http,
            host: host.into(),
            port: 8080,
            username: "alice".into(),
            password: if has_password {
                PasswordChange::Set(Secret::new("pw"))
            } else {
                PasswordChange::Keep
            },
            group: String::new(),
            favorite: false,
            notes: String::new(),
        }
    }

    #[test]
    fn import_summary_caps_the_rejected_list_and_samples_the_accepted_ones() {
        let report = ImportReport {
            accepted: (0..10)
                .map(|i| draft(&format!("h{i}.example"), i % 2 == 0))
                .collect(),
            rejected: (1..=60)
                .map(|line| Rejected {
                    line,
                    code: "bad_line",
                    message: format!("line {line} is not a proxy"),
                })
                .collect(),
            duplicates: 3,
            truncated: 1,
        };

        let summary = import_summary(&report);
        assert_eq!(summary["accepted"], json!(10));
        assert_eq!(summary["duplicates"], json!(3));
        assert_eq!(summary["truncated"], json!(1));
        assert_eq!(summary["rejected_count"], json!(60));
        // Enough to show what is wrong without flooding the page: capped
        // well below the real count of 60.
        assert_eq!(summary["rejected"].as_array().unwrap().len(), 50);
        let sample = summary["sample"].as_array().unwrap();
        assert_eq!(sample.len(), 5);
        assert_eq!(sample[0]["host"], json!("h0.example"));
        assert_eq!(sample[0]["has_password"], json!(true));
        assert_eq!(sample[1]["has_password"], json!(false));
    }

    #[test]
    fn import_summary_with_nothing_rejected_or_accepted() {
        let report = ImportReport::default();
        let summary = import_summary(&report);
        assert_eq!(summary["accepted"], json!(0));
        assert_eq!(summary["rejected_count"], json!(0));
        assert!(summary["rejected"].as_array().unwrap().is_empty());
        assert!(summary["sample"].as_array().unwrap().is_empty());
    }

    #[test]
    fn keys_preview_counts_every_line_even_ones_that_are_not_a_key_at_all() {
        let preview = keys_preview("vless://not-a-real-key\nftp://also-not-one\n", false);
        assert_eq!(preview["subscription"], json!(false));
        assert_eq!(preview["total"], json!(2));
        assert_eq!(preview["usable"], json!(0));
        assert_eq!(preview["needs_consent"], json!(0));
        let list = preview["keys"].as_array().unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list[0]["ok"], json!(false));
        assert_eq!(list[0]["line"], json!(1));
        assert_eq!(list[1]["line"], json!(2));
    }

    #[test]
    fn keys_preview_of_empty_text_holds_no_key() {
        let preview = keys_preview("", false);
        assert_eq!(preview["total"], json!(0));
        assert_eq!(preview["truncated"], json!(false));
        assert!(preview["keys"].as_array().unwrap().is_empty());
    }

    #[test]
    fn keys_preview_marks_http_subscriptions_as_not_device_eligible_and_reports_truncation() {
        assert_eq!(
            keys_preview("http://sub.example/keys", false)["device_eligible"],
            json!(false)
        );
        assert_eq!(
            keys_preview("https://sub.example/keys", false)["device_eligible"],
            json!(true)
        );
        let many = "vless://not-a-real-key\n".repeat(keys::MAX_KEYS + 5);
        let preview = keys_preview(&many, false);
        assert_eq!(preview["total"], json!(keys::MAX_KEYS));
        assert_eq!(preview["truncated"], json!(true));
        assert_eq!(preview["limit"], json!(keys::MAX_KEYS));
    }

    #[test]
    fn bounded_error_text_caps_oversized_messages_on_char_boundaries() {
        let short = bounded_error_text("short error");
        assert_eq!(short, "short error");
        let long = "я".repeat(400);
        let capped = bounded_error_text(&long);
        assert_eq!(capped.chars().count(), 256);
    }

    #[test]
    fn keys_preview_counts_usable_and_insecure_consent_in_one_pass() {
        let text = [
            "vless://b831381d-6324-4d53-ad4f-8cda48b30811@ok.example:443?encryption=none&security=tls&sni=ok.example&type=tcp#Ok",
            "vless://b831381d-6324-4d53-ad4f-8cda48b30811@insec.example:443?encryption=none&security=tls&allowInsecure=1&sni=insec.example&type=tcp#Insec",
            "ftp://bad.example",
        ]
        .join("\n");
        let preview = keys_preview(&text, false);
        assert_eq!(preview["total"], json!(3));
        assert_eq!(preview["usable"], json!(1));
        assert_eq!(preview["needs_consent"], json!(1));
    }
}
