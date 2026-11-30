//! Settings, history, bookmarks and downloads commands.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{db, done, to_value, unknown, Caller, Handled};
use crate::{
    app::shell::{
        state::{AppAction, Responder},
        App, Core, UserEvent,
    },
    bookmarks,
    browser::window::BrowserWindow,
    downloads::{self, OpenDecision},
    history,
    navigation::SearchEngine,
    settings::{Settings, RESTART_KEYS},
    storage::now_ms,
    ui::ipc::{args, CmdError, CmdResult},
};

macro_rules! parse {
    ($raw:expr) => {
        match args($raw) {
            Ok(value) => value,
            Err(err) => return Some(Err(err)),
        }
    };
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

/// Applies a settings change: validate, persist, update the running state.
/// Returns whether a restart is needed for it to take effect.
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
                    set_setting(win, &mut app.core, "download_dir", json!(path))
                        .map(|_| json!({ "path": path }))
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
        Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => Some(Err(CmdError::new(
            "busy",
            "a folder picker is already open",
        ))),
        Err(err) => Some(Err(CmdError::internal(err))),
    }
}

fn settings_payload(core: &Core) -> Value {
    json!({
        "values": core.settings,
        "defaults": Settings::default(),
        "restart_keys": RESTART_KEYS,
        "restart_pending": core.restart_wanted(),
        "accents": crate::settings::ACCENTS,
        "languages": crate::settings::LANGUAGES,
        "search_engines": SearchEngine::all_builtin(),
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

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    _caller: &Caller,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    match command {
        // ---- settings ----------------------------------------------------
        "settings.get" => Some(Ok(settings_payload(core))),
        "settings.set" => {
            #[derive(Deserialize)]
            struct Set {
                key: String,
                value: Value,
            }
            let set: Set = parse!(raw);
            Some(
                set_setting(win, core, &set.key, set.value)
                    .map(|restart| json!({ "restart_required": restart })),
            )
        }
        "settings.reset" => {
            // Appearance and behaviour only: proxy configuration is not reset
            // from here (that would silently change the network route).
            let defaults = Settings::default();
            let mut restart = false;
            for key in Settings::keys() {
                if key.starts_with("proxy_") {
                    continue;
                }
                if let Some(value) = defaults.get(&key) {
                    restart |= set_setting(win, core, &key, value).unwrap_or(false);
                }
            }
            Some(Ok(json!({ "restart_required": restart })))
        }
        "settings.choose_download_dir" => choose_download_dir(win, core, responder),
        "search.engines" => Some(Ok(json!({
            "engines": SearchEngine::all_builtin(),
            "current": core.search_engine(),
        }))),

        // ---- history -----------------------------------------------------
        "history.top_sites" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Top {
                limit: u32,
            }
            let top: Top = parse!(raw);
            let limit = top.limit.clamp(1, 24);
            core.db_then(
                move |conn| history::top_sites(conn, limit),
                move |app, result| {
                    responder.send(result.map_err(CmdError::from).map(|sites| {
                        Value::Array(
                            sites
                                .into_iter()
                                .map(|site| {
                                    json!({
                                        "url": site.url, "title": site.title, "host": site.host,
                                        "visits": site.visit_count,
                                        "favicon": app.core.favicons.get(&site.host),
                                    })
                                })
                                .collect(),
                        )
                    }))
                },
            );
            None
        }
        "history.remove_site" => {
            #[derive(Deserialize)]
            struct Site {
                host: String,
            }
            let site: Site = parse!(raw);
            db(core, responder, move |conn| {
                conn.execute("DELETE FROM history_urls WHERE host = ?1", [&site.host])
                    .map_err(crate::storage::Error::from)?;
                Ok(Value::Null)
            })
        }
        "history.query" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Query {
                text: String,
                /// The time and the id of the last visit the page shows:
                /// the next page begins after it, even among visits of the
                /// same millisecond.
                before: Option<i64>,
                before_id: Option<i64>,
                limit: u32,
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
            core.db_then(
                move |conn| history::query_visits(conn, &query.text, before, limit),
                move |app, result| {
                    responder.send(result.map_err(CmdError::from).map(|visits| {
                        Value::Array(
                            visits
                                .into_iter()
                                .map(|visit| {
                                    let favicon = app.core.favicons.get(&visit.host).cloned();
                                    let mut value =
                                        serde_json::to_value(&visit).unwrap_or(Value::Null);
                                    value["favicon"] = json!(favicon);
                                    value
                                })
                                .collect(),
                        )
                    }))
                },
            );
            None
        }
        "history.delete_visit" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            db(core, responder, move |conn| {
                history::delete_visit(conn, id.id)?;
                Ok(Value::Null)
            })
        }
        "history.delete_url" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            db(core, responder, move |conn| {
                history::delete_url(conn, id.id)?;
                Ok(Value::Null)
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
            core.metrics.clear_navigations();
            if from == 0 {
                core.queue(AppAction::HistoryCleared);
            }
            db(core, responder, move |conn| {
                let removed = if from == 0 {
                    history::clear(conn)?;
                    0
                } else {
                    history::delete_range(conn, from, i64::MAX)?
                };
                Ok(json!({ "removed": removed }))
            })
        }
        "history.stats" => db(core, responder, |conn| {
            let (urls, visits) = history::counts(conn)?;
            Ok(json!({ "urls": urls, "visits": visits }))
        }),

        // ---- bookmarks ---------------------------------------------------
        "bookmarks.bar" => Some(Ok(Value::Array(core.bookmarks_bar.clone()))),
        "bookmarks.tree" => db(core, responder, |conn| {
            to_value(bookmarks::tree(conn).map_err(bookmark_error)?)
        }),
        "bookmarks.children" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            // With the icons of the sites, as the bookmarks bar has them.
            core.db_then(
                move |conn| Ok(bookmarks::children(conn, id.id).map_err(bookmark_error)),
                move |app, result| {
                    let reply = match result {
                        Ok(Ok(children)) => to_value(children).map(|mut list| {
                            for item in list.as_array_mut().into_iter().flatten() {
                                let favicon = item["url"]
                                    .as_str()
                                    .and_then(|url| app.core.favicon_for_url(url))
                                    .cloned();
                                item["favicon"] = json!(favicon);
                            }
                            list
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
        "bookmarks.folders" => db(core, responder, |conn| {
            fn walk(nodes: &[bookmarks::BookmarkNode], depth: usize, out: &mut Vec<Value>) {
                for node in nodes.iter().filter(|n| n.bookmark.is_folder) {
                    out.push(json!({ "id": node.bookmark.id, "title": node.bookmark.title, "depth": depth }));
                    walk(&node.children, depth + 1, out);
                }
            }
            let tree = bookmarks::tree(conn).map_err(bookmark_error)?;
            let mut folders = Vec::new();
            walk(&tree, 0, &mut folders);
            Ok(Value::Array(folders))
        }),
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
            mutate_bookmarks(core, responder, move |conn| {
                bookmarks::remove(conn, id.id).map_err(bookmark_error)?;
                Ok(Value::Null)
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
            }
            let search: Search = parse!(raw);
            db(core, responder, move |conn| {
                to_value(bookmarks::search(conn, &search.text, 200).map_err(bookmark_error)?)
            })
        }

        // ---- downloads ---------------------------------------------------
        "downloads.list" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct List {
                text: String,
                limit: u32,
                offset: u32,
            }
            let list: List = parse!(raw);
            let limit = if list.limit == 0 { 200 } else { list.limit };
            db(core, responder, move |conn| {
                to_value(downloads::list(conn, &list.text, limit, list.offset)?)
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
            db(core, responder, move |conn| {
                open_download(conn, open.id, open.confirmed, show)
            })
        }
        "downloads.open_dir" => {
            let dir = core.download_dir().to_path_buf();
            if let Err(err) = crate::app::shell::platform::open_path(&dir) {
                return Some(Err(CmdError::internal(err)));
            }
            Some(Ok(Value::Null))
        }
        "downloads.cancel" | "downloads.pause" | "downloads.resume" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            let action = match command {
                "downloads.pause" => crate::webview::host::DownloadAction::Pause,
                "downloads.resume" => crate::webview::host::DownloadAction::Resume,
                _ => crate::webview::host::DownloadAction::Cancel,
            };
            core.queue(AppAction::ControlDownload { row: id.id, action });
            done()
        }
        "downloads.remove" => {
            #[derive(Deserialize)]
            struct Id {
                id: i64,
            }
            let id: Id = parse!(raw);
            if core.downloads_live.contains_key(&id.id) {
                return Some(Err(CmdError::invalid("the download is still running")));
            }
            core.queue(AppAction::DownloadsChanged);
            db(core, responder, move |conn| {
                downloads::remove(conn, id.id)?;
                Ok(Value::Null)
            })
        }
        "downloads.clear" => {
            core.queue(AppAction::DownloadsChanged);
            db(core, responder, |conn| {
                Ok(json!({ "removed": downloads::clear_finished(conn)? }))
            })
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

/// Opens a finished download (or its folder), subject to the open policy.
fn open_download(
    conn: &rusqlite::Connection,
    id: i64,
    confirmed: bool,
    show_in_folder: bool,
) -> CmdResult {
    let download =
        downloads::get(conn, id)?.ok_or_else(|| CmdError::not_found("download not found"))?;
    let path = std::path::PathBuf::from(&download.path);
    if !path.is_absolute() || !path.exists() {
        return Err(CmdError::new("file_missing", "the file is no longer there"));
    }
    if show_in_folder {
        crate::app::shell::platform::show_in_folder(&path).map_err(CmdError::internal)?;
        return Ok(Value::Null);
    }
    match downloads::open_decision(&download) {
        OpenDecision::Refuse => Err(CmdError::invalid("the download is not complete")),
        OpenDecision::Confirm if !confirmed => Err(CmdError::new(
            "confirm_required",
            "this file type can run programs; confirm before opening",
        )),
        OpenDecision::Confirm | OpenDecision::Open => {
            crate::app::shell::platform::open_path(&path).map_err(CmdError::internal)?;
            Ok(Value::Null)
        }
    }
}
