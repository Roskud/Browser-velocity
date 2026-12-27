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
//! * Extensions are not installed here. Settings lists those of a profile
//!   (`migration.extensions`) and hands the ones the user chose to the page
//!   of extensions (`migration.extensions_take`), which fetches, shows and
//!   installs them as it does any other - as `extensions.suggest` does for
//!   one extension.
//!
//! [`SourceRegistry`]: super::SourceRegistry

use std::{collections::HashMap, thread};

use serde::Deserialize;
use serde_json::{json, Value};

use super::{
    browser_name, discover,
    extensions::{read_extensions, HandoverError},
    gather_with_progress, write, BookmarkReport, CookieReport, CookieSet, Family, HistoryReport,
    ImportError, Language, Options, Part, Report, Source, TabReport, HISTORY_LIMIT,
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
    navigation::InternalPage,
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

fn unknown_source() -> CmdError {
    // Not in the latest list: the page shows an old one.
    CmdError::new(
        "migration_unknown_source",
        "this profile is not in the list any more",
    )
}

pub fn handle(
    win: &mut BrowserWindow,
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
                #[serde(default)]
                tabs: bool,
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
                tabs: run.tabs,
            };
            let window = win.id();
            let tab = caller.tab;
            let started = start_import(core, &run.id, options, move |app, outcome| match outcome {
                Ok(imported) => put_cookies(
                    app,
                    window,
                    tab,
                    imported,
                    Box::new(move |_, report| {
                        responder.send(serde_json::to_value(report).map_err(CmdError::internal))
                    }),
                ),
                Err(err) => responder.send(Err(command_error(err))),
            });
            match started {
                Ok(()) => None,
                Err(err) => Some(Err(err)),
            }
        }
        "migration.import_cookies_file" => {
            #[derive(Deserialize)]
            struct CookieFileImport {
                text: String,
            }
            let import: CookieFileImport = match args(raw) {
                Ok(import) => import,
                Err(err) => return Some(Err(err)),
            };
            let mut raw_text = import.text;
            if win.private {
                zeroize::Zeroize::zeroize(&mut raw_text);
                return Some(Err(CmdError::new(
                    "migration_cookies_private",
                    "cookies are not imported into a private window",
                )));
            }
            if core.migration_running {
                zeroize::Zeroize::zeroize(&mut raw_text);
                return Some(Err(CmdError::new(
                    "migration_busy",
                    "an import is under way already",
                )));
            }
            let now_unix_s = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs() as i64);
            let parsed = super::cookies::parse_import_file(raw_text.as_bytes(), now_unix_s);
            zeroize::Zeroize::zeroize(&mut raw_text);
            let set = match parsed {
                Ok(set) => set,
                Err(super::cookies::CookieFileError::TooLarge) => {
                    return Some(Err(CmdError::new(
                        "too_large",
                        "the cookie data exceeds the message limit",
                    )));
                }
                Err(super::cookies::CookieFileError::Malformed) => {
                    return Some(Err(CmdError::new(
                        "migration_cookies_file_malformed",
                        "the cookie file is damaged or in an unknown format",
                    )));
                }
            };
            let window = win.id();
            let tab = caller.tab;
            let imported = Imported {
                report: Report {
                    browser: String::new(),
                    profile: String::new(),
                    bookmarks: None,
                    history: None,
                    cookies: None,
                    tabs: None,
                },
                cookies: Some(Ok(set)),
            };
            core.migration_running = true;
            match core.events.send_event(UserEvent::Task(Box::new(move |app| {
                put_cookies(
                    app,
                    window,
                    tab,
                    imported,
                    Box::new(move |_, report| {
                        let outcome = report.cookies.unwrap_or_default();
                        responder.send(serde_json::to_value(outcome).map_err(CmdError::internal))
                    }),
                );
            }))) {
                Ok(()) => None,
                Err(err) => {
                    core.migration_running = false;
                    Some(Err(CmdError::internal(err)))
                }
            }
        }
        // Which extensions the profile listed under `id` has.
        "migration.extensions" => {
            #[derive(Deserialize)]
            struct ById {
                id: String,
            }
            let by_id: ById = match args(raw) {
                Ok(by_id) => by_id,
                Err(err) => return Some(Err(err)),
            };
            match list_extensions(core, &by_id.id, move |_, listed| responder.send(listed)) {
                Ok(()) => None,
                Err(err) => Some(Err(err)),
            }
        }
        // The browser of the profile `id` keeps its files locked (it runs,
        // in the background too): it is closed, at the user's word, so that
        // the import can be repeated. See `platform::close_file_holders`.
        "migration.close_browser" => {
            #[derive(Deserialize)]
            struct Close {
                id: String,
            }
            let close: Close = match args(raw) {
                Ok(close) => close,
                Err(err) => return Some(Err(err)),
            };
            let Some(source) = core.migration.get(&close.id) else {
                return Some(Err(unknown_source()));
            };
            if core.migration_running {
                return Some(Err(CmdError::new(
                    "migration_busy",
                    "an import is under way already",
                )));
            }
            let files: Vec<std::path::PathBuf> = [
                source.cookies.clone(),
                source.history.clone(),
                source.bookmarks.clone(),
                source.session.clone(),
            ]
            .into_iter()
            .flatten()
            .collect();
            let spawned = thread::Builder::new()
                .name("velocity-import-close".into())
                .spawn(move || {
                    let closed = crate::app::shell::platform::close_file_holders(&files);
                    // Only wait when at least one holder was actually closed so
                    // error/no-op cases return immediately.
                    if matches!(&closed, Ok(apps) if !apps.is_empty()) {
                        std::thread::sleep(std::time::Duration::from_millis(800));
                    }
                    responder.send(match closed {
                        Ok(apps) => Ok(json!({ "closed": apps })),
                        Err(err) => {
                            tracing::warn!(%err, "the other browser could not be closed");
                            Err(CmdError::new(
                                "migration_close_failed",
                                "the other browser could not be closed",
                            ))
                        }
                    });
                });
            match spawned {
                Ok(_) => None,
                Err(err) => Some(Err(CmdError::internal(err))),
            }
        }
        // The extensions `ids` of that profile, as the user chose them, go to
        // the page of extensions, which is brought up: settings does not
        // install anything itself.
        "migration.extensions_take" => {
            #[derive(Deserialize)]
            struct Take {
                id: String,
                ids: Vec<String>,
            }
            let take: Take = match args(raw) {
                Ok(take) => take,
                Err(err) => return Some(Err(err)),
            };
            let Some(source) = core.migration.get(&take.id) else {
                return Some(Err(unknown_source()));
            };
            let browser = browser_name(source.browser, Language::from_code(&core.language));
            let handed = core.migration.extensions.hand_over(
                &take.id,
                browser,
                &take.ids,
                crate::extensions::commands::MAX_OFFERS,
            );
            match handed {
                Ok(count) => {
                    win.open_internal(core, InternalPage::Extensions);
                    // An open page of extensions takes them now; one that
                    // opens takes them when it is ready.
                    win.broadcast_page_event("extensions.import", &Value::Null);
                    Some(Ok(json!({ "handed": count })))
                }
                Err(HandoverError::NotRead) => Some(Err(unknown_source())),
                Err(HandoverError::Count) => Some(Err(CmdError::invalid(
                    "no extensions, or more than can be offered together",
                ))),
                Err(HandoverError::NotOffered) => Some(Err(CmdError::invalid(
                    "an extension that is not in the list, or cannot be taken over",
                ))),
            }
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

/// Reads which extensions the profile listed under `id` has, on a thread of
/// its own, keeps the list for `migration.extensions_take`, and hands `done`
/// what a page is told of it on the UI thread: names, versions, stores and
/// reasons - never a path.
pub fn list_extensions(
    core: &mut Core,
    id: &str,
    done: impl FnOnce(&mut App, Result<Value, CmdError>) + Send + 'static,
) -> Result<(), CmdError> {
    let Some(source) = core.migration.get(id).cloned() else {
        return Err(unknown_source());
    };
    if source.family != Family::Chromium {
        return Err(command_error(ImportError::Missing(Part::Extensions)));
    }
    let languages = [core.language.clone(), "en".to_string()];
    let events = core.events.clone();
    let id = id.to_string();
    thread::Builder::new()
        .name("velocity-import-extensions".into())
        .spawn(move || {
            let languages: Vec<&str> = languages.iter().map(String::as_str).collect();
            let read = read_extensions(&source, &languages);
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| match read {
                Ok(set) => {
                    let installed: HashMap<&str, &str> = app
                        .core
                        .extensions_installed
                        .iter()
                        .map(|extension| (extension.id.as_str(), extension.version.as_str()))
                        .collect();
                    let listed = set.told(&installed);
                    // Only for a profile that is still listed.
                    if app.core.migration.get(&id).is_some() {
                        app.core.migration.extensions.set(&id, set.extensions);
                    }
                    done(app, Ok(listed))
                }
                Err(err) => {
                    tracing::info!(code = err.code(), %err, "the extensions of another browser were not read");
                    done(app, Err(command_error(err)))
                }
            })));
        })
        .map(drop)
        .map_err(CmdError::internal)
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
                            "cookies_app_bound": source.cookies_app_bound,
                            "tabs": source.session.is_some(),
                            "extensions": !source.preferences.is_empty(),
                            "family": match source.family {
                                Family::Chromium => "chromium",
                                Family::Firefox => "firefox",
                            },
                            "last_used": source.last_used,
                        })
                    })
                    .collect();
                done(app, json!({ "sources": sources }));
            })));
        })
        .map(|_| ())
        .map_err(CmdError::internal)
}

/// What `start_import`'s background thread settles on once `write` has run
/// (or could not even start): on success, its report as it is; on failure,
/// a report that says so for whichever of bookmarks/history was asked for.
/// Cookies never touch this storage at all - they go straight to the web
/// engine's own store (see `cookies.rs`) - so a storage failure here must
/// never be the reason cookies this import already has in hand are thrown
/// away; the caller keeps them regardless of what this returns.
fn finish_report(
    source: &Source,
    options: Options,
    language: Language,
    written: Result<Report, ImportError>,
) -> Report {
    match written {
        Ok(report) => report,
        Err(err) => {
            let code = err.code().to_string();
            Report {
                browser: browser_name(source.browser, language).to_string(),
                profile: source.profile.clone(),
                bookmarks: options.bookmarks.then(|| BookmarkReport {
                    error: Some(code.clone()),
                    ..BookmarkReport::default()
                }),
                tabs: options.tabs.then(|| TabReport {
                    error: Some(code.clone()),
                    ..TabReport::default()
                }),
                history: options.history.then(|| HistoryReport {
                    error: Some(code),
                    limit: HISTORY_LIMIT,
                    ..HistoryReport::default()
                }),
                cookies: None,
            }
        }
    }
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
        return Err(unknown_source());
    };
    if !options.bookmarks && !options.history && !options.cookies && !options.tabs {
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
    let progress_events = core.events.clone();
    let progress = move |stage: &'static str| {
        let _ = progress_events.send_event(UserEvent::Task(Box::new(move |app| {
            announce_progress(app, stage);
        })));
    };
    let spawned = thread::Builder::new()
        .name("velocity-import".into())
        .spawn(move || {
            match gather_with_progress(&source, options, &own_dir, language, &progress) {
                Err(err) => finish(Err(err)),
                Ok(mut gathered) => {
                    progress("writing");
                    let cookies = gathered.take_cookies();
                    db.spawn(
                        move |conn| Ok(write(conn, gathered, language)),
                        move |written| {
                            let result = match written {
                                Ok(result) => result,
                                Err(err) => Err(ImportError::Storage(err)),
                            };
                            let report = finish_report(&source, options, language, result);
                            finish(Ok(Imported { report, cookies }))
                        },
                    )
                }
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

/// How many cookies the engine is handed in one turn of the event loop: each
/// is a handful of calls into the engine, and thousands at once held the
/// window still.
const COOKIES_PER_TURN: usize = 200;
/// How long the event loop has between two portions for everything else:
/// input, painting and the engine's own callbacks.
const COOKIE_TURN_GAP: std::time::Duration = std::time::Duration::from_millis(12);

/// The rest of the cookies of an import, waiting for their turn. The event
/// loop's pump hands them on when the job is due ([`continue_cookies`]): a
/// portion that scheduled the next one through the event loop proxy would
/// not yield at all, as tao delivers every event sent while it handles one
/// in that same window message.
pub struct CookieJob {
    window: tao::window::WindowId,
    tab: Option<TabId>,
    cookies: Vec<super::Cookie>,
    from: usize,
    outcome: CookieReport,
    report: Report,
    done: ReportDone,
    due: std::time::Instant,
}

impl CookieJob {
    /// When the next portion is to be handed to the engine.
    pub fn due(&self) -> std::time::Instant {
        self.due
    }
}

/// Hands the engine the next portion of a waiting cookie job.
pub fn continue_cookies(app: &mut App, job: CookieJob) {
    let CookieJob {
        window,
        tab,
        cookies,
        from,
        outcome,
        report,
        done,
        ..
    } = job;
    put_portion(app, window, tab, cookies, from, outcome, report, done);
}

/// Says what came of an import, once its cookies are in.
pub type ReportDone = Box<dyn FnOnce(&mut App, Report) + Send>;

/// Hands the cookies an import read to the web engine, through the view of
/// `tab` in `window` (the page that asked: its engine profile is the one of
/// ordinary tabs), a portion per turn of the event loop so that the window
/// keeps responding, and gives `done` the report with what came of them.
/// Tells the pages of every window which stage the import has reached
/// (`migration.progress`), for the settings page's progress line.
fn announce_progress(app: &mut App, stage: &'static str) {
    for win in app.windows.values() {
        win.broadcast_page_event("migration.progress", &json!({ "stage": stage }));
    }
}

#[cfg(any(windows, test))]
fn normalized_same_site(same_site: super::SameSite, secure: bool) -> super::SameSite {
    match same_site {
        super::SameSite::Strict => super::SameSite::Strict,
        super::SameSite::None if secure => super::SameSite::None,
        _ => super::SameSite::Lax,
    }
}

#[cfg(any(windows, test))]
fn same_stored_cookie(cookie: &super::Cookie, stored: &crate::webview::host::StoredCookie) -> bool {
    let path = if cookie.path.starts_with('/') {
        cookie.path.as_str()
    } else {
        "/"
    };
    let same_expiry = match (
        cookie.expires_unix_s,
        stored.is_session,
        stored.expires_unix_s,
    ) {
        (None, true, _) => true,
        (Some(a), false, Some(b)) => (a - b).abs() <= 2,
        _ => false,
    };
    stored.domain.eq_ignore_ascii_case(&cookie.host)
        && stored.name == cookie.name
        && stored.path == path
        && stored.value == cookie.value
        && stored.secure == cookie.secure
        && stored.http_only == cookie.http_only
        && stored.same_site == normalized_same_site(cookie.same_site, cookie.secure)
        && same_expiry
}

#[cfg(any(windows, test))]
fn filter_fresh_cookies(
    mut cookies: Vec<super::Cookie>,
    existing: &[crate::webview::host::StoredCookie],
) -> (Vec<super::Cookie>, usize) {
    let mut by_key: HashMap<(String, &str, &str), Vec<&crate::webview::host::StoredCookie>> =
        HashMap::new();
    for stored in existing {
        by_key
            .entry((
                stored.domain.to_ascii_lowercase(),
                stored.name.as_str(),
                stored.path.as_str(),
            ))
            .or_default()
            .push(stored);
    }
    let mut fresh = Vec::with_capacity(cookies.len());
    let mut duplicates = 0usize;
    for mut cookie in cookies.drain(..) {
        let path = if cookie.path.starts_with('/') {
            cookie.path.as_str()
        } else {
            "/"
        };
        let key = (cookie.host.to_ascii_lowercase(), cookie.name.as_str(), path);
        let is_dup = by_key.get(&key).is_some_and(|matches| {
            matches
                .iter()
                .any(|stored| same_stored_cookie(&cookie, stored))
        });
        if is_dup {
            zeroize::Zeroize::zeroize(&mut cookie.value);
            duplicates += 1;
        } else {
            fresh.push(cookie);
        }
    }
    (fresh, duplicates)
}

fn finish_cookies(app: &mut App, outcome: CookieReport, mut report: Report, done: ReportDone) {
    app.core.migration_running = false;
    tracing::info!(
        total = outcome.total,
        added = outcome.imported,
        duplicates = outcome.duplicates,
        skipped = outcome.skipped,
        unreadable = outcome.unreadable,
        app_bound = outcome.app_bound,
        "imported cookies"
    );
    report.cookies = Some(outcome);
    done(app, report);
}

pub fn put_cookies(
    app: &mut App,
    window: tao::window::WindowId,
    tab: Option<TabId>,
    imported: Imported,
    done: ReportDone,
) {
    let Imported {
        mut report,
        cookies,
    } = imported;
    let Some(read) = cookies else {
        return done(app, report);
    };
    let mut outcome = CookieReport::default();
    match read {
        Err(err) => {
            outcome.error = Some(err.code().to_string());
            report.cookies = Some(outcome);
            done(app, report)
        }
        Ok(set) => {
            outcome.total = set.total;
            outcome.duplicates = set.duplicates;
            outcome.app_bound = set.app_bound;
            outcome.unreadable = set.unreadable;
            outcome.skipped = set.skipped;
            outcome.expired = set.expired;
            outcome.partitioned = set.partitioned;
            outcome.malformed = set.malformed;
            outcome.truncated = set.truncated;
            // The import is not over until its cookies are in: no other
            // starts meanwhile.
            app.core.migration_running = true;
            announce_progress(app, "signing_in");
            #[cfg(windows)]
            if !set.cookies.is_empty() {
                if let Some(view) = app
                    .windows
                    .get(&window)
                    .filter(|win| !win.private)
                    .and_then(|win| ordinary_view(win, tab))
                {
                    let events = app.core.events.clone();
                    let mut cookies_to_write = set.cookies;
                    let mut done_slot = Some(done);
                    view.read_cookies("", move |existing| {
                        let Some(done) = done_slot.take() else {
                            return;
                        };
                        let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                            if let Ok(mut existing) = existing {
                                let (fresh, duplicates) =
                                    filter_fresh_cookies(cookies_to_write, &existing);
                                outcome.duplicates += duplicates;
                                for item in &mut existing {
                                    zeroize::Zeroize::zeroize(&mut item.value);
                                }
                                cookies_to_write = fresh;
                            }
                            if cookies_to_write.is_empty() {
                                finish_cookies(app, outcome, report, done);
                            } else {
                                put_portion(
                                    app,
                                    window,
                                    tab,
                                    cookies_to_write,
                                    0,
                                    outcome,
                                    report,
                                    done,
                                );
                            }
                        })));
                    });
                    return;
                }
            }
            put_portion(app, window, tab, set.cookies, 0, outcome, report, done);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn put_portion(
    app: &mut App,
    window: tao::window::WindowId,
    tab: Option<TabId>,
    mut cookies: Vec<super::Cookie>,
    from: usize,
    mut outcome: CookieReport,
    report: Report,
    done: ReportDone,
) {
    let end = (from + COOKIES_PER_TURN).min(cookies.len());
    let view = app
        .windows
        .get(&window)
        .filter(|win| !win.private)
        .and_then(|win| ordinary_view(win, tab));
    let result = view.map(|view| view.add_cookies(&cookies[from..end]));
    for cookie in &mut cookies[from..end] {
        zeroize::Zeroize::zeroize(&mut cookie.value);
    }
    match result {
        Some(Some((added, refused))) => {
            outcome.imported += added;
            outcome.skipped += refused;
            outcome.malformed += refused;
        }
        Some(None) => {
            for cookie in &mut cookies[end..] {
                zeroize::Zeroize::zeroize(&mut cookie.value);
            }
            outcome.unsupported = true;
            return finish_cookies(app, outcome, report, done);
        }
        None => {
            for cookie in &mut cookies[end..] {
                zeroize::Zeroize::zeroize(&mut cookie.value);
            }
            // The window or its ordinary tabs are gone.
            if outcome.imported == 0 {
                outcome.error = Some("migration_cookies_no_view".into());
            } else {
                let left = cookies.len() - from;
                outcome.skipped += left;
                outcome.malformed += left;
            }
            return finish_cookies(app, outcome, report, done);
        }
    }
    if end >= cookies.len() {
        #[cfg(windows)]
        if outcome.imported > 0 {
            if let Some(view) = app
                .windows
                .get(&window)
                .filter(|win| !win.private)
                .and_then(|win| ordinary_view(win, tab))
            {
                let events = app.core.events.clone();
                let mut done_slot = Some(done);
                view.read_cookies("", move |verified| {
                    let Some(done) = done_slot.take() else {
                        return;
                    };
                    let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                        match verified {
                            Ok(mut stored) => {
                                tracing::debug!(
                                    stored_count = stored.len(),
                                    imported = outcome.imported,
                                    "verified WebView2 cookie store flush"
                                );
                                for item in &mut stored {
                                    zeroize::Zeroize::zeroize(&mut item.value);
                                }
                            }
                            Err(err) => {
                                tracing::warn!(%err, "could not verify WebView2 cookie store flush");
                            }
                        }
                        finish_cookies(app, outcome, report, done);
                    })));
                });
                return;
            }
        }
        return finish_cookies(app, outcome, report, done);
    }
    // The rest waits for a later turn of the event loop (should the loop
    // end first, so does the page that waits).
    app.core.cookie_job = Some(CookieJob {
        window,
        tab,
        cookies,
        from: end,
        outcome,
        report,
        done,
        due: std::time::Instant::now() + COOKIE_TURN_GAP,
    });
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

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> Source {
        Source {
            family: Family::Chromium,
            browser: "Google Chrome",
            short: "Chrome",
            profile: "Default".into(),
            sole: true,
            dir: std::path::PathBuf::from("/profile"),
            bookmarks: None,
            bookmarks_encrypted: false,
            history: None,
            cookies: None,
            cookies_app_bound: false,
            last_used: 0.0,
            local_state: None,
            preferences: Vec::new(),
            session: None,
        }
    }

    #[test]
    fn finish_report_passes_a_successful_write_through_unchanged() {
        let report = Report {
            browser: "Google Chrome".into(),
            profile: "Default".into(),
            bookmarks: Some(BookmarkReport::default()),
            history: None,
            cookies: None,
            tabs: None,
        };
        let out = finish_report(
            &source(),
            Options::default(),
            Language::English,
            Ok(report.clone()),
        );
        assert_eq!(out, report);
    }

    #[test]
    fn finish_report_on_a_write_failure_still_names_the_parts_asked_for() {
        let options = Options {
            bookmarks: true,
            history: true,
            cookies: true,
            tabs: false,
        };
        let err = ImportError::Storage(crate::storage::Error::Invalid("disk full".into()));
        let code = err.code().to_string();
        let out = finish_report(&source(), options, Language::English, Err(err));
        // Cookies are not part of this storage at all: never filled in
        // here, whatever failed. The caller adds them back separately
        // from what it already read, regardless of this report.
        assert_eq!(out.cookies, None);
        assert_eq!(out.browser, "Google Chrome");
        assert_eq!(out.profile, "Default");
        assert_eq!(out.bookmarks.unwrap().error, Some(code.clone()));
        assert_eq!(out.history.unwrap().error, Some(code));
    }

    #[test]
    fn finish_report_on_a_write_failure_leaves_out_parts_not_asked_for() {
        let options = Options {
            bookmarks: true,
            history: false,
            cookies: false,
            tabs: false,
        };
        let out = finish_report(
            &source(),
            options,
            Language::English,
            Err(ImportError::NothingChosen),
        );
        assert!(out.bookmarks.is_some());
        assert!(out.history.is_none());
    }

    #[test]
    fn same_stored_cookie_matches_identical_and_detects_changed_value_or_attrs() {
        let cookie = super::super::Cookie {
            host: ".example.com".into(),
            name: "SID".into(),
            value: "secret".into(),
            path: "/".into(),
            expires_unix_s: Some(2_000_000_000),
            secure: true,
            http_only: true,
            same_site: super::super::SameSite::Unspecified,
        };
        let stored = crate::webview::host::StoredCookie {
            name: "SID".into(),
            value: "secret".into(),
            domain: ".EXAMPLE.COM".into(),
            path: "/".into(),
            expires_unix_s: Some(2_000_000_001),
            is_session: false,
            secure: true,
            http_only: true,
            same_site: super::super::SameSite::Lax,
        };
        assert!(same_stored_cookie(&cookie, &stored));

        let changed_value = crate::webview::host::StoredCookie {
            value: "rotated".into(),
            ..stored.clone()
        };
        assert!(!same_stored_cookie(&cookie, &changed_value));

        let changed_session = crate::webview::host::StoredCookie {
            is_session: true,
            expires_unix_s: None,
            ..stored
        };
        assert!(!same_stored_cookie(&cookie, &changed_session));
    }

    #[test]
    fn filter_fresh_cookies_deduplicates_case_insensitively_and_keeps_updates() {
        let same = super::super::Cookie {
            host: ".example.com".into(),
            name: "SID".into(),
            value: "secret".into(),
            path: "relative-normalized".into(),
            expires_unix_s: Some(2_000_000_000),
            secure: true,
            http_only: true,
            same_site: super::super::SameSite::Unspecified,
        };
        let rotated = super::super::Cookie {
            value: "rotated".into(),
            ..same.clone()
        };
        let other_path = super::super::Cookie {
            path: "/app".into(),
            ..same.clone()
        };
        let existing = [crate::webview::host::StoredCookie {
            name: "SID".into(),
            value: "secret".into(),
            domain: ".EXAMPLE.COM".into(),
            path: "/".into(),
            expires_unix_s: Some(2_000_000_001),
            is_session: false,
            secure: true,
            http_only: true,
            same_site: super::super::SameSite::Lax,
        }];
        let (fresh, duplicates) = filter_fresh_cookies(vec![same, rotated, other_path], &existing);
        assert_eq!(duplicates, 1);
        assert_eq!(fresh.len(), 2);
        assert_eq!(fresh[0].value, "rotated");
        assert_eq!(fresh[1].path, "/app");
    }
}
