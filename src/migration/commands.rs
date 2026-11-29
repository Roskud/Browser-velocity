//! IPC commands of the import from another browser, and the host's part of
//! it: which thread does what.
//!
//! * Looking for other browsers and reading their files happens on threads
//!   of its own - disks can be slow, and a history can be large.
//! * Writing what was read happens on the database worker, in one
//!   transaction.
//! * The list of what was found lives on the UI thread ([`SourceRegistry`]).
//!   A page names a profile by the id it was listed under; no path is sent
//!   to a page, and none is taken from one.

use std::thread;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    browser_name, discover, gather, write, CookieReport, CookieSet, ImportError, Language, Options,
    Report,
};
use crate::{
    app::shell::{
        state::{AppAction, Responder},
        App, Core, UserEvent,
    },
    browser::{
        handlers::{Caller, Handled},
        window::BrowserWindow,
    },
    tabs::TabId,
    ui::ipc::{args, CmdError},
};

/// What an import read and wrote, with the cookies it read: those go to the
/// web engine, on the UI thread, by [`put_cookies`].
pub struct Imported {
    pub report: Report,
    pub cookies: Option<Result<CookieSet, ImportError>>,
}

fn command_error(err: ImportError) -> CmdError {
    match err {
        ImportError::Storage(err) => err.into(),
        other => CmdError::new(other.code(), other.to_string()),
    }
}

pub fn handle(
    win: &BrowserWindow,
    core: &mut Core,
    caller: &Caller,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    match command {
        "migration.sources" => {
            match find_sources(core, move |_, listed| responder.send(Ok(listed))) {
                Ok(()) => None,
                Err(err) => Some(Err(err)),
            }
        }
        "migration.run" => {
            #[derive(Deserialize)]
            struct Run {
                id: String,
                #[serde(default)]
                bookmarks: bool,
                #[serde(default)]
                history: bool,
                #[serde(default)]
                cookies: bool,
            }
            let run: Run = match args(raw) {
                Ok(run) => run,
                Err(err) => return Some(Err(err)),
            };
            // Cookies go into the engine profile of ordinary tabs; a private
            // window has a profile of its own that is thrown away.
            if run.cookies && win.private {
                return Some(Err(CmdError::new(
                    "migration_cookies_private",
                    "cookies are not imported into a private window",
                )));
            }
            let options = Options {
                bookmarks: run.bookmarks,
                history: run.history,
                cookies: run.cookies,
            };
            let window = win.id();
            let tab = caller.tab;
            let started = start_import(core, &run.id, options, move |app, outcome| {
                responder.send(match outcome {
                    Ok(imported) => {
                        let report = put_cookies(app, window, tab, imported);
                        serde_json::to_value(report).map_err(CmdError::internal)
                    }
                    Err(err) => Err(command_error(err)),
                });
            });
            match started {
                Ok(()) => None,
                Err(err) => Some(Err(err)),
            }
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

/// Looks for the profiles of other browsers and hands the list to `done` on
/// the UI thread: what a page is told about each - a name, an id, and which
/// kinds of data it has. Never a path.
pub fn find_sources(
    core: &mut Core,
    done: impl FnOnce(&mut App, Value) + Send + 'static,
) -> Result<(), CmdError> {
    let roots = core.migration_roots.clone();
    let events = core.events.clone();
    thread::Builder::new()
        .name("velocity-import-search".into())
        .spawn(move || {
            let found = discover(&roots);
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                let language = Language::from_code(&app.core.language);
                let sources: Vec<Value> = app
                    .core
                    .migration
                    .replace(found)
                    .iter()
                    .map(|(id, source)| {
                        json!({
                            "id": id,
                            "browser": browser_name(source.browser, language),
                            "profile": source.profile,
                            "sole": source.sole,
                            "bookmarks": source.bookmarks.is_some(),
                            "bookmarks_encrypted": source.bookmarks_encrypted,
                            "history": source.history.is_some(),
                            "cookies": source.cookies.is_some(),
                        })
                    })
                    .collect();
                done(app, json!({ "sources": sources }));
            })));
        })
        .map(|_| ())
        .map_err(CmdError::internal)
}

/// Starts the import from the profile listed under `id`; `done` gets the
/// outcome on the UI thread. One import runs at a time.
pub fn start_import(
    core: &mut Core,
    id: &str,
    options: Options,
    done: impl FnOnce(&mut App, Result<Imported, ImportError>) + Send + 'static,
) -> Result<(), CmdError> {
    if core.migration_running {
        return Err(CmdError::new(
            "migration_busy",
            "an import is under way already",
        ));
    }
    let Some(source) = core.migration.get(id).cloned() else {
        // Not in the latest list: the page shows an old one.
        return Err(CmdError::new(
            "migration_unknown_source",
            "this profile is not in the list any more",
        ));
    };
    if !options.bookmarks && !options.history && !options.cookies {
        return Err(command_error(ImportError::NothingChosen));
    }
    let own_dir = core.profile_paths.dir().to_path_buf();
    let language = Language::from_code(&core.language);
    let db = core.db.clone();
    let events = core.events.clone();
    let finish = move |outcome: Result<Imported, ImportError>| {
        let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
            app.core.migration_running = false;
            if outcome.is_ok() {
                // The bookmarks bar and the pages that show bookmarks.
                app.core.queue(AppAction::BookmarksChanged);
            }
            done(app, outcome);
        })));
    };
    let spawned =
        thread::Builder::new()
            .name("velocity-import".into())
            .spawn(move || match gather(&source, options, &own_dir, language) {
                Err(err) => finish(Err(err)),
                Ok(mut gathered) => {
                    let cookies = gathered.take_cookies();
                    db.spawn(
                        move |conn| Ok(write(conn, gathered, language)),
                        move |written| {
                            finish(match written {
                                Ok(Ok(report)) => Ok(Imported { report, cookies }),
                                Ok(Err(err)) => Err(err),
                                Err(err) => Err(ImportError::Storage(err)),
                            })
                        },
                    )
                }
            });
    match spawned {
        Ok(_) => {
            core.migration_running = true;
            Ok(())
        }
        Err(err) => Err(CmdError::internal(err)),
    }
}

/// Hands the cookies an import read to the web engine, through the view of
/// `tab` in `window` (the page that asked: its engine profile is the one of
/// ordinary tabs), and says in the report what came of them.
pub fn put_cookies(
    app: &mut App,
    window: tao::window::WindowId,
    tab: Option<TabId>,
    imported: Imported,
) -> Report {
    let Imported {
        mut report,
        cookies,
    } = imported;
    let Some(read) = cookies else {
        return report;
    };
    let mut outcome = CookieReport::default();
    match read {
        Err(err) => outcome.error = Some(err.code().to_string()),
        Ok(set) => {
            outcome.app_bound = set.app_bound;
            outcome.unreadable = set.unreadable;
            outcome.skipped = set.skipped;
            outcome.truncated = set.truncated;
            let view = app
                .windows
                .get(&window)
                .filter(|win| !win.private)
                .and_then(|win| ordinary_view(win, tab));
            match view.map(|view| view.add_cookies(&set.cookies)) {
                Some(Some((added, refused))) => {
                    outcome.imported = added;
                    outcome.skipped += refused;
                    tracing::info!(
                        added,
                        refused,
                        unreadable = set.unreadable,
                        "imported cookies"
                    );
                }
                Some(None) => outcome.unsupported = true,
                None => outcome.error = Some("migration_cookies_no_view".into()),
            }
        }
    }
    report.cookies = Some(outcome);
    report
}

/// A view whose engine profile is the one of ordinary tabs: the page that
/// asked if it is in one, else another tab of the window that is. A tab
/// bound to a proxy has a cookie store of its own, kept apart on purpose,
/// and never gets the user's sign-ins.
fn ordinary_view(
    win: &BrowserWindow,
    preferred: Option<TabId>,
) -> Option<&crate::webview::host::ContentView> {
    let ordinary = |tab: TabId| {
        win.strip
            .get(tab)
            .is_some_and(|tab| tab.context == crate::tabs::DEFAULT_CONTEXT)
    };
    preferred
        .filter(|tab| ordinary(*tab))
        .and_then(|tab| win.view(tab))
        .or_else(|| {
            win.strip
                .tabs()
                .iter()
                .filter(|tab| tab.context == crate::tabs::DEFAULT_CONTEXT)
                .find_map(|tab| win.view(tab.id))
        })
}
