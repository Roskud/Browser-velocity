//! The extensions of one request context, carried out through Chromium's own
//! extensions page in that context (docs/CEF.md, "Подключение расширений").
//!
//! CEF 158 has no call that installs an extension into a context. Chromium's
//! `chrome://extensions` does, for the profile it is opened in, through
//! `chrome.developerPrivate`: a hidden Chrome-style page of that context is
//! opened, and what it is to do is said to it through the DevTools protocol.
//!
//! - An extension is installed as an unpacked one: `loadUnpacked` asks for
//!   its folder, and the page's folder dialog is answered with the folder
//!   the browser keeps it in - only while that install is asked, only for
//!   that page. Installed again from another folder, it is the same
//!   extension (its identifier comes from the key in its manifest).
//! - Unpacked extensions run only with the profile's developer mode on: it
//!   is set in every context that runs extensions, before anything else.
//! - Chromium confirms with the user every removal one extension or page
//!   asks of another. An extension may remove itself without that: a blank
//!   page of its own is opened, and it is asked there. The page is a file
//!   the browser writes into the extension's folder for the moment.
//! - What the engine has, and what it refused and why, is read back from
//!   the page: the report says what the engine did, never what was asked.

use std::{
    cell::{Cell, RefCell},
    collections::VecDeque,
    path::PathBuf,
    rc::Rc,
};

use serde_json::{json, Value};

use super::{
    context::Context,
    view::{ContentView, DownloadDecision, NetPolicy, Options, Owner, Pixels, ViewEvent},
};
use crate::extensions::{
    chromium::{
        evaluated, load_unpacked, outcome, parse_list, script, set_enabled, set_sites,
        EngineExtension, LIST, REMOVAL_DOCUMENT, REMOVE_SELF,
    },
    store::Wanted,
    sync::{self, Listed},
    EngineReport,
};

/// The engine ended a load before it was done (`net::ERR_ABORTED`).
const ERR_ABORTED: i32 = -3;
/// The engine could not find an extension file (`net::ERR_FILE_NOT_FOUND`).
const ERR_FILE_NOT_FOUND: i32 = -6;

/// Where the hidden pages are made: off every screen and one pixel large.
/// CEF shows a page of Chrome's runtime whatever its window was made as,
/// and one in sight would cover the browser's own.
const HIDDEN_BOUNDS: Pixels = Pixels {
    x: -32000,
    y: -32000,
    width: 1,
    height: 1,
};

/// The page that carries the orders out.
pub const MANAGER_URL: &str = "chrome://extensions/";

/// The preference without which unpacked extensions do not run.
pub const DEVELOPER_MODE: &str = "extensions.ui.developer_mode";

/// The page an extension removes itself from (written for the moment).
const REMOVAL_PAGE: &str = "velocity-removal.html";

/// The longest an order may take before it is given up on: the engine's
/// answer is then reported as missing.
const TIME_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// One thing the manager is doing.
enum Task {
    List,
    Remove(String),
    Install(Wanted),
    SetEnabled(String, bool),
    SetSites(String, Option<Vec<String>>),
    Report,
}

impl Task {
    fn name(&self) -> String {
        match self {
            Task::List => "list".into(),
            Task::Remove(id) => format!("remove {id}"),
            Task::Install(wanted) => {
                format!("install {} from {}", wanted.id, wanted.path.display())
            }
            Task::SetEnabled(id, on) => format!("set {id} enabled={on}"),
            Task::SetSites(id, sites) => format!("set {id} sites={sites:?}"),
            Task::Report => "report".into(),
        }
    }
}

thread_local! {
    /// Pages to close once the handler that decided it has returned.
    static TO_CLOSE: RefCell<Vec<(ContentView, bool)>> = RefCell::default();
}

/// Closes a page in a task of its own: never from inside one of its own
/// handlers, where the page is still in the middle of telling something.
fn close_later(view: ContentView) {
    schedule_close(view, false);
}

fn schedule_close(view: ContentView, manager: bool) {
    TO_CLOSE.with_borrow_mut(|pages| pages.push((view, manager)));
    super::on_main_thread(|| {
        let pages = TO_CLOSE.with_borrow_mut(std::mem::take);
        for (page, manager) in pages {
            if manager {
                super::view::retire_manager(page);
            } else {
                page.close();
            }
        }
    });
}

/// Who hears what the engine did.
type Done = Box<dyn FnOnce(EngineReport)>;

/// An order being carried out.
struct Job {
    view: RefCell<Option<ContentView>>,
    context: Rc<Context>,
    parent: isize,
    tasks: RefCell<VecDeque<Task>>,
    wanted: Vec<Wanted>,
    renew: Vec<String>,
    given_before: Vec<String>,
    report: RefCell<EngineReport>,
    done: RefCell<Option<Done>>,
    /// The folder the page's folder dialog is answered with now.
    folder: RefCell<Option<PathBuf>>,
    loaded: Cell<bool>,
    started: std::time::Instant,
    /// Each listed extension's folder and prior enabled state, as the engine
    /// loaded it.
    removal_paths: RefCell<std::collections::HashMap<String, (PathBuf, bool)>>,
    /// The removal under way.
    removal: RefCell<Option<Removal>>,
    /// The credentials the profile answers the browser's proxy with, and
    /// the page that gives them to the profile first (see `prime`).
    proxy_login: Option<(String, String)>,
    primer: RefCell<Option<ContentView>>,
    /// Whether the manager page has been opened (after priming if needed).
    opened: Cell<bool>,
    /// Extensions freshly installed during this job: if a post-install
    /// `SetSites` restriction fails, disable them rather than leaving them
    /// running unrestricted.
    just_installed: RefCell<std::collections::HashSet<String>>,
    /// Its number among the jobs of this run (see `JOBS`), and whether it
    /// has answered.
    number: u64,
    finished: Cell<bool>,
}

thread_local! {
    /// The jobs under way: kept here until they answer (their pages hold
    /// them only weakly), and reached by number at the time limit.
    static JOBS: RefCell<std::collections::HashMap<u64, Rc<Job>>> = RefCell::default();
    static NEXT_JOB: Cell<u64> = const { Cell::new(1) };
}

/// A page of an extension opened for it to remove itself.
struct Removal {
    id: String,
    view: ContentView,
    /// The page's file, and the folder if it was made for it.
    file: PathBuf,
    made_folder: Option<PathBuf>,
    was_enabled: bool,
    /// Whether `manifest.json` was present when opening the removal page.
    has_manifest: bool,
    asked: Cell<bool>,
    /// Loads of its page the engine ended before they were done (the
    /// extension starting again just then), tried again so far.
    retries: Cell<u8>,
}

impl Removal {
    /// Takes away what was written for the page.
    fn clean_up(&self) {
        let _ = std::fs::remove_file(&self.file);
        if let Some(folder) = &self.made_folder {
            let _ = std::fs::remove_dir(folder);
        }
    }
}

impl Drop for Removal {
    fn drop(&mut self) {
        self.clean_up();
    }
}

/// Carries out `order` in `context`, through a hidden page made in the
/// window `parent`. `done` gets what the engine did.
pub fn carry_out(
    parent: isize,
    context: Rc<Context>,
    wanted: Vec<Wanted>,
    renew: Vec<String>,
    given_before: Vec<String>,
    proxy_login: Option<(String, String)>,
    done: Done,
) {
    let job = Rc::new(Job {
        view: RefCell::new(None),
        context: context.clone(),
        parent,
        tasks: RefCell::new(VecDeque::from([Task::List])),
        wanted,
        renew,
        given_before,
        report: RefCell::new(EngineReport::default()),
        done: RefCell::new(Some(done)),
        folder: RefCell::new(None),
        loaded: Cell::new(false),
        started: std::time::Instant::now(),
        removal_paths: RefCell::default(),
        removal: RefCell::new(None),
        proxy_login,
        primer: RefCell::new(None),
        opened: Cell::new(false),
        just_installed: RefCell::default(),
        number: NEXT_JOB.replace(NEXT_JOB.get().wrapping_add(1).max(1)),
        finished: Cell::new(false),
    });
    let number = job.number;
    JOBS.with_borrow_mut(|jobs| jobs.insert(number, job.clone()));
    tracing::debug!(
        job = number,
        "extensions of a CEF profile: an order is carried out"
    );
    // An answer of the engine's that never comes - a page that is never
    // made or loaded, a DevTools call that is never answered - ends the
    // order at the time limit, reported as such.
    super::on_main_thread_after(TIME_LIMIT, move || {
        let job = JOBS.with_borrow(|jobs| jobs.get(&number).cloned());
        if let Some(job) = job {
            job.fail(format!(
                "the engine did not answer within {} s",
                TIME_LIMIT.as_secs()
            ));
        }
    });
    // JOBS owns the operation until completion or timeout. Never let a
    // pending context callback keep its own context alive through the job.
    let ready = Rc::downgrade(&job);
    context.when_ready(move |outcome| {
        let Some(ready) = ready.upgrade() else {
            return;
        };
        if ready.finished.get() {
            return;
        }
        if let Err(err) = outcome {
            return ready.fail(format!("the engine's profile is not ready: {err}"));
        }
        // Unpacked extensions run only in developer mode; without it the
        // engine would turn every one of them off.
        if let Err(err) = ready
            .context
            .set_preference(DEVELOPER_MODE, &Value::Bool(true))
        {
            return ready.fail(format!("the engine's developer mode is refused: {err}"));
        }
        ready.start();
    });
}

/// Whether `prime` settled with an error or succeeded (pure helper for unit tests).
fn primer_settled(event: &ViewEvent) -> Option<Result<(), &'static str>> {
    // The front door answers the primer with `204 No Content`, which the
    // engine reports as a navigation it aborted (ERR_ABORTED): the
    // credentials went with the request all the same.
    const ERR_ABORTED: i32 = -3;
    match event {
        ViewEvent::Loaded(_)
        | ViewEvent::LoadFailed {
            code: ERR_ABORTED, ..
        } => Some(Ok(())),
        ViewEvent::LoadFailed { .. } => Some(Err("load failed")),
        ViewEvent::CreateFailed(_) => Some(Err("create failed")),
        ViewEvent::Closed => Some(Err("closed")),
        _ => None,
    }
}

/// Whether an extension's enabled state must be restored to `false` after a
/// failed removal (only when it was originally disabled and temporarily
/// enabled to host its removal page).
fn should_restore_disabled(was_enabled: bool, outcome: &Result<(), String>) -> bool {
    !was_enabled && outcome.is_err()
}

/// Whether a failed removal-page load should be retried: `ERR_ABORTED` always
/// (extension restarting), and `ERR_FILE_NOT_FOUND` when a disabled extension
/// whose `manifest.json` is still on disk was just re-enabled and Chromium may
/// not have finished bringing up its extension URL loader yet.
fn removal_page_should_retry(
    code: i32,
    has_manifest: bool,
    was_enabled: bool,
    asked: bool,
    retries: u8,
) -> bool {
    if asked || retries >= 3 {
        return false;
    }
    code == ERR_ABORTED || (code == ERR_FILE_NOT_FOUND && !was_enabled && has_manifest)
}

/// Drops queued post-install `SetSites` / `SetEnabled` tasks belonging to a
/// failed install so we do not issue doomed DevTools calls against it.
fn skip_tasks_for_failed_install(tasks: &mut VecDeque<Task>, failed_id: &str) {
    tasks.retain(|task| match task {
        Task::SetSites(id, _) | Task::SetEnabled(id, _) => id != failed_id,
        _ => true,
    });
}

/// Queues `SetEnabled(id, false)` at the front unless an identical disable is
/// already pending in `tasks`.
fn queue_disable_rollback(tasks: &mut VecDeque<Task>, id: String) {
    let already_disabling = tasks
        .iter()
        .any(|t| matches!(t, Task::SetEnabled(tid, false) if tid == &id));
    if !already_disabling {
        tasks.push_front(Task::SetEnabled(id, false));
    }
}

impl Job {
    /// Primes the profile's proxy credentials first when needed, opening the
    /// manager page only once priming has settled so service workers do not
    /// race `407` authentication.
    fn start(self: &Rc<Self>) {
        if self.finished.get() {
            return;
        }
        if self.proxy_login.is_some() {
            self.prime();
        } else {
            self.open();
        }
    }

    /// Gives the profile the credentials it answers the browser's proxy
    /// with, before its extensions ask it for anything. Chromium answers a
    /// proxy from what it was told for the profile; an extension's service
    /// worker has no page to tell it, and until a page of the profile has,
    /// what it sends is refused (never sent any other way). A hidden page
    /// loads the front door's own address, which the front door answers
    /// itself: nothing goes out.
    fn prime(self: &Rc<Self>) {
        let Some(login) = self.proxy_login.clone() else {
            self.open();
            return;
        };
        let events = Rc::downgrade(self);
        let settled = Cell::new(false);
        let owner = Owner {
            events: Box::new(move |event| {
                let Some(outcome) = primer_settled(&event) else {
                    return;
                };
                // Once: the page closing after it settled says nothing.
                if settled.replace(true) {
                    return;
                }
                if let Err(why) = outcome {
                    tracing::warn!(why, "proxy primer page for CEF extensions did not load");
                }
                if let Some(job) = events.upgrade() {
                    if let Some(primer) = job.primer.borrow_mut().take() {
                        close_later(primer);
                    }
                    job.open();
                }
            }),
            download_path: Box::new(|_| DownloadDecision::Refuse),
            navigation: Box::new(|request| request.url == crate::proxy::front::PRIMER_URL),
            shortcuts: Box::new(|_| false),
            net: std::sync::Arc::new(NetPolicy {
                proxy_login: Some(login),
                ..NetPolicy::default()
            }),
            adopt_popup: None,
        };
        let view = ContentView::create_with(
            self.parent,
            HIDDEN_BOUNDS,
            crate::proxy::front::PRIMER_URL,
            &self.context,
            owner,
            Options {
                visible: false,
                ..Options::default()
            },
        );
        if self.opened.get() || self.finished.get() {
            close_later(view);
        } else {
            *self.primer.borrow_mut() = Some(view);
        }
    }

    fn open(self: &Rc<Self>) {
        if self.finished.get() || self.opened.replace(true) {
            return;
        }
        let events = Rc::downgrade(self);
        let owner = Owner {
            events: Box::new(move |event| {
                if let Some(job) = events.upgrade() {
                    job.on_event(event);
                }
            }),
            download_path: Box::new(|_| DownloadDecision::Refuse),
            // The manager page and nothing else.
            navigation: Box::new(|request| request.url.starts_with(MANAGER_URL)),
            shortcuts: Box::new(|_| false),
            net: std::sync::Arc::new(NetPolicy::default()),
            adopt_popup: None,
        };
        let view = ContentView::create_with(
            self.parent,
            HIDDEN_BOUNDS,
            MANAGER_URL,
            &self.context,
            owner,
            Options {
                chrome_style: true,
                visible: false,
                ..Options::default()
            },
        );
        *self.view.borrow_mut() = Some(view);
    }

    fn on_event(self: &Rc<Self>, event: ViewEvent) {
        if self.finished.get() {
            return;
        }
        match &event {
            ViewEvent::Created
            | ViewEvent::Loaded(_)
            | ViewEvent::CreateFailed(_)
            | ViewEvent::LoadFailed { .. }
            | ViewEvent::RendererGone { .. }
            | ViewEvent::FileDialog { .. }
            | ViewEvent::Closed => tracing::debug!(
                job = self.number,
                ?event,
                "extensions of a CEF profile: the manager page"
            ),
            _ => {}
        }
        match event {
            ViewEvent::Loaded(_) if !self.loaded.replace(true) => self.next(),
            ViewEvent::CreateFailed(err) => self.fail(format!("the manager page: {err}")),
            ViewEvent::LoadFailed { text, .. } if !self.loaded.get() => {
                self.fail(format!("the manager page did not load: {text}"))
            }
            ViewEvent::RendererGone { text, .. } => {
                self.fail(format!("the manager page ended: {text}"))
            }
            // Only the folder of the install asked now; any other dialog
            // of the page is refused.
            ViewEvent::FileDialog { id, .. } => {
                let folder = self.folder.borrow_mut().take();
                if let Some(view) = self.view.borrow().as_ref() {
                    view.choose_files(id, folder.map(|folder| vec![folder]));
                }
            }
            _ => {}
        }
    }

    fn evaluate(
        self: &Rc<Self>,
        expression: String,
        then: impl FnOnce(&Rc<Self>, Result<Value, String>) + 'static,
    ) {
        let Some(view) = self.view.borrow().clone() else {
            if !self.finished.get() {
                self.fail("the manager page is gone".into());
            }
            return;
        };
        let job = Rc::downgrade(self);
        let params = json!({
            "expression": expression,
            "awaitPromise": true,
            "returnByValue": true,
        })
        .to_string();
        view.devtools_call("Runtime.evaluate", &params, move |answer| {
            let Some(job) = job.upgrade().filter(|job| !job.finished.get()) else { return; };
            let answer = outcome(answer);
            if let Err(err) = &answer {
                tracing::debug!(job = job.number, %err, "extensions of a CEF profile: the page answered");
            }
            then(&job, answer);
        });
    }

    /// The next task, or the end.
    fn next(self: &Rc<Self>) {
        if self.finished.get() {
            return;
        }
        if self.started.elapsed() > TIME_LIMIT {
            return self.fail("the engine took too long".into());
        }
        let task = self.tasks.borrow_mut().pop_front();
        tracing::debug!(
            job = self.number,
            task = task.as_ref().map(Task::name),
            "extensions of a CEF profile: next"
        );
        match task {
            None => self.finish(),
            Some(Task::List) => self.evaluate(script(LIST), |job, answer| {
                match answer.and_then(|value| parse_list(&value)) {
                    Ok(list) => job.plan(&list),
                    Err(err) => job.fail(format!("the engine did not list its extensions: {err}")),
                }
            }),
            Some(Task::Install(wanted)) => {
                *self.folder.borrow_mut() = Some(wanted.path.clone());
                self.evaluate(load_unpacked(), move |job, answer| {
                    job.folder.borrow_mut().take();
                    match answer {
                        Ok(_) => {
                            job.just_installed.borrow_mut().insert(wanted.id.clone());
                        }
                        Err(err) => {
                            job.report
                                .borrow_mut()
                                .refused
                                .push((wanted.id.clone(), err));
                            // Skip queued post-install SetSites/SetEnabled for a failed install.
                            skip_tasks_for_failed_install(&mut job.tasks.borrow_mut(), &wanted.id);
                        }
                    }
                    job.next();
                });
            }
            Some(Task::SetEnabled(id, enabled)) => {
                self.evaluate(set_enabled(&id, enabled), move |job, answer| {
                    if let Err(err) = answer {
                        tracing::warn!(job = job.number, %id, enabled, %err, "extension setEnabled failed");
                        job.just_installed.borrow_mut().remove(&id);
                        job.report.borrow_mut().refused.push((id, err));
                    }
                    job.next();
                });
            }
            Some(Task::SetSites(id, sites)) => {
                self.evaluate(set_sites(&id, sites.as_deref()), move |job, answer| {
                    if let Err(err) = answer {
                        let rollback = job.just_installed.borrow_mut().remove(&id);
                        tracing::warn!(job = job.number, %id, rollback, %err, "extension setSites failed");
                        job.report
                            .borrow_mut()
                            .refused
                            .push((id.clone(), format!("its sites could not be set: {err}")));
                        if rollback {
                            queue_disable_rollback(&mut job.tasks.borrow_mut(), id);
                        }
                    }
                    job.next();
                });
            }
            Some(Task::Remove(id)) => self.remove(id),
            Some(Task::Report) => self.evaluate(script(LIST), |job, answer| {
                match answer.and_then(|value| parse_list(&value)) {
                    Ok(list) => job.read_back(&list),
                    Err(err) => job.fail(format!("the engine did not list its extensions: {err}")),
                }
            }),
        }
    }

    /// What to do, from what the engine lists before anything is done.
    fn plan(self: &Rc<Self>, list: &[EngineExtension]) {
        let listed: Vec<Listed> = list
            .iter()
            .map(|extension| Listed {
                id: extension.id.clone(),
                enabled: extension.enabled,
                sites: extension.sites.clone(),
            })
            .collect();
        self.report.borrow_mut().listed =
            list.iter().map(|extension| extension.id.clone()).collect();
        let steps = sync::steps(&listed, &self.wanted, &self.renew, &self.given_before);
        self.report.borrow_mut().engines_own = steps.engines_own;
        let mut tasks = self.tasks.borrow_mut();
        for id in steps.remove {
            tasks.push_back(Task::Remove(id));
        }
        for wanted in steps.install {
            let enabled = wanted.enabled;
            let id = wanted.id.clone();
            let sites = wanted.sites.clone();
            tasks.push_back(Task::Install(wanted));
            // Installed, it runs on every site it asks for: limited after,
            // if it is to be.
            if sites.is_some() {
                tasks.push_back(Task::SetSites(id.clone(), sites));
            }
            // Installed, it runs: one wanted off is turned off after.
            if !enabled {
                tasks.push_back(Task::SetEnabled(id, false));
            }
        }
        for (id, enabled) in steps.set_enabled {
            tasks.push_back(Task::SetEnabled(id, enabled));
        }
        for (id, sites) in steps.set_sites {
            tasks.push_back(Task::SetSites(id, sites));
        }
        tasks.push_back(Task::Report);
        drop(tasks);
        self.remember_paths(list);
        self.next();
    }

    fn remember_paths(&self, list: &[EngineExtension]) {
        self.removal_paths.replace(
            list.iter()
                .map(|extension| {
                    (
                        extension.id.clone(),
                        (PathBuf::from(&extension.path), extension.enabled),
                    )
                })
                .collect(),
        );
    }

    /// The report, from what the engine lists after everything was done.
    fn read_back(self: &Rc<Self>, list: &[EngineExtension]) {
        let mut report = self.report.borrow_mut();
        let refused_ids: std::collections::HashSet<String> =
            report.refused.iter().map(|(id, _)| id.clone()).collect();
        let listed_by_id: std::collections::HashMap<&str, &EngineExtension> = list
            .iter()
            .map(|extension| (extension.id.as_str(), extension))
            .collect();
        for wanted in &self.wanted {
            if refused_ids.contains(&wanted.id) {
                continue;
            }
            match listed_by_id.get(wanted.id.as_str()).copied() {
                Some(extension)
                    if crate::extensions::chromium::same_folder(&extension.path, &wanted.path) =>
                {
                    report
                        .present
                        .push((extension.id.clone(), extension.enabled))
                }
                Some(extension) => report.refused.push((
                    wanted.id.clone(),
                    format!(
                        "the engine keeps it from another folder: {}",
                        extension.path
                    ),
                )),
                None => report
                    .refused
                    .push((wanted.id.clone(), "the engine does not have it".into())),
            }
        }
        // Asked to go: gone only if the engine no longer lists it.
        let asked: Vec<String> = std::mem::take(&mut report.removed);
        for id in asked {
            if listed_by_id.contains_key(id.as_str()) {
                report.refused.push((id, "the engine still has it".into()));
            } else {
                report.removed.push(id);
            }
        }
        drop(report);
        self.finish();
    }

    /// Has extension `id` remove itself, from a blank page of its own.
    fn remove(self: &Rc<Self>, id: String) {
        let Some((folder, was_enabled)) = self.removal_paths.borrow().get(&id).cloned() else {
            self.report
                .borrow_mut()
                .refused
                .push((id, "the engine did not say where it is".into()));
            return self.next();
        };
        if was_enabled {
            return self.open_removal(id, folder, true);
        }
        // A page of a turned-off extension does not open: it is turned on
        // for the moment it takes to go, and turned back off if removal fails.
        self.evaluate(set_enabled(&id, true), move |job, answer| {
            if let Err(err) = answer {
                job.report.borrow_mut().refused.push((id, err));
                return job.next();
            }
            job.open_removal(id, folder, false);
        });
    }

    fn open_removal(self: &Rc<Self>, id: String, folder: PathBuf, was_enabled: bool) {
        let made_folder = (!folder.exists()).then(|| folder.clone());
        let has_manifest = folder.join("manifest.json").is_file();
        let file = folder.join(REMOVAL_PAGE);
        let written =
            std::fs::create_dir_all(&folder).and_then(|()| std::fs::write(&file, REMOVAL_DOCUMENT));
        if let Err(err) = written {
            if let Some(made) = &made_folder {
                let _ = std::fs::remove_dir(made);
            }
            self.fail_removal(
                id,
                was_enabled,
                format!("its page for leaving could not be written: {err}"),
            );
            return;
        }
        let url = format!("chrome-extension://{id}/{REMOVAL_PAGE}");
        let events = Rc::downgrade(self);
        let own = url.clone();
        let event_id = id.clone();
        let sync_failure: Rc<RefCell<Option<String>>> = Rc::default();
        let sync_slot = Rc::clone(&sync_failure);
        let owner = Owner {
            events: Box::new(move |event| {
                let Some(job) = events.upgrade() else {
                    return;
                };
                if job.removal.borrow().is_none() {
                    // An aborted load is tried again once the removal is
                    // there (`on_removal_event`).
                    if let ViewEvent::LoadFailed {
                        code: ERR_ABORTED, ..
                    } = &event
                    {
                        return;
                    }
                    if let ViewEvent::CreateFailed(err)
                    | ViewEvent::LoadFailed { text: err, .. }
                    | ViewEvent::RendererGone { text: err, .. } = &event
                    {
                        *sync_slot.borrow_mut() = Some(format!("its page did not open: {err}"));
                    }
                    return;
                }
                // Closing a previous page can still deliver events during the next removal.
                if job
                    .removal
                    .borrow()
                    .as_ref()
                    .is_some_and(|r| r.id != event_id)
                {
                    return;
                }
                job.on_removal_event(event);
            }),
            download_path: Box::new(|_| DownloadDecision::Refuse),
            navigation: Box::new(move |request| request.url == own),
            shortcuts: Box::new(|_| false),
            net: std::sync::Arc::new(NetPolicy::default()),
            adopt_popup: None,
        };
        let view = ContentView::create_with(
            self.parent,
            HIDDEN_BOUNDS,
            &url,
            &self.context,
            owner,
            Options {
                chrome_style: true,
                visible: false,
                ..Options::default()
            },
        );
        let removal = Removal {
            id,
            view,
            file,
            made_folder,
            was_enabled,
            has_manifest,
            asked: Cell::new(false),
            retries: Cell::new(0),
        };
        if let Some(err) = sync_failure.borrow_mut().take() {
            removal.clean_up();
            close_later(removal.view.clone());
            self.fail_removal(removal.id.clone(), removal.was_enabled, err);
            return;
        }
        *self.removal.borrow_mut() = Some(removal);
    }

    fn on_removal_event(self: &Rc<Self>, event: ViewEvent) {
        if self.finished.get() {
            return;
        }
        // The engine ended the page's load before it was done - the
        // extension (just installed or turned on) starting again: loaded
        // again a moment later, a few times.
        if let ViewEvent::LoadFailed { code, .. } = &event {
            let retry = {
                let removal = self.removal.borrow();
                let Some(removal) = removal.as_ref() else {
                    return;
                };
                removal_page_should_retry(
                    *code,
                    removal.has_manifest,
                    removal.was_enabled,
                    removal.asked.get(),
                    removal.retries.get(),
                )
                .then(|| {
                    let attempt = removal.retries.get() + 1;
                    removal.retries.set(attempt);
                    (removal.id.clone(), attempt)
                })
            };
            if let Some((id, attempt)) = retry {
                let number = self.number;
                super::on_main_thread_after(std::time::Duration::from_millis(500), move || {
                    let job = JOBS.with_borrow(|jobs| jobs.get(&number).cloned());
                    let Some(job) = job else {
                        return;
                    };
                    // load_url may synchronously finish the removal. Release the
                    // RefCell borrow before entering CEF, and ignore stale timers.
                    let view = job
                        .removal
                        .borrow()
                        .as_ref()
                        .filter(|r| r.id == id && r.retries.get() == attempt && !r.asked.get())
                        .map(|r| r.view.clone());
                    if let Some(view) = view {
                        view.load_url(&format!("chrome-extension://{id}/{REMOVAL_PAGE}"));
                    }
                });
                return;
            }
        }
        let failed = match &event {
            ViewEvent::Loaded(_) => None,
            ViewEvent::CreateFailed(err) => Some(err.clone()),
            ViewEvent::LoadFailed { text, .. } => Some(text.clone()),
            ViewEvent::RendererGone { text, .. } => Some(text.clone()),
            _ => return,
        };
        let view = {
            let removal = self.removal.borrow();
            let Some(removal) = removal.as_ref() else {
                return;
            };
            if removal.asked.replace(true) {
                return;
            }
            removal.view.clone()
        };
        if let Some(why) = failed {
            return self.end_removal(Err(format!("its page did not open: {why}")));
        }
        let job = Rc::downgrade(self);
        let params = json!({ "expression": REMOVE_SELF, "returnByValue": true }).to_string();
        // The page goes with the extension: an answer that the page went
        // is as good as one. Whether it is gone is read back at the end.
        view.devtools_call("Runtime.evaluate", &params, move |answer| {
            let Some(job) = job.upgrade().filter(|job| !job.finished.get()) else {
                return;
            };
            let result = match answer.as_deref().map(evaluated) {
                Ok(Err(err)) => Err(err),
                _ => Ok(()),
            };
            job.end_removal(result);
        });
    }

    fn end_removal(self: &Rc<Self>, result: Result<(), String>) {
        let Some(removal) = self.removal.borrow_mut().take() else {
            return;
        };
        removal.clean_up();
        close_later(removal.view.clone());
        match result {
            // Counted as gone once the engine no longer lists it.
            Ok(()) => {
                self.report.borrow_mut().removed.push(removal.id.clone());
                self.next();
            }
            Err(err) => self.fail_removal(removal.id.clone(), removal.was_enabled, err),
        }
    }

    fn fail_removal(self: &Rc<Self>, id: String, was_enabled: bool, err: String) {
        self.report.borrow_mut().refused.push((id.clone(), err));
        if should_restore_disabled(was_enabled, &Err(String::new())) {
            self.evaluate(set_enabled(&id, false), |job, restore| {
                if let Err(why) = restore {
                    tracing::warn!(%why, "could not restore disabled state after failed removal");
                }
                job.next();
            });
        } else {
            self.next();
        }
    }

    fn fail(self: &Rc<Self>, why: String) {
        if self.finished.get() {
            return;
        }
        tracing::warn!(job = self.number, %why, "extensions of a CEF profile");
        self.report.borrow_mut().unavailable = Some(why);
        self.finish();
    }

    fn finish(self: &Rc<Self>) {
        if self.finished.replace(true) {
            return;
        }
        let _job = JOBS.with_borrow_mut(|jobs| jobs.remove(&self.number));
        tracing::debug!(
            job = self.number,
            report = ?self.report.borrow(),
            "extensions of a CEF profile: done"
        );
        if let Some(primer) = self.primer.borrow_mut().take() {
            close_later(primer);
        }
        if let Some(removal) = self.removal.borrow_mut().take() {
            removal.clean_up();
            close_later(removal.view.clone());
        }
        if let Some(view) = self.view.borrow_mut().take() {
            schedule_close(view, true);
        }
        if let Some(done) = self.done.borrow_mut().take() {
            done(std::mem::take(&mut *self.report.borrow_mut()));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn primer_only_settles_on_terminal_view_events() {
        assert_eq!(primer_settled(&ViewEvent::Created), None);
        assert_eq!(primer_settled(&ViewEvent::Address("x".into())), None);
        assert_eq!(primer_settled(&ViewEvent::Loaded(204)), Some(Ok(())));
        // The front door's 204, as the engine reports it.
        assert_eq!(
            primer_settled(&ViewEvent::LoadFailed {
                code: -3,
                text: "ERR_ABORTED".into(),
                url: "http://velocity-front.invalid/".into()
            }),
            Some(Ok(()))
        );
        assert!(matches!(
            primer_settled(&ViewEvent::LoadFailed {
                code: -1,
                text: "err".into(),
                url: "http://velocity-front.invalid/".into()
            }),
            Some(Err("load failed"))
        ));
        assert!(matches!(
            primer_settled(&ViewEvent::CreateFailed("fail".into())),
            Some(Err("create failed"))
        ));
        assert!(matches!(
            primer_settled(&ViewEvent::Closed),
            Some(Err("closed"))
        ));
    }

    #[test]
    fn disabled_extension_restores_off_state_only_when_removal_fails() {
        assert!(!should_restore_disabled(true, &Ok(())));
        assert!(!should_restore_disabled(true, &Err("nope".into())));
        assert!(!should_restore_disabled(false, &Ok(())));
        assert!(should_restore_disabled(false, &Err("page failed".into())));
    }

    #[test]
    fn removal_page_retry_policy_handles_aborted_and_just_enabled_file_not_found() {
        assert!(removal_page_should_retry(
            ERR_ABORTED,
            false,
            true,
            false,
            0
        ));
        assert!(removal_page_should_retry(
            ERR_ABORTED,
            true,
            false,
            false,
            2
        ));
        assert!(!removal_page_should_retry(
            ERR_ABORTED,
            true,
            false,
            false,
            3
        ));
        assert!(!removal_page_should_retry(
            ERR_ABORTED,
            true,
            false,
            true,
            0
        ));

        assert!(removal_page_should_retry(
            ERR_FILE_NOT_FOUND,
            true,
            false,
            false,
            0
        ));
        assert!(!removal_page_should_retry(
            ERR_FILE_NOT_FOUND,
            false,
            false,
            false,
            0
        ));
        assert!(!removal_page_should_retry(
            ERR_FILE_NOT_FOUND,
            true,
            true,
            false,
            0
        ));
        assert!(!removal_page_should_retry(
            ERR_FILE_NOT_FOUND,
            true,
            false,
            false,
            3
        ));
        assert!(!removal_page_should_retry(-1, true, false, false, 0));
    }

    #[test]
    fn failed_install_drops_only_its_followup_tasks() {
        let mut tasks = VecDeque::from([
            Task::SetSites("ext_a".into(), Some(vec!["https://a.example".into()])),
            Task::SetEnabled("ext_a".into(), false),
            Task::SetSites("ext_b".into(), None),
            Task::SetEnabled("ext_b".into(), true),
            Task::Remove("ext_a".into()),
            Task::Report,
        ]);
        skip_tasks_for_failed_install(&mut tasks, "ext_a");
        let names: Vec<String> = tasks.iter().map(Task::name).collect();
        assert_eq!(
            names,
            vec![
                "set ext_b sites=None",
                "set ext_b enabled=true",
                "remove ext_a",
                "report",
            ]
        );
    }

    #[test]
    fn disable_rollback_is_queued_at_front_without_duplicates() {
        let mut tasks = VecDeque::from([Task::SetEnabled("ext_a".into(), true), Task::Report]);
        queue_disable_rollback(&mut tasks, "ext_a".into());
        assert!(matches!(
            tasks.front(),
            Some(Task::SetEnabled(id, false)) if id == "ext_a"
        ));
        assert_eq!(tasks.len(), 3);
        // Calling again does not push a duplicate disable.
        queue_disable_rollback(&mut tasks, "ext_a".into());
        assert_eq!(tasks.len(), 3);
    }

    #[test]
    fn queue_disable_rollback_handles_empty_and_enabled_same_id() {
        let mut empty = VecDeque::new();
        queue_disable_rollback(&mut empty, "ext_a".into());
        assert!(matches!(
            empty.front(),
            Some(Task::SetEnabled(id, false)) if id == "ext_a"
        ));
        assert_eq!(empty.len(), 1);

        // An existing disable deeper in the queue still deduplicates.
        let mut deep = VecDeque::from([
            Task::Report,
            Task::SetEnabled("ext_b".into(), false),
            Task::SetEnabled("ext_a".into(), false),
        ]);
        queue_disable_rollback(&mut deep, "ext_a".into());
        assert_eq!(deep.len(), 3);
    }

    #[test]
    fn removal_page_retry_respects_u8_max_and_unrecognized_errors() {
        assert!(!removal_page_should_retry(
            ERR_ABORTED,
            true,
            false,
            false,
            u8::MAX
        ));
        assert!(!removal_page_should_retry(
            ERR_FILE_NOT_FOUND,
            true,
            false,
            true,
            0
        ));
        assert!(!removal_page_should_retry(-105, true, false, false, 0));
    }

    #[test]
    fn skip_tasks_for_failed_install_handles_empty_and_preserves_remove() {
        let mut empty = VecDeque::new();
        skip_tasks_for_failed_install(&mut empty, "ext_a");
        assert!(empty.is_empty());

        let mut tasks = VecDeque::from([
            Task::Remove("ext_a".into()),
            Task::SetEnabled("ext_a".into(), true),
            Task::Report,
        ]);
        skip_tasks_for_failed_install(&mut tasks, "ext_a");
        let names: Vec<String> = tasks.iter().map(Task::name).collect();
        assert_eq!(names, vec!["remove ext_a", "report"]);
    }
}
