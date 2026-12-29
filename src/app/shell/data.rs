//! Browsing data held by the web engine, across the stores of a profile.
//!
//! A profile keeps cookies, cache and site storage in one main store (the
//! `default` network context) and in one separate store per proxy that tabs
//! were bound to (`proxy:<id>`). Each store is a WebView2 user data folder.
//!
//! The engine can clear a store only while it has it open, kind by kind. A
//! store that no tab uses cannot be opened just to be cleared, so it is
//! removed as a whole - and only when that was asked for.

use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    path::PathBuf,
    rc::Rc,
    sync::{mpsc, OnceLock},
    time::{Duration, Instant},
};

use serde_json::json;
use tao::window::WindowId;

use super::{state::Responder, App, Core};
use crate::{
    browser::window::BrowserWindow,
    tabs::DEFAULT_CONTEXT,
    ui::ipc::{CmdError, CmdResult},
    webview::host::{ContentView, DataKinds},
};

/// Longest the browser waits for the engine while it is closing.
const EXIT_CLEAR_BUDGET: Duration = Duration::from_secs(4);

fn context_of(proxy_id: i64) -> String {
    format!("proxy:{proxy_id}")
}

/// Removes store folders, unlinking symlinks directly without following their
/// targets. Returns how many are gone and how many could not be removed
/// (typically because the engine still has files open).
pub fn remove_folders(folders: &[PathBuf]) -> (usize, usize) {
    let (mut removed, mut failed) = (0, 0);
    for folder in folders {
        let outcome = match std::fs::symlink_metadata(folder) {
            Ok(meta) if meta.file_type().is_symlink() => {
                std::fs::remove_file(folder).or_else(|_| std::fs::remove_dir(folder))
            }
            Ok(_) => std::fs::remove_dir_all(folder),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(err) => Err(err),
        };
        match outcome {
            Ok(()) => removed += 1,
            Err(err) => {
                tracing::warn!(folder = %folder.display(), %err, "cannot remove a storage folder");
                failed += 1;
            }
        }
    }
    (removed, failed)
}

/// Serializes background storage-folder deletion onto a single named worker
/// thread (`velocity-data-gc`) so repeated deletes/clears never spawn
/// unbounded OS threads and every outcome (including errors) is logged.
fn enqueue_folder_removal(
    folders: Vec<PathBuf>,
    what: &'static str,
    on_done: impl FnOnce(usize, usize) + Send + 'static,
) {
    type Job = Box<dyn FnOnce(bool) + Send + 'static>;
    static WORKER: OnceLock<Option<mpsc::Sender<Job>>> = OnceLock::new();

    let count = folders.len();
    let sender = WORKER.get_or_init(|| {
        let (tx, rx) = mpsc::channel::<Job>();
        match std::thread::Builder::new()
            .name("velocity-data-gc".into())
            .spawn(move || {
                while let Ok(job) = rx.recv() {
                    if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| job(true))).is_err()
                    {
                        tracing::error!("storage cleanup job panicked");
                    }
                }
            }) {
            Ok(_) => Some(tx),
            Err(err) => {
                tracing::warn!(%err, "cannot start storage cleanup worker thread");
                None
            }
        }
    });
    let Some(tx) = sender else {
        tracing::warn!(what, count, "storage cleanup worker unavailable");
        on_done(0, count);
        return;
    };
    let job: Job = Box::new(move |run| {
        if !run {
            on_done(0, count);
            return;
        }
        let (removed, failed) = remove_folders(&folders);
        if failed > 0 {
            tracing::warn!(
                what,
                removed,
                failed,
                "some storage folders could not be removed"
            );
        } else {
            tracing::info!(what, removed, "removed unused storage folders");
        }
        on_done(removed, failed);
    });
    if let Err(mpsc::SendError(job)) = tx.send(job) {
        tracing::error!(what, count, "storage cleanup worker stopped");
        job(false);
    }
}

/// Decides which separate stores are removed when the browser starts:
/// those whose proxy no longer exists, and all of them when cookies are to
/// be cleared on exit (a store that was not open at exit could not be
/// cleared then).
pub fn stores_to_sweep(
    stores: Vec<(i64, PathBuf)>,
    existing_proxies: &HashSet<i64>,
    clear_cookies_on_exit: bool,
) -> Vec<PathBuf> {
    stores
        .into_iter()
        .filter(|(id, _)| clear_cookies_on_exit || !existing_proxies.contains(id))
        .map(|(_, folder)| folder)
        .collect()
}

impl Core {
    /// No notification or in-memory deletion until the worker has committed.
    pub fn clear_records(
        &self,
        history: bool,
        downloads: bool,
        private: bool,
        done: impl FnOnce(&mut App, Result<(), CmdError>) + Send + 'static,
    ) {
        let epoch = self.history_epoch.clone();
        self.db_then(
            move |conn| epoch.clear_records(conn, history, downloads, private),
            move |app, result| {
                let result = result.map_err(CmdError::from).map(|serial| {
                    if let Some(serial) = serial {
                        app.core.history_epoch.acknowledge(serial);
                        app.core.metrics.clear_navigations();
                        app.on_history_cleared();
                    }
                    if downloads {
                        app.core
                            .queue(super::state::AppAction::DownloadsChanged { private });
                    }
                });
                done(app, result);
            },
        );
    }

    /// Separate stores of proxy-bound tabs that no open tab uses right now.
    pub fn unused_proxy_stores(&self) -> Vec<(i64, PathBuf)> {
        self.profile_paths
            .proxy_stores()
            .into_iter()
            .filter(|(id, _)| {
                self.contexts
                    .get(&context_of(*id))
                    .is_none_or(|context| context.live_views() == 0)
            })
            .collect()
    }

    /// How many separate stores have open tabs.
    pub fn open_proxy_stores(&self) -> usize {
        self.contexts
            .values()
            .filter(|context| context.name != DEFAULT_CONTEXT && context.live_views() > 0)
            .count()
    }

    /// Forgets the idle network contexts of these stores and returns their
    /// folders, ready to be removed. A store with open tabs is left alone:
    /// its folder is in use.
    fn release_proxy_stores(&mut self, stores: Vec<(i64, PathBuf)>) -> Vec<PathBuf> {
        stores
            .into_iter()
            .filter_map(|(id, folder)| {
                let name = context_of(id);
                if self
                    .contexts
                    .get(&name)
                    .is_some_and(|context| context.live_views() > 0)
                {
                    return None;
                }
                // Dropping the context lets go of its engine environment; a
                // later tab for this proxy starts a fresh one.
                self.contexts.remove(&name);
                self.windowed_extensions.remove(&name);
                Some(folder)
            })
            .collect()
    }

    /// Removes the separate storage of proxies that were deleted. A store
    /// that still has open tabs stays until the next start, when
    /// [`Core::sweep_proxy_stores`] removes it; the proxy's id is never given
    /// to another proxy, so nothing can pick the store up in between.
    pub fn remove_proxy_stores(&mut self, ids: &[i64]) {
        if ids.is_empty() {
            return;
        }
        let stores = self
            .profile_paths
            .proxy_stores()
            .into_iter()
            .filter(|(id, _)| ids.contains(id))
            .collect();
        let folders = self.release_proxy_stores(stores);
        if !folders.is_empty() {
            enqueue_folder_removal(folders, "deleted proxy stores", |_, _| {});
        }
    }

    /// Start-up housekeeping of the separate stores (see
    /// [`stores_to_sweep`]). Runs before any tab exists, off the UI thread.
    pub fn sweep_proxy_stores(&self) {
        let stores = self.profile_paths.proxy_stores();
        if stores.is_empty() {
            return;
        }
        let existing: HashSet<i64> = self
            .proxy
            .profiles()
            .iter()
            .map(|profile| profile.id)
            .collect();
        let folders = stores_to_sweep(stores, &existing, self.settings.clear_on_exit.cookies);
        if folders.is_empty() {
            return;
        }
        enqueue_folder_removal(folders, "unused proxy stores", |_, _| {});
    }
}

/// One view per separate store that has open tabs in a regular window. (A
/// private window's views belong to the store's temporary private profile,
/// not to the data that is kept.)
fn views_of_open_stores(windows: &HashMap<WindowId, BrowserWindow>) -> Vec<&ContentView> {
    let mut seen = HashSet::new();
    let mut views = Vec::new();
    for win in windows.values().filter(|win| !win.private) {
        for (tab_id, view) in win.views() {
            let Some(tab) = win.strip.get(*tab_id) else {
                continue;
            };
            if tab.context != DEFAULT_CONTEXT && seen.insert(tab.context.as_str()) {
                views.push(view);
            }
        }
    }
    views
}

/// Collects the outcomes of several engine requests and runs `finish` once
/// with the errors when the last one has answered.
struct ClearJob {
    left: usize,
    errors: Vec<String>,
    finish: Option<Box<dyn FnOnce(Vec<String>)>>,
}

impl ClearJob {
    fn settle(job: &Rc<RefCell<ClearJob>>, result: Result<(), String>) {
        let finished = {
            let mut job = job.borrow_mut();
            if job.finish.is_none() {
                return;
            }
            if let Err(err) = result {
                job.errors.push(err);
            }
            job.left = job.left.saturating_sub(1);
            if job.left == 0 {
                job.finish
                    .take()
                    .map(|finish| (finish, std::mem::take(&mut job.errors)))
            } else {
                None
            }
        };
        if let Some((finish, errors)) = finished {
            finish(errors);
        }
    }
}

impl App {
    /// Clears engine-held browsing data on behalf of `window`.
    ///
    /// `kinds` are cleared in every store that is open: the main one and
    /// that of each proxy with open tabs. With `unused_stores`, the separate
    /// stores no tab uses are removed as a whole. A private window only
    /// clears its own temporary data.
    pub fn clear_engine_data(
        &mut self,
        window: WindowId,
        kinds: DataKinds,
        unused_stores: bool,
        responder: Responder,
    ) {
        self.clear_engine_data_then(window, kinds, unused_stores, move |result| {
            responder.send(result)
        });
    }

    /// [`App::clear_engine_data`] with the outcome handed to `done` (which
    /// may run on another thread).
    pub fn clear_engine_data_then(
        &mut self,
        window: WindowId,
        kinds: DataKinds,
        unused_stores: bool,
        done: impl FnOnce(CmdResult) + Send + 'static,
    ) {
        let Some(origin) = self.windows.get(&window) else {
            done(Err(CmdError::internal("the window is gone")));
            return;
        };
        let private = origin.private;
        let (folders, busy) = if unused_stores && !private {
            let stores = self.core.unused_proxy_stores();
            let wanted = stores.len();
            let folders = self.core.release_proxy_stores(stores);
            let busy = wanted - folders.len();
            (folders, busy)
        } else {
            (Vec::new(), 0)
        };
        let views = if kinds.any() && !private {
            views_of_open_stores(&self.windows)
        } else {
            Vec::new()
        };
        let stores_cleared = usize::from(kinds.any()) + views.len();
        let finish = move |errors: Vec<String>| {
            let answer = move |removed: usize, failed: usize| {
                if errors.is_empty() {
                    done(Ok(json!({
                        "cleared": true,
                        "stores_cleared": stores_cleared,
                        "stores_removed": removed,
                        "stores_failed": failed + busy,
                    })));
                } else {
                    tracing::warn!(errors = ?errors, "clearing browsing data failed");
                    done(Err(CmdError::new("clear_failed", errors.join("; "))));
                }
            };
            if folders.is_empty() {
                answer(0, 0);
            } else {
                // Removing a store can take a while; keep it off the UI thread.
                enqueue_folder_removal(folders, "cleared unused proxy stores", answer);
            }
        };
        if stores_cleared == 0 {
            finish(Vec::new());
            return;
        }
        let job = Rc::new(RefCell::new(ClearJob {
            left: stores_cleared,
            errors: Vec::new(),
            finish: Some(Box::new(finish)),
        }));
        let settle = |job: &Rc<RefCell<ClearJob>>| {
            let job = job.clone();
            move |result| ClearJob::settle(&job, result)
        };
        origin
            .chrome_view()
            .clear_browsing_data(kinds, settle(&job));
        for view in views {
            view.clear_browsing_data(kinds, settle(&job));
        }
    }
}

/// Clears cookies and/or the cache while the browser is closing, in every
/// store that is open, and removes the separate stores that are not (they
/// cannot be cleared kind by kind). Waits for the engine, briefly, because
/// the windows are destroyed right after.
pub fn clear_at_exit(
    core: &mut Core,
    windows: &HashMap<WindowId, BrowserWindow>,
    cookies: bool,
    cache: bool,
) {
    let kinds = DataKinds {
        cookies,
        cache,
        site_storage: cookies,
        ..DataKinds::default()
    };
    let deadline = Instant::now() + EXIT_CLEAR_BUDGET;
    let left = || deadline.saturating_duration_since(Instant::now());
    // Every window's `chrome_view()` lives in `core.default_context()` (even
    // private windows), so any remaining window can clear the default store.
    match pick_default_store_window(windows) {
        Some(win) => win
            .chrome_view()
            .clear_browsing_data_blocking(kinds, left()),
        None => tracing::warn!(
            "clear-on-exit could not reach the default store: no window was open to clear it through"
        ),
    }
    for view in views_of_open_stores(windows) {
        view.clear_browsing_data_blocking(kinds, left());
    }
    if cookies {
        let stores = core.unused_proxy_stores();
        let folders = core.release_proxy_stores(stores);
        // Whatever cannot be removed now is removed when the browser starts.
        remove_folders(&folders);
    }
}

fn pick_default_store_window(windows: &HashMap<WindowId, BrowserWindow>) -> Option<&BrowserWindow> {
    pick_default_store_entry(windows.iter().map(|(id, win)| (*id, win.private)))
        .and_then(|id| windows.get(&id))
}

fn pick_default_store_entry<T: Copy>(entries: impl IntoIterator<Item = (T, bool)>) -> Option<T> {
    let mut fallback = None;
    for (id, private) in entries {
        if !private {
            return Some(id);
        }
        if fallback.is_none() {
            fallback = Some(id);
        }
    }
    fallback
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn start_up_sweep_removes_orphans_and_follows_the_exit_setting() {
        let stores = || {
            vec![
                (3, PathBuf::from("proxy-3")),
                (7, PathBuf::from("proxy-7")),
                (9, PathBuf::from("proxy-9")),
            ]
        };
        let existing: HashSet<i64> = [3, 9].into_iter().collect();
        // Proxy 7 was deleted: its store goes, the others stay.
        assert_eq!(
            stores_to_sweep(stores(), &existing, false),
            vec![PathBuf::from("proxy-7")]
        );
        // Cookies are cleared on exit: no separate store survives a restart.
        assert_eq!(stores_to_sweep(stores(), &existing, true).len(), 3);
        assert!(stores_to_sweep(Vec::new(), &existing, true).is_empty());
        assert_eq!(stores_to_sweep(stores(), &HashSet::new(), false).len(), 3);
        assert_eq!(remove_folders(&[]), (0, 0));
    }

    #[test]
    fn removing_folders_counts_missing_ones_as_gone() {
        let root = std::env::temp_dir().join(format!(
            "velocity-data-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let store = root.join("proxy-5");
        std::fs::create_dir_all(store.join("EBWebView").join("Default")).unwrap();
        std::fs::write(
            store.join("EBWebView").join("Default").join("Cookies"),
            b"x",
        )
        .unwrap();
        let missing = root.join("proxy-6");
        assert_eq!(remove_folders(&[store.clone(), missing]), (2, 0));
        assert!(!store.exists());
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn clear_job_finishes_once_with_every_error() {
        let seen = Rc::new(RefCell::new(Vec::new()));
        let sink = seen.clone();
        let job = Rc::new(RefCell::new(ClearJob {
            left: 3,
            errors: Vec::new(),
            finish: Some(Box::new(move |errors| sink.borrow_mut().push(errors))),
        }));
        ClearJob::settle(&job, Ok(()));
        ClearJob::settle(&job, Err("store b".into()));
        assert!(
            seen.borrow().is_empty(),
            "not finished before the last answer"
        );
        ClearJob::settle(&job, Err("store c".into()));
        // A late duplicate answer changes nothing and retains no errors.
        ClearJob::settle(&job, Err("late error".into()));
        assert!(job.borrow().errors.is_empty());
        assert_eq!(
            *seen.borrow(),
            vec![vec!["store b".to_string(), "store c".to_string()]]
        );
    }

    #[test]
    fn default_store_clear_falls_back_to_private_window_when_no_regular_window_remains() {
        assert_eq!(pick_default_store_entry([(2u32, true)]), Some(2));
        assert_eq!(
            pick_default_store_entry([(2u32, true), (1u32, false)]),
            Some(1)
        );
        assert_eq!(
            pick_default_store_entry(std::iter::empty::<(u32, bool)>()),
            None
        );
    }

    #[test]
    fn enqueue_folder_removal_deletes_dirs_and_invokes_callback() {
        let dir = tempfile::tempdir().unwrap();
        let store = dir.path().join("proxy-42");
        std::fs::create_dir_all(&store).unwrap();
        std::fs::write(store.join("Cookies"), b"x").unwrap();

        let (tx, rx) = mpsc::channel();
        enqueue_folder_removal(vec![store.clone()], "unit test", move |removed, failed| {
            let _ = tx.send((removed, failed));
        });
        assert_eq!(rx.recv_timeout(Duration::from_secs(5)).unwrap(), (1, 0));
        assert!(!store.exists());
    }

    #[cfg(unix)]
    #[test]
    fn remove_folders_unlinks_symlink_without_touching_target() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("keep");
        std::fs::create_dir_all(&target).unwrap();
        std::fs::write(target.join("file"), b"precious").unwrap();
        let link = dir.path().join("proxy-symlink");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert_eq!(remove_folders(&[link.clone()]), (1, 0));
        assert!(std::fs::symlink_metadata(&link).is_err());
        assert_eq!(std::fs::read(target.join("file")).unwrap(), b"precious");
    }

    #[test]
    fn remove_folders_counts_file_collision_without_aborting_batch() {
        let dir = tempfile::tempdir().unwrap();
        let real_dir = dir.path().join("proxy-1");
        let file_instead = dir.path().join("proxy-2");
        std::fs::create_dir_all(&real_dir).unwrap();
        std::fs::write(&file_instead, b"not a directory").unwrap();

        assert_eq!(
            remove_folders(&[file_instead.clone(), real_dir.clone()]),
            (1, 1)
        );
        assert!(!real_dir.exists());
        assert!(file_instead.is_file());
    }
}
