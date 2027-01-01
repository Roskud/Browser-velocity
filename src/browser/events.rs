//! Reactions of a window to WebView events and browser commands.

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use serde_json::json;

use super::{
    commands::{next_zoom, Command},
    handlers,
    window::{BrowserWindow, Disposition, InfobarAction, ViewRole},
};
use crate::{
    app::shell::{
        state::{AppAction, LiveDownload},
        Core,
    },
    downloads::{self, DownloadState},
    history::{self, Transition},
    navigation::{
        self, classify_web_error, errors::web_error_status, internal, omnibox::http_fallback,
        InternalPage,
    },
    storage::now_ms,
    tabs::{InsertAt, TabId, TabState, DEFAULT_CONTEXT},
    webview::events::{DownloadEvent, ViewEvent, ViewId},
};

/// Minimum interval between SQLite progress writes for an active download
/// whose state and known total size have not changed.
const DOWNLOAD_PROGRESS_PERSIST_INTERVAL: Duration = Duration::from_millis(250);

fn should_persist_download_progress(
    prev: Option<&LiveDownload>,
    total_bytes: i64,
    state: DownloadState,
    interrupted: bool,
    now: Instant,
) -> bool {
    let Some(prev) = prev else {
        return true;
    };
    if interrupted || prev.last_state != Some(state) {
        return true;
    }
    if total_bytes > 0 && prev.total != total_bytes {
        return true;
    }
    prev.last_persisted
        .is_none_or(|at| now.saturating_duration_since(at) >= DOWNLOAD_PROGRESS_PERSIST_INTERVAL)
}

fn check_download_size(core: &Core, id: i64, path: String, private: bool) {
    if !std::path::Path::new(&path).is_absolute() {
        return;
    }
    let db = core.db.clone();
    let events = core.events.clone();
    crate::app::shell::platform::on_shell_thread(
        move || {
            let metadata = std::fs::metadata(&path)?;
            Ok((path, metadata))
        },
        move |result| {
            let Ok((path, metadata)) = result else { return };
            let Ok(size) = i64::try_from(metadata.len()) else {
                return;
            };
            if !metadata.is_file() || size == 0 {
                return;
            }
            db.spawn(
                move |conn| downloads::record_file_size(conn, id, &path, size),
                move |changed| match changed {
                    Ok(true) => {
                        let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(
                            move |app| {
                                app.core.queue(AppAction::DownloadsChanged { private });
                            },
                        )));
                    }
                    Ok(false) => {}
                    Err(error) => tracing::warn!(%error, "could not save download size"),
                },
            );
        },
    );
}

/// How long an aborted navigation waits for a download to claim it before
/// it is treated as a failed page load.
const ABORT_GRACE: Duration = Duration::from_millis(400);

/// Deadline queue for aborted navigations waiting for a download announcement.
/// Keeps entries sorted by deadline without spawning a sleeping OS thread per
/// navigation abort.
struct AbortQueue<W> {
    items: std::collections::VecDeque<(Instant, W, TabId)>,
}

impl<W: Copy + Eq> AbortQueue<W> {
    const fn new() -> Self {
        Self {
            items: std::collections::VecDeque::new(),
        }
    }

    fn schedule(&mut self, due: Instant, window: W, tab: TabId) {
        self.items.retain(|&(_, w, t)| !(w == window && t == tab));
        // Insert keeping ascending order in case a caller passes an earlier
        // deadline (normal calls all add the same ABORT_GRACE and hit the tail).
        let pos = self
            .items
            .partition_point(|(existing, _, _)| *existing <= due);
        if pos == self.items.len() {
            self.items.push_back((due, window, tab));
        } else {
            self.items.insert(pos, (due, window, tab));
        }
    }

    fn next_deadline(&self) -> Option<Instant> {
        self.items.front().map(|(due, _, _)| *due)
    }

    fn take_due(&mut self, now: Instant) -> Vec<(W, TabId)> {
        if self.items.front().is_none_or(|(due, _, _)| *due > now) {
            return Vec::new();
        }
        let mut due_items = Vec::new();
        while self.items.front().is_some_and(|(due, _, _)| *due <= now) {
            if let Some((_, window, tab)) = self.items.pop_front() {
                due_items.push((window, tab));
            }
        }
        due_items
    }
}

const TITLE_PERSIST_INTERVAL: Duration = Duration::from_secs(2);
const TITLE_TRACKED_LIMIT: usize = 512;

struct TitleEntry {
    url: String,
    last_persisted: Instant,
    pending_title: Option<String>,
}

/// Coalesces rapid `TitleChanged` history/session writes (e.g. unread counters
/// in chat or mail tabs) while keeping the UI tab title immediate.
struct TitleWriteDebouncer {
    interval: Duration,
    entries: std::collections::HashMap<TabId, TitleEntry>,
}

impl TitleWriteDebouncer {
    fn new(interval: Duration) -> Self {
        Self {
            interval,
            entries: std::collections::HashMap::new(),
        }
    }

    /// Records a title change. Returns zero or more `(url, title)` pairs that
    /// should be persisted to history now (and mark `session_dirty`).
    fn record(
        &mut self,
        tab: TabId,
        url: &str,
        title: &str,
        now: Instant,
    ) -> Vec<(String, String)> {
        let mut flush = Vec::new();
        if self.entries.len() >= TITLE_TRACKED_LIMIT && !self.entries.contains_key(&tab) {
            let interval = self.interval;
            self.entries.retain(|_, entry| {
                entry.pending_title.is_some()
                    || now.saturating_duration_since(entry.last_persisted) < interval
            });
            if self.entries.len() >= TITLE_TRACKED_LIMIT {
                if let Some(evict) = self
                    .entries
                    .iter()
                    .min_by_key(|(_, entry)| (entry.pending_title.is_some(), entry.last_persisted))
                    .map(|(key, _)| *key)
                {
                    if let Some(removed) = self.entries.remove(&evict) {
                        if let Some(pending) = removed.pending_title {
                            flush.push((removed.url, pending));
                        }
                    }
                }
            }
        }
        if let Some(entry) = self.entries.get_mut(&tab) {
            if entry.url != url {
                if let Some(pending) = entry.pending_title.take() {
                    flush.push((std::mem::replace(&mut entry.url, url.to_string()), pending));
                } else {
                    entry.url = url.to_string();
                }
                entry.last_persisted = now;
                flush.push((url.to_string(), title.to_string()));
                return flush;
            }
            if now.saturating_duration_since(entry.last_persisted) >= self.interval {
                entry.last_persisted = now;
                entry.pending_title = None;
                flush.push((url.to_string(), title.to_string()));
                return flush;
            }
            entry.pending_title = Some(title.to_string());
            return flush;
        }
        self.entries.insert(
            tab,
            TitleEntry {
                url: url.to_string(),
                last_persisted: now,
                pending_title: None,
            },
        );
        flush.push((url.to_string(), title.to_string()));
        flush
    }

    fn take_pending(&mut self, tab: TabId) -> Option<(String, String)> {
        let entry = self.entries.get_mut(&tab)?;
        let title = entry.pending_title.take()?;
        Some((entry.url.clone(), title))
    }

    fn take_due(&mut self, now: Instant) -> Vec<(String, String)> {
        let interval = self.interval;
        let mut due = Vec::new();
        for entry in self.entries.values_mut() {
            if entry.pending_title.is_some()
                && now.saturating_duration_since(entry.last_persisted) >= interval
            {
                if let Some(title) = entry.pending_title.take() {
                    entry.last_persisted = now;
                    due.push((entry.url.clone(), title));
                }
            }
        }
        due
    }

    fn next_deadline(&self) -> Option<Instant> {
        let interval = self.interval;
        self.entries
            .values()
            .filter(|entry| entry.pending_title.is_some())
            .map(|entry| entry.last_persisted + interval)
            .min()
    }

    fn take_all(&mut self) -> Vec<(String, String)> {
        let mut pending = Vec::new();
        for entry in self.entries.values_mut() {
            if let Some(title) = entry.pending_title.take() {
                pending.push((entry.url.clone(), title));
            }
        }
        self.entries.clear();
        pending
    }
}

thread_local! {
    static ABORT_QUEUE: std::cell::RefCell<AbortQueue<tao::window::WindowId>> =
        const { std::cell::RefCell::new(AbortQueue::new()) };
    static EXTERNAL_PROMPT_LIMITER: std::cell::RefCell<crate::security::url_policy::ExternalPromptLimiter> =
        std::cell::RefCell::new(crate::security::url_policy::ExternalPromptLimiter::default());
    static TITLE_DEBOUNCER: std::cell::RefCell<TitleWriteDebouncer> =
        std::cell::RefCell::new(TitleWriteDebouncer::new(TITLE_PERSIST_INTERVAL));
}

fn allow_external_prompt(origin: &str, user_initiated: bool) -> bool {
    EXTERNAL_PROMPT_LIMITER.with(|limiter| limiter.borrow_mut().allow(origin, user_initiated))
}

fn schedule_abort_check(window: tao::window::WindowId, tab: TabId, due: Instant) {
    ABORT_QUEUE.with(|queue| queue.borrow_mut().schedule(due, window, tab));
}

/// How long one batch of the page's own text may take to come back
/// translated.
const TRANSLATE_TIMEOUT: Duration = Duration::from_secs(20);
/// The most a translated batch's answer may weigh.
const TRANSLATE_MAX_ANSWER_BYTES: usize = 1024 * 1024;

/// What stays the same across every batch of one page's translation -
/// cloned (cheaply: the texts and their batches are only ever read, behind
/// an [`Arc`]) into each batch's own request.
#[derive(Clone)]
struct TranslateJob {
    /// Which translation of the tab this is (`NavMeta::translate_generation`
    /// when it began). A new document, the original shown again, or a newer
    /// translation each count one up, so an answer still on its way for an
    /// older one puts nothing in - nor calls a new document "translated".
    /// (Not the address: a page that changes its address without loading a
    /// new document keeps its text, and its translation.)
    generation: u64,
    /// The number of the first of `texts` in the page's own list of texts:
    /// 0 for a translation, more for what followed it.
    start: usize,
    /// What followed a translation already made: translated quietly.
    follow: bool,
    /// The batch already asked for a second time after the translator
    /// could not be reached: one more try, not more.
    retried: Option<usize>,
    texts: Arc<Vec<String>>,
    batches: Arc<Vec<std::ops::Range<usize>>>,
    from: Option<String>,
    target: String,
}

/// Keeps (or, at 100%, forgets) the zoom chosen for a site: for the running
/// browser at once, in the database behind it.
fn remember_site_zoom(core: &mut Core, host: String, zoom: f64) {
    let keep = crate::browser::valid_site_zoom(zoom);
    if keep {
        core.site_zoom.insert(host.clone(), zoom);
    } else {
        core.site_zoom.remove(&host);
    }
    core.db.execute("remember the zoom of a site", move |conn| {
        if keep {
            conn.execute(
                "INSERT INTO site_settings (host, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT(host, key) DO UPDATE SET value = excluded.value",
                rusqlite::params![host, crate::browser::SITE_ZOOM_KEY, zoom.to_string()],
            )?;
        } else {
            conn.execute(
                "DELETE FROM site_settings WHERE host = ?1 AND key = ?2",
                rusqlite::params![host, crate::browser::SITE_ZOOM_KEY],
            )?;
        }
        Ok(())
    });
}

/// Keeps (or, at 100%, forgets) the volume chosen for a site.
fn remember_site_volume(core: &mut Core, host: String, percent: u16) {
    let keep = super::volume::valid_site_volume(percent);
    if keep {
        core.site_volume.insert(host.clone(), percent);
    } else {
        core.site_volume.remove(&host);
    }
    core.db
        .execute("remember the volume of a site", move |conn| {
            if keep {
                conn.execute(
                    "INSERT INTO site_settings (host, key, value) VALUES (?1, ?2, ?3)
                 ON CONFLICT(host, key) DO UPDATE SET value = excluded.value",
                    rusqlite::params![host, super::volume::SITE_VOLUME_KEY, percent.to_string()],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM site_settings WHERE host = ?1 AND key = ?2",
                    rusqlite::params![host, super::volume::SITE_VOLUME_KEY],
                )?;
            }
            Ok(())
        });
}

/// Keeps or forgets a site's permanent mute setting.
fn remember_site_mute(core: &mut Core, host: String, muted: bool) {
    if host.is_empty() {
        return;
    }
    if muted {
        core.site_muted.insert(host.clone());
    } else {
        core.site_muted.remove(&host);
    }
    core.db
        .execute("remember the mute state of a site", move |conn| {
            if muted {
                conn.execute(
                    "INSERT INTO site_settings (host, key, value) VALUES (?1, ?2, '1')
                 ON CONFLICT(host, key) DO UPDATE SET value = '1'",
                    rusqlite::params![host, crate::browser::SITE_MUTE_KEY],
                )?;
            } else {
                conn.execute(
                    "DELETE FROM site_settings WHERE host = ?1 AND key = ?2",
                    rusqlite::params![host, crate::browser::SITE_MUTE_KEY],
                )?;
            }
            Ok(())
        });
}

/// Whether a translation that began as `job_generation` is still the one
/// of a tab now at `tab_generation` (`None`: the tab is gone).
fn translate_job_is_live(tab_generation: Option<u64>, job_generation: u64) -> bool {
    tab_generation == Some(job_generation)
}

impl BrowserWindow {
    /// Entry point for everything a WebView of this window reports.
    pub fn on_view_event(&mut self, core: &mut Core, view: ViewId, event: ViewEvent) {
        let Some(role) = self.role_of(view) else {
            if let ViewEvent::PopupAttached { token, .. } = event {
                drop(crate::webview::host::take_pending_popup(token));
            }
            return;
        };
        if role == ViewRole::ExtensionPopup {
            // It has no bridge, and its keys, focus and links mean what they
            // mean for it alone.
            return self.on_extension_popup_event(core, event);
        }
        match event {
            ViewEvent::Ipc { source_url, body } => {
                handlers::handle_ipc(self, core, view, role, &source_url, &body)
            }
            // Keys pressed in a link preview act on the preview where they
            // concern a page (reload, back, close); the rest are the window's.
            ViewEvent::Command(command) if role == ViewRole::Peek => {
                if !self.peek_command(core, command) {
                    self.run_command(core, command);
                }
            }
            ViewEvent::Command(command) => self.run_command(core, command),
            ViewEvent::RuntimeUpdated => {
                self.add_infobar(
                    "info",
                    "runtime-updated",
                    "infobar.runtime_updated",
                    json!({}),
                    vec![InfobarAction {
                        id: "restart".into(),
                        label_key: "common.restart_now".into(),
                        primary: true,
                    }],
                );
            }
            ViewEvent::Download(event) => self.on_download_event(core, view, event),
            ViewEvent::ProcessFailed { kind } if role == ViewRole::Detached => {
                tracing::warn!(kind, "a detached view's process failed");
                self.fail_detached_downloads(core, view);
            }
            // The engine as a whole ending is dealt with for every window
            // at once, before the event gets here (`App::on_engine_exit`).
            // What is left for the toolbar and the popup document is their
            // own renderer, or the GPU process, failing.
            ViewEvent::ProcessFailed { kind } if role == ViewRole::Chrome => {
                tracing::warn!(kind, "the toolbar's engine process failed");
                match kind.as_str() {
                    "gpu" => self.after_gpu_failure(core),
                    "renderer" | "browser" => self.reload_chrome_document(core),
                    _ => {}
                }
            }
            ViewEvent::ProcessFailed { kind } if role == ViewRole::Overlay => {
                tracing::warn!(kind, "the popup document's engine process failed");
                match kind.as_str() {
                    "gpu" => self.after_gpu_failure(core),
                    "renderer" | "browser" => self.drop_overlay(core, "its renderer ended"),
                    _ => {}
                }
            }
            other => match role {
                ViewRole::Tab(tab) => self.on_tab_event(core, view, tab, other),
                ViewRole::Peek => self.on_peek_event(core, other),
                _ => {}
            },
        }
    }

    fn on_tab_event(&mut self, core: &mut Core, view: ViewId, id: TabId, event: ViewEvent) {
        let is_active = self.strip.active_id() == Some(id);
        match event {
            ViewEvent::PageTool(tool) => self.on_page_tool(core, id, tool),
            ViewEvent::TitleChanged(title) => {
                let Some(tab) = self.strip.get_mut(id) else {
                    return;
                };
                // The error page reports the failed host as its title; keep
                // the browser's own fallback for it.
                let title = if title.is_empty()
                    || title.starts_with("https://")
                    || title.starts_with("http://")
                {
                    navigation::fallback_title(&tab.url)
                } else {
                    title
                };
                if tab.title != title {
                    let is_error = tab.error.is_some();
                    let record_url =
                        (!self.private && !is_error && history::should_record(&tab.url))
                            .then(|| tab.url.clone());
                    tab.title = title;
                    let updates = record_url.map(|url| {
                        let now = Instant::now();
                        TITLE_DEBOUNCER.with(|d| {
                            let mut debouncer = d.borrow_mut();
                            let mut batch = debouncer.record(id, &url, &tab.title, now);
                            batch.extend(debouncer.take_due(now));
                            batch
                        })
                    });
                    self.mark_dirty();
                    if is_active {
                        self.set_title_for_active();
                    }
                    if let Some(updates) = updates {
                        if !updates.is_empty() {
                            self.session_dirty = true;
                            for (u, t) in updates {
                                core.db.execute("update history title", move |conn| {
                                    history::update_title(conn, &u, &t)
                                });
                            }
                        }
                    }
                }
            }
            ViewEvent::NavStarting { url } => {
                if !self.private {
                    if let Some((prev_url, prev_title)) =
                        TITLE_DEBOUNCER.with(|d| d.borrow_mut().take_pending(id))
                    {
                        self.session_dirty = true;
                        core.db.execute("update history title", move |conn| {
                            history::update_title(conn, &prev_url, &prev_title)
                        });
                    }
                }
                self.wake_for_work(id);
                let display = core.to_display_url(&url);
                let meta = self.nav.entry(id).or_default();
                if internal::is_internal_platform_url(core.flavor, &url) {
                    // The error page that was due has begun to load.
                    meta.error_page_due = false;
                }
                meta.started = Some(Instant::now());
                if meta.pending_url.is_none() {
                    meta.pending_url = Some(display);
                }
                if let Some(tab) = self.strip.get_mut(id) {
                    if !tab.loading {
                        tab.loading = true;
                        self.mark_dirty();
                    }
                }
            }
            ViewEvent::LoadStarted { url } => {
                // A new document: the previous page's bridge token is void,
                // and so is whatever it was asking the user.
                self.forget_page_token(id);
                self.forget_page_requests(id);
                // And an error page the previous document was to make room
                // for can no longer arrive.
                let meta = self.nav.entry(id).or_default();
                meta.error_page_due = false;
                meta.restart_after_error_page = None;
                // A document came: no hand-off to an application is pending.
                meta.external_nav = None;
                meta.translated = false;
                meta.translate_busy = false;
                if !self.infobars.is_empty() {
                    self.remove_infobars_tagged(&format!("unresponsive:{id}"));
                }
                let meta = self.nav.entry(id).or_default();
                meta.translate_generation += 1;
                meta.document += 1;
                if let Some(view) = self.views.get(&id) {
                    view.find_forget();
                }
                self.apply_url(core, id, &url);
                if let Some(tab) = self.strip.get_mut(id) {
                    tab.loading = true;
                    tab.blocked = 0;
                }
                self.mark_dirty();
            }
            ViewEvent::UrlChanged { url } => {
                self.apply_url(core, id, &url);
            }
            ViewEvent::LoadFinished { url } => {
                self.apply_url(core, id, &url);
                let mut louder = None;
                let mut was_loading = false;
                if let Some(tab) = self.strip.get_mut(id) {
                    was_loading = tab.loading;
                    tab.loading = false;
                    louder = (tab.volume != 100).then_some(tab.volume);
                }
                // A tab keeps its level on the next page of its site, and
                // takes the one kept for a site it goes to; the page starts
                // playing with a click of its own, and is louder then.
                if let (Some(percent), Some(view)) = (louder, self.views.get(&id)) {
                    view.eval_in_frames(&super::volume::script(percent));
                }
                self.refresh_history_buttons(id);
                self.offer_translation(core, id);
                // WebView2 reports the outcome separately (`NavResult`);
                // other engines only tell us that loading ended.
                if !cfg!(windows) {
                    self.finish_navigation(core, id, true);
                }
                if was_loading {
                    self.mark_dirty();
                }
            }
            ViewEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
            } => {
                if let Some(tab) = self.strip.get_mut(id) {
                    if tab.can_go_back != can_go_back || tab.can_go_forward != can_go_forward {
                        tab.can_go_back = can_go_back;
                        tab.can_go_forward = can_go_forward;
                        self.mark_dirty();
                    }
                }
            }
            ViewEvent::NavResult {
                url,
                success,
                error_status,
                http_status,
                superseded,
                engine_error_page,
            } => {
                if !success && superseded {
                    // The end of a navigation that a newer one replaced. The
                    // tab is busy with the newer one; nothing here applies.
                    return;
                }
                if let Some(tab) = self.strip.get_mut(id) {
                    if tab.loading {
                        tab.loading = false;
                        self.mark_dirty();
                    }
                }
                if success {
                    self.apply_url(core, id, &url);
                    if let Some(code) = self.gateway_refusal(core, id, &url, http_status) {
                        // What loaded is the gateway's "not available" note
                        // (it tells a page nothing). The browser knows why
                        // and shows its own error page in its place.
                        let failed = core.to_display_url(&url);
                        self.nav.entry(id).or_default().pending_url = None;
                        self.finish_navigation(core, id, false);
                        self.show_error_page(
                            core,
                            id,
                            &failed,
                            code,
                            &format!("gateway {http_status}"),
                        );
                        return;
                    }
                    self.finish_navigation(core, id, true);
                    return;
                }
                let kind = classify_web_error(error_status);
                tracing::debug!(error_status, http_status, ?kind, "navigation failed");
                if std::mem::take(&mut self.nav.entry(id).or_default().became_download) {
                    self.settle_download_navigation(core, id);
                    return;
                }
                // The site answered, with an error status - and, as a rule,
                // with a document of its own, which is what the tab shows.
                // (An answer of the gateway's is not the site's: that one
                // goes on to the error page that says what the gateway
                // would not do.)
                if navigation::errors::answered_by_the_site(error_status, http_status)
                    && !internal::is_internal_platform_url(core.flavor, &url)
                    && self.gateway_refusal(core, id, &url, http_status).is_none()
                {
                    if engine_error_page {
                        // An error status and no document with it: the
                        // engine has nothing to show, and with its own
                        // error pages switched off the tab would be blank.
                        self.show_empty_answer(core, id, &url, kind, http_status);
                    } else {
                        // The site's own document is on screen. It stays.
                        self.apply_url(core, id, &url);
                        self.finish_navigation(core, id, true);
                    }
                    return;
                }
                // A navigation to an application's protocol never brings a
                // document: the engine reports it as aborted (or, for a
                // scheme no application claims, as failed some other way).
                // The tab keeps its page; there is nothing to report as a
                // broken connection.
                let (external_nav, recent_launch) = match self.nav.get_mut(&id) {
                    Some(meta) => (
                        meta.external_nav.take(),
                        meta.external_uri_at
                            .is_some_and(|at| at.elapsed() < Duration::from_secs(5)),
                    ),
                    None => (None, false),
                };
                let is_external_handoff = external_nav.is_some()
                    || (matches!(
                        error_status,
                        web_error_status::CONNECTION_ABORTED
                            | web_error_status::OPERATION_CANCELED
                            | web_error_status::REDIRECT_FAILED
                    ) && ((!crate::navigation::is_web_url(&url)
                        && !internal::is_internal_platform_url(core.flavor, &url))
                        || recent_launch));
                if is_external_handoff {
                    self.settle_aborted_external_navigation(core, id);
                    if let Some((scheme, false)) = external_nav {
                        // No application answered for the scheme.
                        if is_active && !scheme.is_empty() {
                            self.toast(
                                "warn",
                                "toast.external_no_app",
                                json!({ "scheme": scheme }),
                            );
                        }
                    }
                    return;
                }
                if error_status == web_error_status::CONNECTION_ABORTED
                    && !internal::is_internal_platform_url(core.flavor, &url)
                {
                    // WebView2 reports a navigation that turns into a
                    // download as aborted - and does so *before* it announces
                    // the download. Wait a moment for that announcement
                    // before calling this a failed page load.
                    self.nav.entry(id).or_default().aborted = Some((url, error_status));
                    schedule_abort_check(self.window.id(), id, Instant::now() + ABORT_GRACE);
                    return;
                }
                self.fail_navigation(core, id, &url, error_status);
            }
            ViewEvent::NavigationDenied { url } => {
                tracing::debug!(len = url.len(), "navigation denied by policy");
                // An error page that was still on its way when the tab was
                // sent somewhere else: the engine dropped the newer
                // navigation for it, and the policy has just refused it,
                // since nobody asked for it any more. Without this the tab
                // would end up with neither.
                if internal::is_internal_platform_url(core.flavor, &url) {
                    let meta = self.nav.entry(id).or_default();
                    if let Some((next, typed, upgraded)) = meta.restart_after_error_page.take() {
                        tracing::debug!(
                            "a late error page cancelled the navigation that followed it; starting that navigation again"
                        );
                        // The dropped navigation was reported as aborted;
                        // that is not a failed page load.
                        meta.aborted = None;
                        self.navigate_display(core, id, &next, typed, upgraded);
                    }
                }
            }
            // "See All Options" of an extension's menu: its options page, as a
            // tab of this window, in the engine the tab belongs to.
            ViewEvent::NewWindow {
                url,
                user_gesture,
                mode,
            } => {
                if let Some(extension) = crate::extensions::id::options_request_of(&url) {
                    if user_gesture {
                        let context = self
                            .strip
                            .get(id)
                            .map(|tab| tab.context.clone())
                            .unwrap_or_else(|| crate::tabs::DEFAULT_CONTEXT.to_string());
                        crate::extensions::commands::open_options_tab(
                            self, core, extension, &context,
                        );
                    } else {
                        tracing::info!(
                            user_gesture,
                            "an options page was asked for in a tab without a user gesture; not opened"
                        );
                    }
                    return;
                }
                // Popups open as tabs next to their opener, in its context.
                // Middle-click / Ctrl+click opens in the background; Shift+click
                // opens a new window (when not bound to a tab proxy context).
                // The address is the page's choice: only a web address (or
                // the blank page) is opened for it.
                if !(navigation::is_web_url(&url) || url == "about:blank") {
                    return;
                }
                // Without a user gesture behind it - a script that opens
                // windows while the page loads, or on a timer - nothing is
                // opened; the user is told and can open it. And even with
                // gestures, a page gets only a few tabs in a row.
                if user_gesture && self.popup_allowance(id) {
                    let disposition = match mode {
                        crate::webview::events::OpenMode::Foreground => Disposition::Foreground,
                        crate::webview::events::OpenMode::Background => Disposition::Background,
                        crate::webview::events::OpenMode::NewWindow => Disposition::NewWindow,
                    };
                    self.open_url(core, &url, disposition, Some(id));
                } else if navigation::is_web_url(&url) {
                    self.note_blocked_popup(id, url);
                }
            }
            ViewEvent::PopupAttached { token, url, mode } => {
                let Some(popup_view) = crate::webview::host::take_pending_popup(token) else {
                    return;
                };
                if self.popup_allowance(id) {
                    let activate = mode != crate::webview::events::OpenMode::Background;
                    self.open_attached_popup(core, &url, popup_view, activate, id);
                } else {
                    drop(popup_view);
                    if navigation::is_web_url(&url) {
                        self.note_blocked_popup(id, url);
                    }
                }
            }
            ViewEvent::Favicon { request, data_url } => {
                if self
                    .strip
                    .get(id)
                    .is_some_and(|tab| request.applies_to(&tab.url))
                {
                    self.apply_tab_favicon(core, id, Some(data_url));
                }
            }
            ViewEvent::FaviconFallback { request, urls } => {
                let Some(tab) = self.strip.get(id) else {
                    return;
                };
                if !request.applies_to(&tab.url) {
                    return;
                }
                let context = tab.context.clone();
                fetch_fallback_tab_icon(core, self.id(), id, context, request, urls);
            }
            ViewEvent::Audio { audible } => {
                if audible {
                    self.wake_for_work(id);
                }
                if let Some(tab) = self.strip.get_mut(id) {
                    let changed = tab.audible != audible;
                    tab.audible = audible;
                    if changed || audible {
                        tab.last_audible_ms = now_ms();
                    }
                    if changed {
                        self.mark_dirty();
                    }
                }
            }
            ViewEvent::Muted { muted } => {
                if let Some(tab) = self.strip.get_mut(id) {
                    if tab.muted != muted {
                        tab.muted = muted;
                        self.mark_dirty();
                    }
                }
            }
            ViewEvent::Zoom { factor } => {
                // The engine zoomed by itself (Ctrl+wheel): kept for the
                // site like a zoom from the menu (a zoom the browser set
                // itself is already the tab's and changes nothing here).
                let mut site = None;
                if let Some(tab) = self.strip.get_mut(id) {
                    if should_apply_zoom(tab.zoom, factor) {
                        tab.zoom = factor;
                        if navigation::is_web_url(&tab.url) {
                            site = Some(navigation::host_of(&tab.url));
                        }
                        self.mark_dirty();
                        self.session_dirty = true;
                    }
                }
                if let Some(host) = site.filter(|host| !host.is_empty() && !self.private) {
                    remember_site_zoom(core, host, factor);
                }
            }
            #[cfg(windows)]
            ViewEvent::MediaCapture { audio, video } => {
                // Capture belongs to the view, not a tentative navigation.
                let capture = u8::from(audio) | (u8::from(video) << 1);
                if let Some(tab) = self.strip.get_mut(id) {
                    if tab.capture != capture {
                        tab.capture = capture;
                        self.mark_dirty();
                    }
                }
                if capture != 0 {
                    self.wake_for_work(id);
                }
            }
            ViewEvent::Fullscreen { on } => {
                if is_active {
                    self.set_page_fullscreen(on);
                }
            }
            ViewEvent::ProcessFailed { kind } if kind == "gpu" => {
                tracing::warn!(kind, "WebView process failed");
                self.after_gpu_failure(core);
            }
            ViewEvent::ProcessFailed { kind } if kind == "renderer_unresponsive" => {
                tracing::warn!(kind, "a page stopped responding");
                // As in other browsers: the user may wait, or reload it.
                let tag = format!("unresponsive:{id}");
                self.remove_infobars_tagged(&tag);
                self.add_tab_infobar(
                    id,
                    "warn",
                    &tag,
                    "infobar.unresponsive",
                    json!({}),
                    vec![InfobarAction {
                        id: "reload".into(),
                        label_key: "infobar.unresponsive_reload".into(),
                        primary: true,
                    }],
                );
            }
            ViewEvent::ProcessFailed { kind } => {
                tracing::warn!(kind, "WebView process failed");
                if kind == "renderer" || kind == "browser" {
                    if let Some(tab) = self.strip.get_mut(id) {
                        tab.state = TabState::Crashed;
                        tab.loading = false;
                        tab.audible = false;
                        tab.capture = 0;
                    }
                    if is_active {
                        self.toast("danger", "toast.tab_crashed", json!({}));
                    }
                    self.mark_dirty();
                    // Same reason fail_detached_downloads exists: no
                    // Finished event is coming for a download whose process
                    // just died, so it must be interrupted here or it is
                    // stuck "in progress" forever - and, once this tab is
                    // closed or reloaded, remove_view would otherwise park
                    // the already-dead view into `detached` to wait out a
                    // download that can never finish.
                    self.fail_downloads_of(core, view);
                }
            }
            ViewEvent::Focused { by_browser } => {
                if self.strip.active_id() != Some(id) {
                    // A report from a tab that isn't the one on screen any
                    // more - stale, or from a background tab the engine
                    // still tracks - must not dismiss whatever the tab
                    // actually on screen has open. ContextMenu (above)
                    // already guards itself the same way.
                    return;
                }
                // The user clicked into the page: dismiss any popup.
                //
                // But "the page got the focus" is also what the engine says,
                // some time later, when the browser itself focused the page
                // (after a tab switch, say) - and a popup opened in between
                // must not vanish for that. Nor for the very click that
                // opened this page's own menu: a right click focuses the
                // page too, and the engine may report it after the menu.
                /// A click into the page this soon after its menu opened is
                /// taken to be the click that opened it.
                const SAME_CLICK: std::time::Duration = std::time::Duration::from_millis(500);
                let own_menu = self
                    .page_menu()
                    .is_some_and(|menu| menu.tab == id && menu.opened.elapsed() < SAME_CLICK);
                if !by_browser {
                    self.close_extension_popup("the page got the focus", false);
                }
                if self.overlay_kind().is_none() {
                    return;
                }
                // Nor for the click that selected text the bar is shown for.
                let own_selection = self.selection_just_opened();
                if by_browser || own_menu || own_selection {
                    tracing::debug!(
                        by_browser,
                        own_menu,
                        own_selection,
                        "focus report closes no popup"
                    );
                } else {
                    self.dismiss_overlay(core, "the page got the focus");
                }
            }
            // Reported for extension windows only.
            ViewEvent::FocusLost => {}
            ViewEvent::CloseRequested => self.close_tab(core, id),
            // Only the tab in front has a pointer over it.
            ViewEvent::StatusText { text } => {
                if is_active {
                    if text.is_empty() {
                        self.show_status("", false);
                    } else {
                        let text = core.to_display_url(&text);
                        let dark = core.appearance().dark;
                        self.show_status(&text, dark);
                    }
                }
            }
            ViewEvent::LoginRequired {
                request,
                origin,
                realm,
            } => {
                if self.infobars.ask_login(id, request, &origin, &realm) {
                    self.mark_dirty();
                }
            }
            ViewEvent::Dialog {
                request,
                kind,
                origin,
                message,
                default_text,
            } => {
                // In a bar of the tab that asked: shown while that tab is in
                // front; the page waits (the engine holds it) until it is
                // answered, or refused when the tab closes or moves on.
                if self
                    .infobars
                    .ask_dialog(id, request, &origin, &kind, &message, &default_text)
                {
                    self.mark_dirty();
                }
            }
            #[cfg(windows)]
            ViewEvent::PermissionGone { request } => {
                if self.infobars.permission_gone(id, request) {
                    self.mark_dirty();
                }
            }
            ViewEvent::DialogGone { request } => {
                // The page went on: its question is gone from the tab.
                if self.infobars.dialog_gone(id, request) {
                    self.mark_dirty();
                }
            }
            ViewEvent::LoginGone { request } => {
                if self.infobars.login_gone(id, request) {
                    self.mark_dirty();
                }
            }
            ViewEvent::Permission {
                request,
                origin,
                kind,
                context,
            } => self.on_permission_request(core, id, request, origin, kind, context),
            ViewEvent::ExternalStarting { url } => {
                let scheme = external_scheme_of(&url);
                let meta = self.nav.entry(id).or_default();
                meta.external_uri_at = Some(Instant::now());
                meta.external_nav = Some((scheme, false));
            }
            ViewEvent::ExternalProtocol {
                url,
                origin,
                scheme,
                app_name,
                user_initiated,
            } => self.on_external_protocol(
                core,
                id,
                &url,
                &origin,
                &scheme,
                &app_name,
                user_initiated,
            ),
            ViewEvent::ContextMenu {
                request,
                x,
                y,
                items,
                target,
            } => {
                if self.strip.active_id() != Some(id) {
                    tracing::debug!(request, on_screen = false, "page menu requested");
                    if let Some(view) = self.view(id) {
                        view.select_context_menu_item(request, None);
                    }
                    return;
                }
                let mut config = core.menu_config();
                // Another window starts on the default route: not offered
                // from a tab bound to a proxy, whose links stay on it.
                let (unbound, web_page) = self.strip.get(id).map_or((false, false), |tab| {
                    (
                        tab.proxy_id().is_none(),
                        tab.url.starts_with("http://") || tab.url.starts_with("https://"),
                    )
                });
                config.private_window = unbound;
                config.new_window = unbound;
                config.web_page = web_page;
                let menu = super::context_menu::build(&target, &config, &items);
                tracing::debug!(
                    request,
                    rows = menu.rows.len(),
                    on_screen = true,
                    "page menu requested"
                );
                if menu.rows.is_empty() {
                    // Nothing to offer: let the engine go on without a choice.
                    if let Some(view) = self.view(id) {
                        view.select_context_menu_item(request, None);
                    }
                } else {
                    self.open_page_menu(core, id, request, (x, y), menu);
                }
            }
            ViewEvent::FindResult { active, matches } => {
                // Only the tab whose page the find bar searches.
                if is_active && self.find.open {
                    self.find.matches = matches;
                    self.find.active = active.min(matches);
                    self.find.counted = true;
                    self.mark_dirty();
                }
            }
            ViewEvent::Blocked { .. } => {
                if let Some(tab) = self.strip.get_mut(id) {
                    tab.blocked = tab.blocked.saturating_add(1);
                    core.metrics.count_blocked(1);
                    self.mark_dirty();
                }
            }
            ViewEvent::ExternalBlocked { .. } => {
                let meta = self.nav.entry(id).or_default();
                meta.external_uri_at = Some(Instant::now());
                // Answered: the policy's toast says why nothing opened.
                if let Some((_, seen)) = meta.external_nav.as_mut() {
                    *seen = true;
                }
                if is_active {
                    self.toast("warn", "toast.blocked_scheme", json!({}));
                }
            }
            ViewEvent::Login {
                source_url,
                message,
            } => self.on_login_message(core, id, &source_url, message),
            ViewEvent::CertificateError { url } => {
                self.nav.entry(id).or_default().cert_error_host = Some(navigation::host_of(&url));
                self.mark_dirty();
            }
            ViewEvent::Ipc { .. }
            | ViewEvent::Command(_)
            | ViewEvent::Download(_)
            | ViewEvent::RuntimeUpdated
            | ViewEvent::FileDialogOpening => {}
        }
    }

    /// A navigation ended because its response is being downloaded: the tab
    /// stays on the page it was showing and gets that page's address back.
    fn settle_download_navigation(&mut self, core: &mut Core, id: TabId) {
        let meta = self.nav.entry(id).or_default();
        meta.pending_url = None;
        meta.aborted = None;
        meta.became_download = false;
        self.finish_navigation(core, id, false);
        let committed = self.views.get(&id).map(|view| view.url());
        match committed.as_deref().filter(|url| !url.is_empty()) {
            Some(url) => self.apply_url(core, id, url),
            None => {
                if let Some(tab) = self.strip.get_mut(id) {
                    tab.url = String::new();
                }
            }
        }
        if let Some(tab) = self.strip.get_mut(id) {
            tab.loading = false;
        }
        self.mark_dirty();
        self.session_dirty = true;
    }

    /// A navigation was handed off to an external URI scheme handler (or
    /// blocked by policy): keep the tab on its existing page without showing a
    /// "Connection lost" error page.
    fn settle_aborted_external_navigation(&mut self, core: &mut Core, id: TabId) {
        self.settle_download_navigation(core, id);
    }

    /// Next deadline for a pending aborted-navigation grace check, if any.
    pub(crate) fn next_abort_deadline() -> Option<Instant> {
        ABORT_QUEUE.with(|queue| queue.borrow().next_deadline())
    }

    /// Takes all aborted-navigation checks whose grace period has elapsed.
    pub(crate) fn take_due_aborts(now: Instant) -> Vec<(tao::window::WindowId, TabId)> {
        ABORT_QUEUE.with(|queue| queue.borrow_mut().take_due(now))
    }

    /// Next deadline for a debounced history title write, if any.
    pub(crate) fn next_title_flush_deadline() -> Option<Instant> {
        TITLE_DEBOUNCER.with(|d| d.borrow().next_deadline())
    }

    /// Takes all debounced history title writes whose interval has elapsed.
    pub(crate) fn take_due_titles(now: Instant) -> Vec<(String, String)> {
        TITLE_DEBOUNCER.with(|d| {
            let mut debouncer = d.borrow_mut();
            if debouncer.next_deadline().is_none_or(|due| due > now) {
                return Vec::new();
            }
            debouncer.take_due(now)
        })
    }

    /// Drains every pending debounced history title write (used during exit).
    pub(crate) fn flush_all_pending_titles() -> Vec<(String, String)> {
        TITLE_DEBOUNCER.with(|d| d.borrow_mut().take_all())
    }

    /// The grace period for an aborted navigation is over and no download
    /// claimed it: it was a failed page load after all.
    pub fn resolve_aborted_navigation(&mut self, core: &mut Core, id: TabId) {
        // get_mut, not entry().or_default(): this runs from a delayed
        // timer, not synchronously with a live WebView event, so the tab
        // may already be closed - and closing one already removes its
        // entry (window.rs, close_tab). Recreating an empty one here just
        // to read None from it would leak it for good, since nothing ever
        // closes a tab a second time.
        let Some(meta) = self.nav.get_mut(&id) else {
            return;
        };
        if meta
            .external_uri_at
            .is_some_and(|at| at.elapsed() < Duration::from_secs(5))
        {
            meta.aborted = None;
            self.settle_aborted_external_navigation(core, id);
            return;
        }
        if let Some((url, status)) = meta.aborted.take() {
            self.fail_navigation(core, id, &url, status);
        }
    }

    /// The download `resolve_aborted_navigation` gave up waiting for
    /// arrived after all - late enough that the tab is already showing the
    /// connection-aborted error in its place. Goes back to the page the
    /// tab showed before, the same page the browser's own Back would reach
    /// right now: `show_error_page` replaced the failed attempt's own
    /// entry, not the one before it. Left alone if there is nowhere to go
    /// back to (a tab whose first navigation ever was this one) - no
    /// worse than today, rather than guessing at a page to put there.
    fn recover_stale_error_page(&mut self, id: TabId) {
        let Some(view) = self.views.get(&id) else {
            return;
        };
        if !view.can_go_back() {
            return;
        }
        view.go_back();
        if let Some(tab) = self.strip.get_mut(id) {
            tab.error = None;
        }
        self.mark_dirty();
    }

    /// The site answered the navigation with an error status and sent no
    /// document with it. The browser's error page says what the site said.
    fn show_empty_answer(
        &mut self,
        core: &mut Core,
        id: TabId,
        url: &str,
        kind: navigation::NavErrorKind,
        http_status: i32,
    ) {
        let code = match kind {
            navigation::NavErrorKind::Unknown => navigation::errors::HTTP_ERROR_CODE,
            other => other.code(),
        };
        let meta = self.nav.entry(id).or_default();
        let failed_url = meta
            .pending_url
            .take()
            .filter(|u| !u.is_empty() && !u.starts_with("velocity://"))
            .unwrap_or_else(|| core.to_display_url(url));
        meta.https_upgraded = false;
        meta.http_asked = false;
        tracing::debug!(http_status, code, "an error answer without a document");
        self.finish_navigation(core, id, false);
        self.show_error_page(core, id, &failed_url, code, &format!("HTTP {http_status}"));
    }

    /// Handles a failed main-frame navigation: retry over HTTP where that is
    /// reasonable, otherwise the error page.
    fn fail_navigation(&mut self, core: &mut Core, id: TabId, url: &str, error_status: i32) {
        let kind = classify_web_error(error_status);
        if !kind.shows_error_page() || internal::is_internal_platform_url(core.flavor, url) {
            // Cancelled navigations and failures of our own pages are not
            // replaced by an error page. The tab still shows what it showed
            // before, and must say so: the address the navigation was headed
            // for (typed, or refused halfway by the navigation policy) is
            // not where the tab is.
            self.nav.entry(id).or_default().pending_url = None;
            self.apply_url(core, id, url);
            return;
        }
        let meta = self.nav.entry(id).or_default();
        let failed_url = meta
            .pending_url
            .take()
            .filter(|u| !u.is_empty() && !u.starts_with("velocity://"))
            .unwrap_or_else(|| core.to_display_url(url));
        let upgraded = std::mem::take(&mut meta.https_upgraded);
        let http_asked = std::mem::take(&mut meta.http_asked);
        let typed = meta.typed;
        self.finish_navigation(core, id, false);
        // Behind the gateway the engine only knows that "the proxy" would
        // not connect. What really went wrong is in the router's books.
        let recorded = self.gateway_problem_code(core, id, &failed_url);
        // When the route itself is the problem, plain HTTP would fare no
        // better - and must not be tried as if the site had failed.
        let route_problem = matches!(recorded, Some("proxy_blocked" | "proxy_auth"));
        if upgraded && navigation::https_attempt_falls_back(kind, http_asked) && !route_problem {
            if let Some(fallback) = http_fallback(&failed_url) {
                tracing::info!("HTTPS first failed; going on to the address over HTTP");
                // Not tried over HTTPS again in this run (a private
                // window's visits are not kept even so).
                if !self.private {
                    core.http_only_hosts
                        .insert(navigation::host_of(&failed_url));
                }
                self.navigate_display(core, id, &fallback, typed, false);
                return;
            }
        }
        let code = recorded.unwrap_or(kind.code());
        self.show_error_page(
            core,
            id,
            &failed_url,
            code,
            &format!("status {error_status}"),
        );
    }

    /// Does the tab reach the network through a gateway?
    fn behind_gateway(&self, core: &Core, id: TabId) -> bool {
        self.strip.get(id).is_some_and(|tab| {
            tab.proxy_id().is_some() || core.proxy.default_gateway_port().is_some()
        })
    }

    /// The error-page code for what the gateway recorded about the host of
    /// `url` just now, if the tab is behind a gateway and it recorded
    /// anything.
    fn gateway_problem_code(&self, core: &Core, id: TabId, url: &str) -> Option<&'static str> {
        /// A failure reported by the engine follows the gateway's refusal
        /// at once; anything older belongs to an earlier attempt.
        const JUST_NOW: std::time::Duration = std::time::Duration::from_secs(10);
        if !self.behind_gateway(core, id) {
            return None;
        }
        let host = navigation::host_of(url);
        let problem = core.proxy.router().recent_problem(&host, JUST_NOW)?;
        navigation::errors::code_for_gateway_problem(&problem.code)
    }

    /// Is the document that just loaded the gateway's own answer to a
    /// plain-HTTP request it would not forward? Returns the error-page code.
    fn gateway_refusal(
        &self,
        core: &Core,
        id: TabId,
        url: &str,
        http_status: i32,
    ) -> Option<&'static str> {
        // Only plain HTTP is ever answered by the gateway with a document,
        // and only with these statuses.
        if !url.starts_with("http://") || !matches!(http_status, 400 | 403 | 405 | 502 | 503 | 504)
        {
            return None;
        }
        self.gateway_problem_code(core, id, url)
    }

    /// Updates a tab's URL from a platform URL reported by its WebView.
    fn apply_url(&mut self, core: &mut Core, id: TabId, platform_url: &str) {
        if platform_url.is_empty() {
            return;
        }
        let display = core.to_display_url(platform_url);
        // Whether the tab shows an error is read off the document it shows,
        // not kept on the side: events of the page that is being replaced
        // can still arrive after the error page was asked for, and whatever
        // order they come in, the last word is the document that is there.
        // (Only the browser opens the error page, so its address - and the
        // code in it - is the browser's own.)
        let error = internal::parse_error_page_url(core.flavor, platform_url)
            .map(|info| info.code)
            .filter(|code| !code.is_empty());
        let Some(tab) = self.strip.get_mut(id) else {
            return;
        };
        let error_changed = tab.error != error;
        if error_changed {
            tab.error = error;
        }
        if tab.url == display {
            if error_changed {
                self.mark_dirty();
            }
            return;
        }
        let old_host = navigation::host_of(&tab.url);
        let new_host = navigation::host_of(&display);
        let host_changed = old_host != new_host;
        tab.url = display;
        tab.security = navigation::display_url(&tab.url).security;
        if host_changed {
            // A site opens at the zoom chosen for it (100% if none was).
            let zoom = core.site_zoom.get(&new_host).copied().unwrap_or(1.0);
            if (zoom - tab.zoom).abs() > 0.001 {
                tab.zoom = zoom;
                if let Some(view) = self.views.get(&id) {
                    view.zoom(zoom);
                }
            }
            // And at the volume chosen for it (put in when its page has
            // loaded, see LoadFinished).
            tab.volume = super::volume::volume_for_site(core.site_volume.get(&new_host).copied());
            if !self.private {
                let want_muted = !new_host.is_empty() && core.site_muted.contains(&new_host);
                if want_muted && !tab.muted {
                    tab.muted = true;
                    if let Some(view) = self.views.get(&id) {
                        view.set_muted(true);
                    }
                }
            }
            tab.favicon = core.favicon_for_host(&new_host).cloned();
            self.chrome_event(
                "favicon",
                &json!({ "id": id, "data": tab_favicon(self, id) }),
            );
        }
        self.mark_dirty();
        self.session_dirty = true;
        self.refresh_bookmarked(core, id);
    }

    /// Asynchronously refreshes the "is this page bookmarked" flag of a tab.
    pub fn refresh_bookmarked(&mut self, core: &mut Core, id: TabId) {
        let Some(tab) = self.strip.get(id) else {
            return;
        };
        let url = tab.url.clone();
        let window = self.id();
        let lookup_url = url.clone();
        core.db_then(
            move |conn| Ok(crate::bookmarks::is_bookmarked(conn, &lookup_url).unwrap_or(false)),
            move |app, result| {
                let Some(win) = app.windows.get_mut(&window) else {
                    return;
                };
                // Only apply if the tab is still on the URL we asked about.
                if win.strip.get(id).map(|t| t.url.as_str()) != Some(url.as_str()) {
                    return;
                }
                let bookmarked = result.unwrap_or(false);
                let meta = win.nav.entry(id).or_default();
                if meta.bookmarked != bookmarked {
                    meta.bookmarked = bookmarked;
                    win.mark_dirty();
                }
            },
        );
    }

    fn refresh_history_buttons(&mut self, id: TabId) {
        // Engines without a history-changed event are polled when a load ends.
        if cfg!(windows) {
            return;
        }
        let Some(view) = self.view(id) else { return };
        let (back, forward) = (view.can_go_back(), view.can_go_forward());
        if let Some(tab) = self.strip.get_mut(id) {
            tab.can_go_back = back;
            tab.can_go_forward = forward;
        }
    }

    /// Bookkeeping when a top-level navigation ends: timing and history.
    fn finish_navigation(&mut self, core: &mut Core, id: TabId, success: bool) {
        let Some(tab) = self.strip.get(id) else {
            return;
        };
        let is_error = tab.error.is_some();
        let meta = self.nav.entry(id).or_default();
        let typed = std::mem::take(&mut meta.typed);
        if success {
            meta.pending_url = None;
            meta.https_upgraded = false;
            meta.http_asked = false;
        }
        let Some(started) = meta.started.take() else {
            // No navigation was in flight (e.g. a same-document change).
            return;
        };
        if self.private || is_error || !history::should_record(&tab.url) {
            return;
        }
        core.metrics.record_navigation(
            &navigation::host_of(&tab.url),
            started.elapsed().as_secs_f64() * 1000.0,
            success,
        );
        if success {
            let url = tab.url.clone();
            let title = tab.title.clone();
            let transition = if typed {
                Transition::Typed
            } else {
                Transition::Link
            };
            tracing::debug!(tab = id, len = url.len(), "a visit goes into the history");
            core.db.execute("record history visit", move |conn| {
                history::record_visit(conn, &url, &title, now_ms(), transition).map(|_| ())
            });
        }
    }

    // ------------------------------------------------------------- downloads --

    fn mark_nav_became_download(&mut self, core: &mut Core, view: ViewId) -> Option<(TabId, bool)> {
        let tab = self.view_tabs.get(&view).copied()?;
        let meta = self.nav.entry(tab).or_default();
        let settled_or_started = if meta.aborted.is_some() {
            self.settle_download_navigation(core, tab);
            true
        } else if meta.started.is_some() {
            meta.became_download = true;
            true
        } else {
            false
        };
        Some((tab, settled_or_started))
    }

    pub(crate) fn on_download_event(
        &mut self,
        core: &mut Core,
        view: ViewId,
        event: DownloadEvent,
    ) {
        match event {
            DownloadEvent::Started {
                key,
                url,
                path,
                mime,
                total_bytes,
            } => {
                // A navigation of this view became this download. Depending
                // on the engine's timing it has either just been reported as
                // aborted, or is still in flight.
                let view_tab = self.mark_nav_became_download(core, view);
                if let Some((tab, settled_or_started)) = view_tab {
                    self.wake_for_work(tab);
                    if !settled_or_started
                        && self
                            .strip
                            .get(tab)
                            .is_some_and(|t| stale_error_page_for(t.error.is_some(), &t.url, &url))
                    {
                        self.recover_stale_error_page(tab);
                    }
                }
                let name = file_name(&path);
                // Numbered here and written down in the background: the
                // progress that follows at once is routed by this number,
                // and its writes queue up behind this one. (Waiting for the
                // database held the window still while it was busy.)
                // Where it was made goes with it: a private window lists
                // only its own, and "Retry" goes by the tab's own route
                // (an extension's window has the default one).
                let origin = downloads::Origin {
                    private: self.private,
                    context: view_tab
                        .and_then(|(tab, _)| self.strip.get(tab))
                        .map_or_else(|| DEFAULT_CONTEXT.to_string(), |tab| tab.context.clone()),
                };
                core.last_download_id += 1;
                let row = core.last_download_id;
                core.db.execute("record a download", move |conn| {
                    downloads::insert_with_id(conn, row, &url, &path, &mime, total_bytes, &origin)
                });
                core.downloads_live.insert(
                    row,
                    LiveDownload {
                        received: 0,
                        total: total_bytes,
                        private: self.private,
                        last_persisted: Some(Instant::now()),
                        last_state: Some(DownloadState::InProgress),
                    },
                );
                if core.settings.notify_on_download_start {
                    self.toast("info", "toast.download_started", json!({ "name": name }));
                }
                self.downloads.insert((view, key), (row, name));
                core.queue(AppAction::DownloadsChanged {
                    private: self.private,
                });
            }
            DownloadEvent::ChoosePath { request, suggested } => {
                // The navigation that became this download ends here, as
                // it does once a download starts: the dialog may stay open
                // long after the engine reported it aborted.
                let _ = self.mark_nav_became_download(core, view);
                // One dialog at a time: a second download asks once the
                // first is answered.
                self.save_queue.push_back((view, request, suggested));
                self.next_save_dialog(core);
            }
            DownloadEvent::StorePackage { id, store } => {
                // Like any download, the navigation that started it ends
                // here and the tab keeps its page.
                let _ = self.mark_nav_became_download(core, view);
                let offer = id.map(|id| crate::extensions::webstore::Reference {
                    id,
                    store: Some(store),
                });
                self.offer_store_extension(core, offer);
            }
            DownloadEvent::Progress {
                key,
                received_bytes,
                total_bytes,
                paused,
                interrupted,
            } => {
                let Some(&(row, _)) = self.downloads.get(&(view, key)) else {
                    return;
                };
                // CEF reports interruption separately from a user pause.
                // Both wait for Resume, and interruption carries an error.
                let paused = paused || interrupted.is_some();
                let state = if paused {
                    DownloadState::Paused
                } else {
                    DownloadState::InProgress
                };
                let now = Instant::now();
                let (prev, total_bytes, persist) = match core.downloads_live.get_mut(&row) {
                    Some(live) => {
                        let prev = *live;
                        let total_bytes = if total_bytes > 0 {
                            total_bytes
                        } else if prev.total > 0 {
                            prev.total
                        } else {
                            total_bytes
                        };
                        let persist = should_persist_download_progress(
                            Some(&prev),
                            total_bytes,
                            state,
                            interrupted.is_some(),
                            now,
                        );
                        live.received = received_bytes;
                        live.total = total_bytes;
                        live.private = self.private;
                        if persist {
                            live.last_persisted = Some(now);
                            live.last_state = Some(state);
                        }
                        (Some(prev), total_bytes, persist)
                    }
                    None => {
                        let persist = should_persist_download_progress(
                            None,
                            total_bytes,
                            state,
                            interrupted.is_some(),
                            now,
                        );
                        core.downloads_live.insert(
                            row,
                            LiveDownload {
                                received: received_bytes,
                                total: total_bytes,
                                private: self.private,
                                last_persisted: persist.then_some(now),
                                last_state: persist.then_some(state),
                            },
                        );
                        (None, total_bytes, persist)
                    }
                };
                if persist {
                    core.db.execute("download progress", move |conn| {
                        downloads::update_progress(
                            conn,
                            row,
                            received_bytes,
                            total_bytes,
                            state,
                            interrupted.as_deref(),
                        )
                    });
                    if state == DownloadState::InProgress
                        && prev.is_some_and(|p| p.last_state == Some(state))
                    {
                        core.queue(AppAction::DownloadProgress(row));
                    } else {
                        core.queue(AppAction::DownloadsChanged {
                            private: self.private,
                        });
                    }
                }
            }
            DownloadEvent::Finished {
                key,
                path,
                success,
                cancelled,
                error,
                received_bytes,
                total_bytes,
            } => {
                let Some((row, name)) = self.downloads.remove(&(view, key)) else {
                    return;
                };
                core.downloads_live.remove(&row);
                let state = if success {
                    DownloadState::Completed
                } else if cancelled {
                    DownloadState::Cancelled
                } else {
                    DownloadState::Interrupted
                };
                // A failed transfer may still have a temporary path.
                let path = path.filter(|_| success);
                let check_size = path
                    .as_ref()
                    .filter(|_| received_bytes <= 0 && total_bytes <= 0)
                    .cloned();
                if let Some(path) = &path {
                    self.toast(
                        "ok",
                        "toast.download_complete",
                        json!({ "name": file_name(path) }),
                    );
                } else if !cancelled {
                    // The name the download started with: a failed one
                    // reports no path.
                    if name.is_empty() {
                        self.toast("danger", "toast.download_failed_unnamed", json!({}));
                    } else {
                        self.toast("danger", "toast.download_failed", json!({ "name": name }));
                    }
                }
                core.db.execute("finish download", move |conn| {
                    downloads::finish_with_bytes(
                        conn,
                        row,
                        state,
                        path.as_deref(),
                        error.as_deref(),
                        received_bytes,
                        total_bytes,
                    )
                });
                // A missing size must not hold up the finish event or the
                // profile database while waiting for a network drive.
                if let Some(path) = check_size {
                    check_download_size(core, row, path, self.private);
                }
                self.release_detached(view);
                core.queue(AppAction::DownloadsChanged {
                    private: self.private,
                });
            }
        }
    }

    /// A view whose process just failed can never report `Finished` for
    /// whatever it was downloading. Interrupts each of the view's downloads
    /// the same way a real `Finished { success: false, .. }` would.
    pub(super) fn fail_downloads_of(&mut self, core: &mut Core, view: ViewId) {
        let failing: Vec<(u64, i64, String)> = self
            .downloads
            .iter()
            .filter(|((v, _), _)| *v == view)
            .map(|((_, key), (row, name))| (*key, *row, name.clone()))
            .collect();
        let changed = !failing.is_empty();
        for (key, row, name) in failing {
            self.downloads.remove(&(view, key));
            core.downloads_live.remove(&row);
            core.db.execute("finish download", move |conn| {
                downloads::finish(conn, row, DownloadState::Interrupted, None, None)
            });
            if name.is_empty() {
                self.toast("danger", "toast.download_failed_unnamed", json!({}));
            } else {
                self.toast("danger", "toast.download_failed", json!({ "name": name }));
            }
        }
        if changed {
            core.queue(AppAction::DownloadsChanged {
                private: self.private,
            });
        }
    }

    /// The window is being closed for good while it still has transfers
    /// running (the user chose "Close anyway"). Its WebViews go with it and
    /// would never report how those transfers ended, so each one is
    /// cancelled in the engine and recorded as interrupted here - not left
    /// "in progress" until the next start.
    pub(crate) fn abandon_downloads(&mut self, core: &mut Core) {
        if self.downloads.is_empty() {
            return;
        }
        for ((view, key), (row, _)) in std::mem::take(&mut self.downloads) {
            if let Some(content) = self.view_by_id(view) {
                content.control_download(key, crate::webview::host::DownloadAction::Cancel);
            } else if let Some(popup) = self.extension_popup_view_by_id(view) {
                popup.control_download(key, crate::webview::host::DownloadAction::Cancel);
            }
            core.downloads_live.remove(&row);
            core.db.execute("finish download", move |conn| {
                downloads::finish(
                    conn,
                    row,
                    DownloadState::Interrupted,
                    None,
                    Some("window_closed"),
                )
            });
        }
        core.queue(AppAction::DownloadsChanged {
            private: self.private,
        });
    }

    /// A detached WebView whose process just failed: its downloads are
    /// interrupted the same way any other view's would be, then the view
    /// itself is dropped outright. `release_detached`'s own "wait until
    /// downloads are done" check would otherwise hold it forever, since the
    /// one thing that would ever clear a view's own idea of "still
    /// downloading" is the Finished event that now never arrives.
    fn fail_detached_downloads(&mut self, core: &mut Core, view: ViewId) {
        self.fail_downloads_of(core, view);
        self.drop_detached(view);
    }

    // ----------------------------------------------------------- permissions --

    fn on_permission_request(
        &mut self,
        core: &mut Core,
        id: TabId,
        request: u64,
        origin: String,
        kind: String,
        context: crate::webview::events::PermissionContext,
    ) {
        let site = navigation::origin_of(&origin).unwrap_or_default();
        // Internal pages are never asked through this path, and requests from
        // origins we cannot name are denied.
        if site.is_empty() {
            self.resolve_permission(id, request, Some(false));
            return;
        }
        if matches!(kind.as_str(), "screen" | "screen_and_microphone") {
            self.resolve_permission(id, request, Some(false));
            if self
                .infobars
                .add(
                    Some(id),
                    "info",
                    &format!("capture-unavailable:{id}"),
                    "permission.screen_unavailable",
                    serde_json::json!({}),
                    Vec::new(),
                )
                .1
            {
                self.mark_dirty();
            }
            return;
        }
        let capture = matches!(
            kind.as_str(),
            "camera"
                | "microphone"
                | "camera_and_microphone"
                | "camera_and_ptz"
                | "camera_pan_tilt_zoom"
        );
        let mut embedded = None;
        if capture {
            let Some(top) = context.top_origin.filter(|origin| {
                self.strip
                    .get(id)
                    .and_then(|tab| navigation::origin_of(&tab.url))
                    .as_ref()
                    == Some(origin)
            }) else {
                self.resolve_permission(id, request, Some(false));
                return;
            };
            if site != top {
                embedded = Some(top);
            }
        }
        let decision = match kind.as_str() {
            "camera_and_ptz" => combined_capture_permission(
                core.permission_for(&site, "camera"),
                core.permission_for(&site, "camera_pan_tilt_zoom"),
            ),
            "camera_and_microphone" => combined_capture_permission(
                core.permission_for(&site, "camera"),
                core.permission_for(&site, "microphone"),
            ),
            _ => core.permission_for(&site, &kind),
        };
        let stored = effective_stored_permission(decision, self.private)
            .filter(|allow| !*allow || embedded.is_none());
        if let Some(allow) = stored {
            self.resolve_permission(id, request, Some(allow));
            return;
        }
        if kind == "notifications"
            && auto_deny_notification(
                core.settings.block_notification_requests,
                context.user_initiated,
            )
        {
            // Blocked globally in Settings, or requested without a user gesture.
            self.resolve_permission(id, request, Some(false));
            return;
        }
        // The question belongs to the tab that asked: it is shown only while
        // that tab is in front, so that "Allow" always answers the site on
        // screen. From a background tab the request waits (the engine holds
        // it) until the user comes to the tab; if the tab closes or loads
        // another document first, it is refused (`forget_tab_requests`).
        let added = if let Some(top) = embedded {
            self.infobars
                .ask_embedded_permission(id, request, &site, &kind, &top)
        } else {
            self.infobars.ask_permission(id, request, &site, &kind)
        };
        if added {
            self.mark_dirty();
        }
    }

    /// Answers a site's request for a login.
    pub fn answer_login(&mut self, id: TabId, request: u64, login: Option<(&str, &str)>) {
        if let Some(view) = self.view(id) {
            view.answer_login(request, login);
        }
    }

    /// Answers a page's dialog: "OK" (with what was typed into a prompt) or
    /// not.
    pub fn answer_dialog(&mut self, id: TabId, request: u64, ok: bool, text: Option<&str>) {
        if let Some(view) = self.view(id) {
            view.answer_dialog(request, ok, text);
        }
    }

    /// Answers a pending permission request of a tab.
    pub fn resolve_permission(&mut self, id: TabId, request: u64, allow: Option<bool>) {
        if let Some(view) = self.view(id) {
            view.resolve_permission(request, allow);
        }
    }

    /// Handles a request from a tab to launch an external application via a
    /// custom URI scheme. The engine's launch is already cancelled: the
    /// application is started here, once the user agrees (or has agreed for
    /// the site before).
    #[allow(clippy::too_many_arguments)]
    fn on_external_protocol(
        &mut self,
        core: &mut Core,
        id: TabId,
        url: &str,
        origin: &str,
        scheme: &str,
        app_name: &str,
        user_initiated: bool,
    ) {
        let meta = self.nav.entry(id).or_default();
        meta.external_uri_at = Some(Instant::now());
        if let Some((_, seen)) = meta.external_nav.as_mut() {
            *seen = true;
        }
        if scheme.is_empty() || url.is_empty() {
            return;
        }
        let site = navigation::origin_of(origin).unwrap_or_default();
        if !site.is_empty() {
            let kind = format!("external:{scheme}");
            if effective_stored_permission(core.permission_for(&site, &kind), self.private)
                == Some(true)
            {
                self.launch_external(core, url, app_name);
                return;
            }
        }
        let limiter_key = if site.is_empty() {
            scheme
        } else {
            site.as_str()
        };
        if !allow_external_prompt(limiter_key, user_initiated) {
            tracing::debug!(
                origin = %site,
                scheme,
                user_initiated,
                "external protocol prompt rate-limited"
            );
            return;
        }
        if self.infobars.ask_external(id, &site, scheme, app_name, url) {
            self.mark_dirty();
        }
    }

    /// Shows the system's "Save as" dialog for the next download waiting
    /// for one, unless a dialog of the window is open, and settles that
    /// download with the answer. Explicit image saves require a confirmed
    /// destination even if the system dialog fails.
    pub(crate) fn next_save_dialog(&mut self, core: &mut Core) {
        while !self.save_dialog_open {
            let Some((view, request, suggested)) = self.save_queue.pop_front() else {
                return;
            };
            // A tab closed meanwhile cancelled its download.
            if self.view_by_id(view).is_none() {
                continue;
            }
            #[cfg(all(windows, feature = "cef-engine"))]
            let explicit = self
                .view_by_id(view)
                .is_some_and(|tab| tab.is_image_save(request));
            #[cfg(not(all(windows, feature = "cef-engine")))]
            let explicit = false;
            #[cfg(windows)]
            let owner = {
                use tao::platform::windows::WindowExtWindows;
                self.window.hwnd()
            };
            #[cfg(not(windows))]
            let owner = 0;
            let window = self.window.id();
            let events = core.events.clone();
            let fallback = suggested.clone();
            let started = crate::app::shell::platform::pick_save_path(
                owner,
                &suggested,
                move |picked| {
                    let failed = explicit && picked.is_err();
                    let path = match picked {
                        Err(err) if explicit => {
                            tracing::warn!(%err, "image save dialog failed");
                            None
                        }
                        Ok(path) => path.map(crate::downloads::DownloadTarget::selected),
                        Err(err) => {
                            tracing::warn!(%err, "save dialog failed; saving to the downloads folder");
                            Some(unique_download_path(&fallback))
                        }
                    };
                    let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(
                        move |shell| {
                            // The dialog belongs to the original window, but
                            // the callback follows its tab across moves.
                            let owner = *shell.core.view_windows.get(&view).unwrap_or(&window);
                            let owner_win = shell.windows.get(&owner);
                            let tab = owner_win.and_then(|w| w.view_by_id(view));
                            if let Some(view) = tab {
                                view.resolve_download_path(request, path);
                            }
                            if failed {
                                if let Some(target) = owner_win {
                                    target.toast(
                                        "error",
                                        "toast.download_failed_unnamed",
                                        json!({}),
                                    );
                                }
                            }
                            if let Some(win) = shell.windows.get_mut(&window) {
                                win.save_dialog_open = false;
                                win.next_save_dialog(&mut shell.core);
                            }
                        },
                    )));
                },
            );
            match started {
                Ok(()) => self.save_dialog_open = true,
                Err(err) if explicit => {
                    tracing::warn!(%err, "image save dialog unavailable");
                    if let Some(view) = self.view_by_id(view) {
                        view.resolve_download_path(request, None);
                    }
                    self.toast("danger", "toast.download_failed_unnamed", json!({}));
                }
                Err(err) => {
                    tracing::warn!(%err, "save dialog unavailable; saving to the downloads folder");
                    if let Some(view) = self.view_by_id(view) {
                        view.resolve_download_path(request, Some(unique_download_path(&suggested)));
                    }
                }
            }
        }
    }

    /// Hands `url` to the application registered for its scheme, through the
    /// shell (as Edge does after its own dialog). A failure is told in a
    /// toast of this window.
    pub fn launch_external(&mut self, core: &mut Core, url: &str, app_name: &str) {
        if crate::security::url_policy::decide_external(url, true)
            != crate::security::url_policy::ExternalDecision::Prompt
        {
            return;
        }
        let events = core.events.clone();
        let window = self.window.id();
        let app = app_name.to_string();
        crate::app::shell::platform::launch_protocol(url, move |result| {
            if let Err(err) = result {
                tracing::warn!(%err, "external application did not start");
                let _ =
                    events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |shell| {
                        if let Some(win) = shell.windows.get_mut(&window) {
                            win.toast("danger", "toast.external_failed", json!({ "app": app }));
                        }
                    })));
            }
        });
    }

    // --------------------------------------------------------------- overlay --

    /// Closes the popup and settles whatever request it was answering.
    pub fn dismiss_overlay(&mut self, core: &mut Core, why: &'static str) {
        if let Some((kind, request)) = self.close_overlay(core, why) {
            if kind == "page_menu" {
                self.page_menu = None;
                if let (Some(request), Some(view)) = (request, self.active_view()) {
                    view.select_context_menu_item(request, None);
                }
            }
        }
    }

    // -------------------------------------------------------------- commands --

    /// Executes a browser command in this window.
    pub fn run_command(&mut self, core: &mut Core, command: Command) {
        let active = self.strip.active_id();
        match command {
            Command::NewTab => {
                let at = if core.settings.new_tab_next_to_current {
                    InsertAt::AfterActive
                } else {
                    InsertAt::End
                };
                self.open_tab(core, "velocity://newtab", at, true, None, DEFAULT_CONTEXT);
            }
            Command::CloseTab => {
                if let Some(id) = active {
                    self.close_tab(core, id);
                }
            }
            Command::ReopenClosedTab => self.reopen_closed_tab(core),
            Command::DuplicateTab => {
                if let Some(id) = active {
                    self.duplicate_tab(core, id);
                }
            }
            Command::TogglePinTab => {
                if let Some(tab) = self.strip.active() {
                    let (id, pinned) = (tab.id, tab.pinned);
                    self.strip.set_pinned(id, !pinned);
                    self.mark_dirty();
                    self.session_dirty = true;
                }
            }
            Command::ToggleMuteTab => {
                if let Some(tab) = self.strip.active() {
                    let (id, muted) = (tab.id, tab.muted);
                    self.set_tab_muted(id, !muted);
                }
            }
            Command::NextTab | Command::PrevTab => {
                if let Some(id) = self.strip.neighbor(command == Command::NextTab) {
                    self.activate_tab(core, id);
                }
            }
            Command::SelectTab(n) => {
                if let Some(id) = self.strip.by_number(n) {
                    self.activate_tab(core, id);
                }
            }
            Command::MoveTabLeft | Command::MoveTabRight => {
                if let Some(id) = active {
                    if let Some(index) = self.strip.index_of(id) {
                        let to = if command == Command::MoveTabLeft {
                            index.saturating_sub(1)
                        } else {
                            index + 1
                        };
                        self.strip.move_tab(id, to);
                        self.mark_dirty();
                        self.session_dirty = true;
                    }
                }
            }
            Command::NewWindow => core.queue(AppAction::NewWindow {
                private: false,
                urls: Vec::new(),
            }),
            Command::NewPrivateWindow => core.queue(AppAction::NewWindow {
                private: true,
                urls: Vec::new(),
            }),
            Command::CloseWindow => core.queue(AppAction::CloseWindow(self.id())),
            Command::Quit => core.queue(AppAction::Quit),
            Command::ToggleFullscreen => {
                let on = !self.fullscreen;
                self.set_fullscreen(on);
            }
            // As in Chrome, going back, forward, home or loading again gives
            // the page the keyboard: a click on the toolbar's button took it
            // there, and the page no longer takes it for a load of its own
            // (`view::Focus`) - Space or Page Down then scrolls the page.
            Command::Back => {
                if let Some(view) = self.active_view() {
                    view.go_back();
                }
                self.focus_content();
            }
            Command::Forward => {
                if let Some(view) = self.active_view() {
                    view.go_forward();
                }
                self.focus_content();
            }
            Command::Reload | Command::HardReload => {
                if let Some(id) = active {
                    self.reload_tab(core, id, command == Command::HardReload);
                }
                self.focus_content();
            }
            Command::Stop => {
                if let Some(view) = self.active_view() {
                    view.stop();
                }
                if let Some(tab) = self.strip.active_mut() {
                    if tab.loading {
                        tab.loading = false;
                        self.mark_dirty();
                    }
                }
            }
            Command::Home => {
                if let Some(id) = active {
                    let home = home_url_or_default(&core.settings.homepage).to_string();
                    self.navigate_input(core, id, &home, false);
                }
                self.focus_content();
            }
            Command::FocusAddressBar => {
                if self.fullscreen {
                    self.set_fullscreen(false);
                }
                self.request_popup("omnibox");
            }
            Command::Find => self.open_find(),
            Command::FindNext | Command::FindPrev => {
                if !self.find.open {
                    let last = self
                        .recent_find_queries()
                        .first()
                        .map(|text| text.to_string());
                    self.begin_find(last.as_deref(), command == Command::FindPrev);
                } else {
                    let text = self.find.text.clone();
                    self.find_in_page(&text, command == Command::FindPrev);
                }
            }
            Command::ZoomIn | Command::ZoomOut | Command::ZoomReset => {
                let direction = match command {
                    Command::ZoomIn => "in",
                    Command::ZoomOut => "out",
                    _ => "reset",
                };
                let zoom = self.zoom_active(core, direction);
                self.toast(
                    "info",
                    "toast.zoom",
                    json!({ "percent": (zoom * 100.0).round() as i64 }),
                );
            }
            Command::Print => {
                if let Some(view) = self.active_view() {
                    view.print();
                }
            }
            Command::CapturePage => self.capture_page(core),
            Command::ViewSource => {
                if let Some(tab) = self.strip.active() {
                    if tab.url.starts_with("http") {
                        let url = format!("view-source:{}", tab.url);
                        let id = tab.id;
                        let context = tab.context.clone();
                        self.open_tab(
                            core,
                            &url,
                            InsertAt::AfterOpener(id),
                            true,
                            Some(id),
                            &context,
                        );
                    }
                }
            }
            Command::DevTools => {
                if core.settings.devtools_enabled {
                    if let Some(view) = self.active_view() {
                        view.open_devtools();
                    }
                }
            }
            Command::MainMenu => self.request_popup("main_menu"),
            Command::SearchTabs => self.request_popup("tab_search"),
            Command::ToggleBookmarksBar => {
                let show = !core.settings.show_bookmarks_bar;
                if let Err(err) =
                    handlers::set_setting(self, core, "show_bookmarks_bar", json!(show))
                {
                    tracing::warn!(%err, "cannot toggle the bookmarks bar");
                }
            }
            Command::BookmarkPage => self.request_popup("bookmark"),
            Command::OpenBookmarks => self.open_internal(core, InternalPage::Bookmarks),
            Command::OpenHistory => self.open_internal(core, InternalPage::History),
            Command::OpenDownloads => self.open_internal(core, InternalPage::Downloads),
            Command::OpenSettings => self.open_internal(core, InternalPage::Settings),
            Command::OpenProxyManager => self.open_internal(core, InternalPage::Proxy),
            Command::OpenPrivacy => self.open_internal(core, InternalPage::Privacy),
            Command::OpenPerformance => self.open_internal(core, InternalPage::Performance),
            Command::OpenProfiles => self.open_internal(core, InternalPage::Profiles),
            Command::OpenExtensions => self.open_internal(core, InternalPage::Extensions),
            Command::TranslatePage => {
                if let Some(id) = self.strip.active_id() {
                    if self.nav.get(&id).is_some_and(|meta| meta.translated) {
                        self.show_original(core, id);
                    } else {
                        self.translate_tab(core, id, None);
                    }
                }
            }
            Command::ReaderMode => self.toggle_reader(core),
            Command::OpenAbout => self.open_display_or_focus(
                core,
                &format!(
                    "{}/{}",
                    InternalPage::Settings.display_url(),
                    crate::navigation::internal::ABOUT_SECTION
                ),
            ),
            Command::ClearBrowsingData => {
                self.open_display_or_focus(core, "velocity://privacy/clear");
            }
            Command::ProxySwitcher => self.request_popup("proxy"),
            Command::RotateProxy => handlers::rotate_proxy_now(self, core),
            Command::Escape => {
                if self.overlay_kind().is_some() {
                    self.dismiss_overlay(core, "Escape");
                } else if self.find.open {
                    self.close_find();
                } else if self.page_fullscreen {
                    // A page's own (HTML5) fullscreen, e.g. a video - takes
                    // priority over leaving window (F11) fullscreen too,
                    // the same way a browser's own fullscreen chrome does.
                    self.set_page_fullscreen(false);
                } else if self.fullscreen {
                    self.set_fullscreen(false);
                } else if self.strip.active().map(|t| t.loading).unwrap_or(false) {
                    self.run_command(core, Command::Stop);
                }
            }
        }
    }

    /// The video of tab `id` in a floating window of the engine's (or that
    /// window closed): run as the user's own action, so the page needs no
    /// click first. A page with no video, or one that forbids it, says so.
    pub fn picture_in_picture(&mut self, core: &mut Core, id: TabId) {
        let web = self
            .strip
            .get(id)
            .is_some_and(|tab| navigation::is_web_url(&tab.url));
        let Some(view) = self.views.get(&id).filter(|_| web) else {
            self.toast("info", "toast.pip_no_video", json!({}));
            return;
        };
        let window = self.id();
        let events = core.events.clone();
        view.devtools_call(
            "Runtime.evaluate",
            &super::pip::evaluate_params(),
            move |answer| {
                let outcome = match answer {
                    Ok(answer) => super::pip::outcome(&answer),
                    Err(err) => {
                        tracing::debug!(%err, "picture in picture could not be asked for");
                        super::pip::Outcome::Failed
                    }
                };
                let Some(key) = super::pip::toast_key(outcome) else {
                    return;
                };
                let _ =
                    events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                        if let Some(win) = app.windows.get(&window) {
                            win.toast("info", key, json!({}));
                        }
                    })));
            },
        );
    }

    /// Opens the reader view of the active tab's article, or closes it. A
    /// page with no article to show says so.
    fn toggle_reader(&mut self, core: &mut Core) {
        let Some(id) = self.strip.active_id() else {
            return;
        };
        let web = self
            .strip
            .get(id)
            .is_some_and(|tab| navigation::is_web_url(&tab.url));
        let Some(view) = self.views.get(&id).filter(|_| web) else {
            self.toast("info", "toast.reader_none", json!({}));
            return;
        };
        let window = self.id();
        let events = core.events.clone();
        view.eval_with_result(&super::reader::script(&core.language), move |answer| {
            if super::reader::outcome(&answer) != super::reader::Outcome::NoArticle {
                return;
            }
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                if let Some(win) = app.windows.get(&window) {
                    win.toast("info", "toast.reader_none", json!({}));
                }
            })));
        });
    }

    // ----------------------------------------------------------- translation --

    /// A page has loaded: if it is a translation, the bar says so and leads
    /// back; if it is in another language than the user's, a translation is
    /// offered. Finding out reads a sample of the page's text in the page;
    /// nothing leaves the browser unless the user asks for the translation.
    fn offer_translation(&mut self, core: &mut Core, id: TabId) {
        let Some(url) = self.strip.get(id).map(|tab| tab.url.clone()) else {
            return;
        };
        let tag = format!("translate:{id}");
        self.remove_infobars_tagged(&tag);
        if self.nav.get(&id).is_some_and(|meta| meta.translated) {
            self.add_tab_infobar(
                id,
                "info",
                &tag,
                "infobar.translated",
                json!({}),
                vec![InfobarAction {
                    id: "original".into(),
                    label_key: "infobar.translate_original".into(),
                    primary: false,
                }],
            );
            return;
        }
        if !core.settings.translate_offer || !crate::navigation::is_web_url(&url) {
            return;
        }
        let host = crate::navigation::host_of(&url);
        if self
            .translate_declined
            .contains(crate::proxy::rules::site_key(&host))
        {
            return;
        }
        let Some(view) = self.views.get(&id) else {
            return;
        };
        let window = self.id();
        let events = core.events.clone();
        view.eval_with_result(crate::translate::DETECT_SCRIPT, move |answer| {
            let url = url.clone();
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                let target = crate::app::shell::state::translate_target(
                    &app.core.settings,
                    &app.core.language,
                );
                if let Some(win) = app.windows.get_mut(&window) {
                    win.translation_detected(&app.core, id, &url, &answer, &target);
                }
            })));
        });
    }

    /// The language of the page in `id` has been read: the offer is made
    /// if the page is still the one that was read and the user wants it.
    pub fn translation_detected(
        &mut self,
        core: &Core,
        id: TabId,
        url: &str,
        answer: &str,
        target: &str,
    ) {
        if self.strip.get(id).map(|tab| tab.url.as_str()) != Some(url) {
            return;
        }
        let Some(page) = crate::translate::PageText::parse(answer) else {
            return;
        };
        let Some(offer) = crate::translate::offer(&page, target) else {
            return;
        };
        if !crate::translate::should_offer(&offer, &core.settings.translate_never) {
            return;
        }
        let mut actions = vec![InfobarAction {
            id: "translate".into(),
            label_key: "infobar.translate_do".into(),
            primary: true,
        }];
        if offer.from.is_some() {
            actions.push(InfobarAction {
                id: "never".into(),
                label_key: "infobar.translate_never".into(),
                primary: false,
            });
        }
        let text = if offer.from.is_some() {
            "infobar.translate"
        } else {
            "infobar.translate_unknown"
        };
        self.add_tab_infobar(
            id,
            "info",
            &format!("translate:{id}"),
            text,
            json!({ "from_lang": offer.from, "to_lang": target }),
            actions,
        );
    }

    /// Translates the page of `id` in place: its own text, read from its
    /// own document, is replaced by Google Translate's translation of it.
    /// The tab never goes anywhere - its address, its session, whether it
    /// is signed in, none of it is any different for being translated.
    pub fn translate_tab(&mut self, core: &mut Core, id: TabId, from: Option<&str>) {
        if self.nav.get(&id).is_some_and(|meta| meta.translate_busy)
            || !self.views.contains_key(&id)
        {
            return;
        }
        if !self
            .strip
            .get(id)
            .is_some_and(|tab| crate::navigation::is_web_url(&tab.url))
        {
            return;
        }
        let meta = self.nav.entry(id).or_default();
        meta.translate_generation += 1;
        meta.translate_busy = true;
        let generation = meta.translate_generation;
        let target = crate::app::shell::state::translate_target(&core.settings, &core.language);
        let from = from.map(str::to_string);
        let window = self.id();
        let events = core.events.clone();
        // Show translating feedback right away while text is collected.
        let tag = format!("translate:{id}");
        self.remove_infobars_tagged(&tag);
        self.add_tab_infobar(
            id,
            "info",
            &tag,
            "infobar.translating",
            json!({ "busy": true }),
            Vec::new(),
        );
        let Some(view) = self.views.get(&id) else {
            return;
        };
        view.eval_with_result(crate::translate::COLLECT_SCRIPT, move |answer| {
            let from = from.clone();
            let target = target.clone();
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                if let Some(win) = app.windows.get_mut(&window) {
                    let texts = crate::translate::parse_collected(&answer);
                    let job = TranslateJob {
                        generation,
                        start: 0,
                        follow: false,
                        retried: None,
                        texts: Arc::new(Vec::new()),
                        batches: Arc::new(Vec::new()),
                        from,
                        target,
                    };
                    win.translate_collected(&mut app.core, id, texts, job);
                }
            })));
        });
    }

    /// What follows a translation in the page now in view: text added since
    /// (a chat's new messages, the next screen of an endless list, a run
    /// the page rewrote) is asked for and translated too - quietly, as part
    /// of a translation already made. Called every few seconds; asks the
    /// page only while its tab shows a translation and none is being made.
    pub fn follow_translation(&mut self, core: &mut Core) {
        let Some(id) = self.strip.active_id() else {
            return;
        };
        let Some(meta) = self.nav.get_mut(&id) else {
            return;
        };
        if !meta.translated || meta.translate_busy {
            return;
        }
        let Some(view) = self.views.get(&id) else {
            return;
        };
        meta.translate_busy = true;
        let generation = meta.translate_generation;
        let from = meta.translated_from.clone();
        let target = crate::app::shell::state::translate_target(&core.settings, &core.language);
        let window = self.id();
        let events = core.events.clone();
        view.eval_with_result(crate::translate::FOLLOW_SCRIPT, move |answer| {
            let from = from.clone();
            let target = target.clone();
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                if let Some(win) = app.windows.get_mut(&window) {
                    let followed = crate::translate::parse_followed(&answer);
                    let (start, texts) = match followed {
                        Some((start, texts)) => (start, Some(texts)),
                        None => (0, None),
                    };
                    let job = TranslateJob {
                        generation,
                        start,
                        follow: true,
                        retried: None,
                        texts: Arc::new(Vec::new()),
                        batches: Arc::new(Vec::new()),
                        from,
                        target,
                    };
                    win.translate_collected(&mut app.core, id, texts, job);
                }
            })));
        });
    }

    /// Is there a translated page in the active tab that the follow-up
    /// poll can reach? Background tabs resume polling when activated.
    pub fn shows_translation(&self) -> bool {
        self.strip.active_id().is_some_and(|id| {
            self.nav.get(&id).is_some_and(|meta| meta.translated) && self.views.contains_key(&id)
        })
    }

    /// Is `job` still the translation of what `id` shows (see
    /// `TranslateJob::generation`)?
    fn translate_job_is_live(&self, id: TabId, job: &TranslateJob) -> bool {
        translate_job_is_live(
            self.nav.get(&id).map(|meta| meta.translate_generation),
            job.generation,
        )
    }

    /// The page's text, read for translating ([`Self::translate_tab`]) or
    /// added since a translation ([`Self::follow_translation`]): starts
    /// translating it, batch by batch ([`Self::translate_next_batch`]).
    fn translate_collected(
        &mut self,
        core: &mut Core,
        id: TabId,
        texts: Option<Vec<String>>,
        mut job: TranslateJob,
    ) {
        if !self.translate_job_is_live(id, &job) {
            return;
        }
        let Some(texts) = texts else {
            self.nav.entry(id).or_default().translate_busy = false;
            if !job.follow {
                self.remove_infobars_tagged(&format!("translate:{id}"));
                self.toast("info", "toast.translate_unavailable", json!({}));
            }
            return;
        };
        if !job.follow {
            // Said at once: a long page takes a few seconds.
            let tag = format!("translate:{id}");
            self.remove_infobars_tagged(&tag);
            self.add_tab_infobar(
                id,
                "info",
                &tag,
                "infobar.translating",
                json!({}),
                Vec::new(),
            );
        }
        let accumulated = vec![None; texts.len()];
        job.batches = Arc::new(crate::translate::batches(&texts));
        job.texts = Arc::new(texts);
        self.translate_next_batch(core, id, &job, 0, accumulated, 0);
    }

    /// Asks for the translation of one batch of the page's text, and goes
    /// on to the next once it answers (or does not: a batch that fails, or
    /// whose answer cannot be read, leaves its own texts as they were
    /// rather than guessing). Each batch is put into the page as it comes.
    fn translate_next_batch(
        &mut self,
        core: &mut Core,
        id: TabId,
        job: &TranslateJob,
        batch_index: usize,
        accumulated: Vec<Option<String>>,
        translated_batches: usize,
    ) {
        if !self.translate_job_is_live(id, job) {
            return;
        }
        let Some(range) = job.batches.get(batch_index).cloned() else {
            let meta = self.nav.entry(id).or_default();
            meta.translate_busy = false;
            if job.follow {
                // A part of a translation already made: nothing to say.
                return;
            }
            if translated_batches == 0 {
                // Not one batch came back translated: the translator did not
                // answer, refused (it limits how often one address may ask)
                // or answered in a way that could not be read. Said so,
                // rather than marking an untouched page "translated".
                tracing::warn!(
                    batches = job.batches.len(),
                    "no part of the page could be translated"
                );
                self.toast("danger", "toast.translate_failed", json!({}));
                self.offer_translation(core, id);
                return;
            }
            meta.translated = true;
            meta.translated_from = job.from.clone();
            if translated_batches < job.batches.len() {
                self.toast("info", "toast.translate_partial", json!({}));
            }
            self.offer_translation(core, id);
            return;
        };
        let Some(address) = crate::translate::translate_batch_url(
            &job.texts[range.clone()],
            job.from.as_deref(),
            &job.target,
        ) else {
            self.translate_next_batch(
                core,
                id,
                job,
                batch_index + 1,
                accumulated,
                translated_batches,
            );
            return;
        };
        let count = range.len();
        let window = self.id();
        let events = core.events.clone();
        let job = job.clone();
        // The page's own text goes out by the tab's own route: a tab bound
        // to a proxy sends it through that proxy, never by the default one.
        let context = self
            .strip
            .get(id)
            .map_or(DEFAULT_CONTEXT, |tab| tab.context.as_str());
        core.proxy.download_in(
            context,
            address,
            "Velocity-Browser",
            TRANSLATE_MAX_ANSWER_BYTES,
            TRANSLATE_TIMEOUT,
            move |result| {
                let unreachable = result.is_err();
                let translated = match result {
                    Ok(bytes) => {
                        let split = crate::translate::split_translated_batch(&bytes, count);
                        if split.is_none() {
                            // Most often a page saying that too many requests
                            // came from this address, not a translation.
                            tracing::warn!(
                                bytes = bytes.len(),
                                expected_texts = count,
                                "the translator's answer could not be read"
                            );
                        }
                        split
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "the translator could not be reached");
                        None
                    }
                };
                let _ =
                    events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                        // The translator could not be reached (a dropped
                        // connection, a timeout): that batch is asked for
                        // once more. (An answer that was not a translation -
                        // most often "too many requests" - is not: asking
                        // again would only prolong that.)
                        if unreachable && job.retried != Some(batch_index) {
                            if let Some(win) = app.windows.get_mut(&window) {
                                let mut again = job.clone();
                                again.retried = Some(batch_index);
                                win.translate_next_batch(
                                    &mut app.core,
                                    id,
                                    &again,
                                    batch_index,
                                    accumulated,
                                    translated_batches,
                                );
                            }
                            return;
                        }
                        let mut accumulated = accumulated;
                        let mut translated_batches = translated_batches;
                        let mut arrived = false;
                        if let Some(translated) = translated {
                            for (slot, text) in
                                accumulated[range.clone()].iter_mut().zip(translated)
                            {
                                *slot = Some(text);
                            }
                            translated_batches += 1;
                            arrived = true;
                        }
                        if let Some(win) = app.windows.get_mut(&window) {
                            // The page changes as the translation comes in, a
                            // part at a time, not all at once at the end: a
                            // long page shows its first screens translated
                            // while the rest is still asked for.
                            if arrived && win.translate_job_is_live(id, &job) {
                                if let Some(view) = win.views.get(&id) {
                                    view.eval(&crate::translate::apply_script(
                                        job.start,
                                        &accumulated,
                                    ));
                                }
                            }
                            win.translate_next_batch(
                                &mut app.core,
                                id,
                                &job,
                                batch_index + 1,
                                accumulated,
                                translated_batches,
                            );
                        }
                    })));
            },
        );
    }

    /// Goes back from a translation to the page's own text, and offers no
    /// translation of that site again in this window.
    pub fn show_original(&mut self, core: &mut Core, id: TabId) {
        let Some(view) = self.views.get(&id) else {
            return;
        };
        view.eval(crate::translate::RESTORE_SCRIPT);
        let meta = self.nav.entry(id).or_default();
        meta.translated = false;
        // Whatever of a translation is still on its way is not put in.
        meta.translate_generation += 1;
        meta.translate_busy = false;
        if let Some(tab) = self.strip.get(id) {
            let host = crate::navigation::host_of(&tab.url);
            self.translate_declined
                .insert(crate::proxy::rules::site_key(&host).to_string());
        }
        self.offer_translation(core, id);
    }

    /// Brings up the page of extensions to offer the extension a page of a
    /// store asked for: the page takes the offer when it is ready, or now if
    /// it already is.
    fn offer_store_extension(
        &mut self,
        core: &mut Core,
        offer: Option<crate::extensions::webstore::Reference>,
    ) {
        if offer.is_some() {
            self.store_offer = offer;
        }
        let display = InternalPage::Extensions.display_url();
        let open = self
            .strip
            .tabs()
            .iter()
            .find(|tab| tab.url == display)
            .map(|tab| tab.id);
        self.open_internal(core, InternalPage::Extensions);
        if let Some(tab) = open {
            self.page_event(tab, "extensions.offer", &serde_json::Value::Null);
        }
    }

    /// Opens an internal page, switching to an existing tab that already
    /// shows it.
    pub fn open_internal(&mut self, core: &mut Core, page: InternalPage) {
        self.open_display_or_focus(core, &page.display_url());
    }

    pub fn open_display_or_focus(&mut self, core: &mut Core, display_url: &str) {
        let page = display_url.split(['/', '?', '#']).nth(2).unwrap_or("");
        let existing = self.strip.tabs().iter().find(|tab| {
            tab.url.starts_with("velocity://")
                && tab.url.split(['/', '?', '#']).nth(2) == Some(page)
        });
        match existing.map(|tab| tab.id) {
            Some(id) => {
                self.activate_tab(core, id);
                if self.strip.get(id).map(|t| t.url.as_str()) != Some(display_url) {
                    self.navigate_display(core, id, display_url, false, false);
                }
            }
            None => {
                // Reuse a blank new tab instead of opening another one.
                let reuse = self
                    .strip
                    .active()
                    .filter(|tab| tab.url == "velocity://newtab" && !tab.loading)
                    .map(|tab| tab.id);
                match reuse {
                    Some(id) => self.navigate_display(core, id, display_url, false, false),
                    None => {
                        self.open_tab(
                            core,
                            display_url,
                            InsertAt::End,
                            true,
                            None,
                            DEFAULT_CONTEXT,
                        );
                    }
                }
            }
        }
    }

    /// Reloads a tab. On the error page this retries the failed address.
    pub fn reload_tab(&mut self, core: &mut Core, id: TabId, bypass_cache: bool) {
        let Some(tab) = self.strip.get(id) else {
            return;
        };
        let (url, is_error, state) = (tab.url.clone(), tab.error.is_some(), tab.state);
        if is_error || state == TabState::Crashed {
            if state == TabState::Crashed {
                self.discard_view(id);
            }
            self.navigate_display(core, id, &url, false, false);
            return;
        }
        if let Some(view) = self.view(id) {
            view.reload(bypass_cache);
            let meta = self.nav.entry(id).or_default();
            meta.started = Some(Instant::now());
            if let Some(tab) = self.strip.get_mut(id) {
                tab.loading = true;
            }
            self.mark_dirty();
        } else {
            self.navigate_display(core, id, &url, false, false);
        }
    }

    pub fn set_tab_muted(&mut self, id: TabId, muted: bool) {
        if let Some(view) = self.view(id) {
            if view.set_muted(muted) {
                if let Some(tab) = self.strip.get_mut(id) {
                    if tab.muted != muted {
                        tab.muted = muted;
                        self.mark_dirty();
                    }
                }
            }
        } else if let Some(tab) = self.strip.get_mut(id) {
            // Unloaded or crashed tab: remember the state and apply it when
            // its WebView is created.
            if tab.muted != muted {
                tab.muted = muted;
                self.mark_dirty();
            }
        }
    }

    /// Mutes or unmutes a tab's whole site persistently (in non-private windows)
    /// and updates every open tab on that host in this window.
    pub fn set_site_muted(&mut self, core: &mut Core, id: TabId, muted: bool) {
        let Some(url) = self.strip.get(id).map(|tab| tab.url.clone()) else {
            return;
        };
        if !navigation::is_web_url(&url) {
            self.set_tab_muted(id, muted);
            return;
        }
        let host = navigation::host_of(&url);
        if host.is_empty() {
            self.set_tab_muted(id, muted);
            return;
        }
        if !self.private {
            remember_site_mute(core, host.clone(), muted);
        }
        let ids: Vec<TabId> = self
            .strip
            .tabs()
            .iter()
            .filter(|tab| navigation::is_web_url(&tab.url) && navigation::host_of(&tab.url) == host)
            .map(|tab| tab.id)
            .collect();
        for tab_id in ids {
            self.set_tab_muted(tab_id, muted);
        }
    }

    /// The engine's GPU process ended (it starts again by itself). What it
    /// drew can stay on screen as black areas until the page is drawn
    /// anew, so the page in view, the toolbar and an open popup are drawn
    /// anew. When it keeps happening, the user is offered to turn hardware
    /// acceleration off - the usual cure for a graphics driver the engine
    /// does not get along with.
    fn after_gpu_failure(&mut self, core: &mut Core) {
        if let Some(view) = self.active_view() {
            view.set_visible(false);
            view.set_visible(true);
        }
        // The toolbar was drawn by the same GPU process, and so was a popup
        // that is open: they could stay black just the same.
        self.redraw_chrome();
        // Once more when the new GPU process is surely up.
        core.redraw_wanted = true;
        if self.overlay_is_shown() {
            if let Some(overlay) = self.overlay_view() {
                overlay.set_visible(false);
                overlay.set_visible(true);
            }
        }
        // Every view of the engine reports the same failure: one within a
        // few seconds of the last is that one.
        let now = std::time::Instant::now();
        let new_failure = core
            .gpu_failed_at
            .is_none_or(|at| now.duration_since(at) > std::time::Duration::from_secs(5));
        core.gpu_failed_at = Some(now);
        if !new_failure {
            return;
        }
        core.gpu_failures += 1;
        if core.gpu_failures >= 2 && core.settings.hardware_acceleration && !core.gpu_notice_shown {
            core.gpu_notice_shown = true;
            self.add_infobar(
                "warn",
                "gpu-unstable",
                "infobar.gpu_unstable",
                json!({}),
                vec![InfobarAction {
                    id: "settings".into(),
                    label_key: "infobar.gpu_unstable_settings".into(),
                    primary: true,
                }],
            );
        }
    }

    /// Makes the tab louder than its page plays (or back to 100%): see
    /// `browser::volume`. Kept for the tab, and put back on each new page
    /// it shows; the user is told when the page cannot be made louder yet.
    pub fn set_tab_volume(&mut self, core: &mut Core, id: TabId, percent: u16) {
        let percent = percent.clamp(0, 300);
        let Some(tab) = self.strip.get_mut(id) else {
            return;
        };
        tab.volume = percent;
        // Kept for the site, as its zoom is: its next tab sounds the same.
        let site = navigation::is_web_url(&tab.url).then(|| navigation::host_of(&tab.url));
        if let Some(host) = site.filter(|host| !host.is_empty() && !self.private) {
            remember_site_volume(core, host, percent);
        }
        self.mark_dirty();
        let Some(view) = self.views.get(&id) else {
            return;
        };
        let window = self.id();
        let events = core.events.clone();
        let script = super::volume::script(percent);
        // Every frame follows (a player embedded from another site too);
        // the main frame's answer says whether the user must click first.
        view.eval_in_frames(&script);
        view.eval_with_result(&script, move |answer| {
            let outcome = super::volume::outcome(&answer);
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                let Some(win) = app.windows.get(&window) else {
                    return;
                };
                match outcome {
                    super::volume::Outcome::Applied => {}
                    super::volume::Outcome::NeedsClick => {
                        win.toast("info", "toast.volume_needs_click", json!({}));
                    }
                    super::volume::Outcome::CrossOrigin => {
                        win.toast("warn", "toast.volume_cross_origin", json!({}));
                    }
                }
            })));
        });
    }

    /// Changes the zoom of the active tab: "in", "out", "reset" or "none".
    /// Returns the resulting factor.
    pub fn zoom_active(&mut self, core: &mut Core, direction: &str) -> f64 {
        let Some(tab) = self.strip.active_mut() else {
            return 1.0;
        };
        let zoom = match direction {
            "in" => next_zoom(tab.zoom, true),
            "out" => next_zoom(tab.zoom, false),
            "reset" => 1.0,
            _ => tab.zoom,
        };
        if (zoom - tab.zoom).abs() > 0.001 {
            tab.zoom = zoom;
            let (id, url) = (tab.id, tab.url.clone());
            let host = navigation::host_of(&url);
            if let Some(view) = self.view(id) {
                view.zoom(zoom);
            }
            if !host.is_empty() && navigation::is_web_url(&url) {
                // The site keeps it, as in other browsers: its other tabs
                // take it now, its next pages open at it. A private window
                // reads what was chosen elsewhere but remembers nothing.
                let same_site: Vec<TabId> = self
                    .strip
                    .tabs()
                    .iter()
                    .filter(|other| {
                        navigation::host_of(&other.url) == host && (other.zoom - zoom).abs() > 0.001
                    })
                    .map(|other| other.id)
                    .collect();
                for other in same_site {
                    if let Some(tab) = self.strip.get_mut(other) {
                        tab.zoom = zoom;
                    }
                    if let Some(view) = self.views.get(&other) {
                        view.zoom(zoom);
                    }
                }
                if !self.private {
                    remember_site_zoom(core, host, zoom);
                }
            }
            self.mark_dirty();
            self.session_dirty = true;
        }
        zoom
    }

    // ------------------------------------------------------------------ find --

    pub fn open_find(&mut self) {
        self.open_find_with(None);
    }

    pub(super) fn open_find_with(&mut self, selection: Option<&str>) {
        self.begin_find(selection, false);
    }

    fn begin_find(&mut self, selection: Option<&str>, backwards: bool) {
        if !self.find.open {
            self.find.open = true;
            self.mark_dirty();
        }
        self.focus_chrome();
        if let Some(text) = selection.filter(|text| !text.is_empty()) {
            self.find_in_page(text, backwards);
        }
        self.chrome_event(
            "find.focus",
            &json!({
                "text": selection, "recent": self.recent_find_queries()
            }),
        );
    }

    pub fn close_find(&mut self) {
        if !self.find.open {
            return;
        }
        self.remember_find();
        self.find = Default::default();
        if let Some(view) = self.active_view() {
            view.find_stop();
            view.focus();
        }
        self.mark_dirty();
    }

    /// Searches the active page for the next (or previous) match.
    pub fn find_in_page(&mut self, text: &str, backwards: bool) {
        // A toolbar message queued before close must not restart highlighting.
        if !self.find.open {
            return;
        }
        if self.find.text != text {
            self.find.counted = false;
            self.find.text = text.to_string();
            self.mark_dirty();
        }
        let Some(view) = self.active_view() else {
            return;
        };
        if text.is_empty() {
            view.find_stop();
            self.find.matches = 0;
            self.find.active = 0;
            self.find.counted = false;
            self.mark_dirty();
            return;
        }
        view.find(text, backwards);
    }

    /// Drops a tab's WebView without touching the tab (crash recovery).
    /// The tabs' views were made before an extension ran in the profile:
    /// on CEF those pages are not ones extensions see (`chrome.tabs`). The
    /// views of web pages are made again - the active tab's page loads
    /// again at once, the others when they are next shown - and so is the
    /// spare view.
    pub fn remake_tab_views(&mut self, core: &mut Core) {
        if self.private {
            return;
        }
        self.spare = None;
        // A link preview's page is made as a tab's was: it goes too.
        self.close_peek(core, "the tabs' views are made again");
        let active = self.strip.active_id();
        let ids: Vec<TabId> = self.views.keys().copied().collect();
        for id in ids {
            // The browser's own pages are none of the extensions' to see,
            // and one may be busy (the extensions page installing one).
            let Some(url) = self
                .strip
                .get(id)
                .map(|tab| tab.url.clone())
                .filter(|url| crate::navigation::is_web_url(url))
            else {
                continue;
            };
            self.discard_view(id);
            if Some(id) == active {
                self.navigate_display(core, id, &url, false, false);
            }
        }
        self.mark_dirty();
    }

    fn discard_view(&mut self, id: TabId) {
        self.forget_page_token(id);
        self.remove_view(id);
        if let Some(tab) = self.strip.get_mut(id) {
            tab.state = TabState::Unloaded;
        }
    }

    pub(crate) fn apply_tab_favicon(
        &mut self,
        core: &mut Core,
        id: TabId,
        data_url: Option<String>,
    ) {
        let Some(tab) = self.strip.get_mut(id) else {
            return;
        };
        // No icon could be fetched (the site's is gone, the network
        // failed): the tab keeps the one known for the site, as the
        // tab strip, history and bookmarks do - it is not wiped.
        let Some(data) = crate::webview::icons::icon_after_fetch(tab.favicon.as_deref(), data_url)
        else {
            return;
        };
        let host = navigation::host_of(&tab.url);
        let (changed, bar_changed) = if self.private {
            (false, false)
        } else {
            core.remember_favicon(&host, &data, true)
        };
        let data = core
            .favicon_for_host(&host)
            .filter(|cached| cached.as_ref() == data)
            .cloned()
            .unwrap_or_else(|| data.into());
        tab.favicon = Some(data.clone());
        if changed {
            let host_owned = host;
            let lower = host_owned.to_lowercase();
            let site_key = lower.strip_prefix("www.").unwrap_or(&lower).to_owned();
            let data_owned = data.clone();
            core.post(move |app| {
                let payload =
                    json!({ "host": host_owned, "site_key": site_key, "data": data_owned });
                for win in app.windows.values_mut() {
                    if bar_changed {
                        win.mark_dirty();
                    }
                    win.broadcast_page_event("favicons.changed", &payload);
                }
            });
        }
        self.chrome_event("favicon", &json!({ "id": id, "data": data }));
    }
}

/// Fetches fallback favicon candidates (such as remote `.svg` icons that CEF's
/// raster `DownloadImage` cannot decode) through the tab's own proxy context.
fn fetch_fallback_tab_icon(
    core: &mut Core,
    window_id: tao::window::WindowId,
    tab_id: TabId,
    context: String,
    request: crate::webview::icons::IconRequest,
    mut urls: Vec<String>,
) {
    while !urls.is_empty() {
        let raw = urls.remove(0);
        let Ok(address) = url::Url::parse(&raw) else {
            continue;
        };
        if !matches!(address.scheme(), "http" | "https") {
            continue;
        }
        let events = core.events.clone();
        let next_context = context.clone();
        core.proxy.download_in(
            &context,
            address,
            "Velocity-Browser",
            crate::webview::icons::MAX_ICON_BYTES,
            Duration::from_secs(6),
            move |answer| {
                if matches!(&answer, Err(crate::proxy::download::DownloadError::Status(code))
                    if !request.accept_status(i32::from(*code)))
                {
                    return;
                }
                let data_url = answer
                    .ok()
                    .and_then(|bytes| crate::webview::icons::icon_data_url_from_bytes(&bytes));
                let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(
                    move |app: &mut crate::app::shell::App| {
                        let still_same_site = app
                            .windows
                            .get(&window_id)
                            .and_then(|win| win.strip.get(tab_id))
                            .is_some_and(|tab| {
                                tab.context == next_context && request.applies_to(&tab.url)
                            });
                        if !still_same_site {
                            return;
                        }
                        if let Some(data_url) = data_url {
                            if let Some(win) = app.windows.get_mut(&window_id) {
                                win.apply_tab_favicon(&mut app.core, tab_id, Some(data_url));
                            }
                        } else if !urls.is_empty() {
                            fetch_fallback_tab_icon(
                                &mut app.core,
                                window_id,
                                tab_id,
                                next_context,
                                request,
                                urls,
                            );
                        }
                    },
                )));
            },
        );
        return;
    }
}

fn tab_favicon(window: &BrowserWindow, id: TabId) -> Option<std::sync::Arc<str>> {
    window.strip.get(id).and_then(|tab| tab.favicon.clone())
}

fn file_name(path: &str) -> String {
    path.rsplit(['/', '\\']).next().unwrap_or(path).to_string()
}

/// Whether a tab's own error is really a download arriving late: a
/// connection-aborted navigation to this same site that `resolve_aborted_navigation`
/// already gave up on, before the download it was all along got reported
/// (see `ABORT_GRACE`, `recover_stale_error_page`). Sites, not full
/// addresses - the download's own URL need not be byte-identical to the
/// one the error page shows (a redirect along the way, say).
fn stale_error_page_for(tab_has_error: bool, tab_url: &str, download_url: &str) -> bool {
    if !tab_has_error {
        return false;
    }
    let tab_host = navigation::host_of(tab_url);
    !tab_host.is_empty() && tab_host == navigation::host_of(download_url)
}

fn auto_deny_notification(block_notification_requests: bool, user_initiated: Option<bool>) -> bool {
    block_notification_requests || user_initiated == Some(false)
}

fn combined_capture_permission(camera: Option<bool>, microphone: Option<bool>) -> Option<bool> {
    match (camera, microphone) {
        (Some(false), _) | (_, Some(false)) => Some(false),
        (Some(true), Some(true)) => Some(true),
        _ => None,
    }
}

/// What a stored permission decision should count for, given whether the
/// window asking is private. A private window never persists one of its own
/// (`handlers::ui`'s `infobar_action` already refuses to write one for it),
/// and must not act on one some other, non-private window wrote either -
/// every request is asked fresh, the same as if nothing were stored at all.
fn effective_stored_permission(stored: Option<bool>, private: bool) -> Option<bool> {
    if private {
        None
    } else {
        stored
    }
}

/// A free name next to `suggested` in its folder, reserved as the
/// downloads folder's names are (`downloads::reserve_unique_path`).
fn unique_download_path(suggested: &std::path::Path) -> crate::downloads::DownloadTarget {
    let dir = suggested.parent().unwrap_or(std::path::Path::new("."));
    let _ = std::fs::create_dir_all(dir);
    let name = suggested
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "download".to_string());
    crate::downloads::DownloadTarget::reserve(dir, &name)
}

fn save_page_host(url: &str) -> String {
    let Ok(address) = url::Url::parse(url) else {
        return "page".to_string();
    };
    let Some(trimmed) = address
        .host_str()
        .map(|host| host.trim_start_matches("www."))
        .filter(|host| !host.is_empty())
    else {
        return "page".to_string();
    };
    // A compressed IPv6 run is a single separator in the file name.
    let normalized;
    let trimmed = if trimmed.starts_with('[') && trimmed.contains("::") {
        normalized = trimmed.replacen("::", ":", 1);
        normalized.as_str()
    } else {
        trimmed
    };
    // Only letters, digits, dots and dashes of the site go into the name.
    trimmed
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '.' || c == '-' {
                c
            } else {
                '_'
            }
        })
        .take(60)
        .collect()
}

impl BrowserWindow {
    /// A picture of the page as it is shown, saved as PNG in the downloads
    /// folder under a name of its own; a notice says where.
    pub fn capture_page(&mut self, core: &mut Core) {
        self.save_page(core, false);
    }

    /// Saves the page of the active tab as a PDF document into the
    /// downloads folder.
    pub fn save_page_pdf(&mut self, core: &mut Core) {
        self.save_page(core, true);
    }

    /// The active tab's page into the downloads folder: its picture (PNG)
    /// as it is shown, or a PDF document of it as it would be printed.
    fn save_page(&mut self, core: &mut Core, pdf: bool) {
        let Some(view) = self.active_view() else {
            return;
        };
        let site = self
            .strip
            .active()
            .map_or_else(|| "page".to_string(), |tab| save_page_host(&tab.url));
        let dir = core.download_dir();
        let events = core.events.clone();
        let window = self.id();
        let (file_name, saved_key, failed_key) = if pdf {
            (format!("{site}.pdf"), "toast.pdf_saved", "toast.pdf_failed")
        } else {
            (
                format!("Screenshot {site}.png"),
                "toast.capture_saved",
                "toast.capture_failed",
            )
        };
        let done = move |picture: std::result::Result<Vec<u8>, String>| {
            // The file is written on a named background thread: a large picture
            // on a slow or network disk would hold the window still.
            let events_on_err = events.clone();
            let spawned = std::thread::Builder::new()
                .name("velocity-page-save".into())
                .spawn(move || {
                    let saved = picture.and_then(|bytes| {
                        if bytes.is_empty() {
                            return Err("the engine gave nothing".to_string());
                        }
                        std::fs::create_dir_all(&dir).map_err(|err| err.to_string())?;
                        let path = crate::downloads::reserve_unique_path(&dir, &file_name);
                        let written = std::fs::write(&path, &bytes).map_err(|err| err.to_string());
                        crate::downloads::release_path(&path);
                        written.map(|()| path)
                    });
                    let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(
                        move |app| {
                            let Some(win) = app.windows.get(&window) else {
                                return;
                            };
                            match saved {
                                Ok(path) => {
                                    let name = path
                                        .file_name()
                                        .map(|name| name.to_string_lossy().into_owned())
                                        .unwrap_or_default();
                                    win.toast(
                                        "info",
                                        saved_key,
                                        serde_json::json!({ "name": name }),
                                    );
                                }
                                Err(err) => {
                                    tracing::warn!(%err, pdf, "the page could not be saved");
                                    win.toast("danger", failed_key, serde_json::json!({}));
                                }
                            }
                        },
                    )));
                });
            if let Err(err) = spawned {
                tracing::warn!(%err, pdf, "could not spawn page-save worker");
                let _ = events_on_err.send_event(crate::app::shell::UserEvent::Task(Box::new(
                    move |app| {
                        if let Some(win) = app.windows.get(&window) {
                            win.toast("danger", failed_key, serde_json::json!({}));
                        }
                    },
                )));
            }
        };
        if pdf {
            view.print_pdf(done);
        } else {
            view.capture_png(done);
        }
    }
}

fn external_scheme_of(url: &str) -> String {
    url.split(':')
        .next()
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase()
}

fn should_apply_zoom(current: f64, factor: f64) -> bool {
    crate::browser::valid_site_zoom(factor) && (current - factor).abs() > 0.001
}

fn home_url_or_default(homepage: &str) -> &str {
    if homepage.is_empty() {
        crate::settings::DEFAULT_HOMEPAGE
    } else {
        homepage
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notification_auto_deny_respects_setting_and_gesture() {
        assert!(!auto_deny_notification(false, None));
        assert!(auto_deny_notification(true, None));
        assert!(!auto_deny_notification(false, Some(true)));
        assert!(auto_deny_notification(false, Some(false)));
        assert!(auto_deny_notification(true, Some(true)));
        assert!(auto_deny_notification(true, Some(false)));
    }

    #[test]
    fn combined_capture_respects_each_device_decision() {
        for other in [Some(true), Some(false), None] {
            assert_eq!(combined_capture_permission(Some(false), other), Some(false));
            assert_eq!(combined_capture_permission(other, Some(false)), Some(false));
        }
        assert_eq!(
            combined_capture_permission(Some(true), Some(true)),
            Some(true)
        );
        assert_eq!(combined_capture_permission(None, Some(true)), None);
        assert_eq!(combined_capture_permission(Some(true), None), None);
        assert_eq!(combined_capture_permission(None, None), None);
    }

    #[test]
    fn a_private_window_never_acts_on_a_stored_permission_decision() {
        assert_eq!(effective_stored_permission(Some(true), false), Some(true));
        assert_eq!(effective_stored_permission(Some(false), false), Some(false));
        assert_eq!(effective_stored_permission(None, false), None);
        // Private: whatever another window remembered (allow or block) is
        // not this window's to use - it asks, same as having nothing stored.
        assert_eq!(effective_stored_permission(Some(true), true), None);
        assert_eq!(effective_stored_permission(Some(false), true), None);
        assert_eq!(effective_stored_permission(None, true), None);
    }

    #[test]
    fn a_translation_answer_is_not_believed_once_the_tab_has_moved_on() {
        // Still the translation the tab is at: its answer is good.
        assert!(translate_job_is_live(Some(3), 3));
        // A new document, the original shown, or a newer translation since.
        assert!(!translate_job_is_live(Some(4), 3));
        // The tab itself is gone (closed mid-flight).
        assert!(!translate_job_is_live(None, 3));
    }

    #[test]
    fn a_late_download_is_matched_to_the_error_its_own_site_left_behind() {
        // The path differs (a redirect along the way, say) - the site is
        // what has to match, not the whole address.
        assert!(stale_error_page_for(
            true,
            "https://files.example.com/download",
            "https://files.example.com/download?token=abc",
        ));
        // No error on the tab at all: nothing to recover from.
        assert!(!stale_error_page_for(
            false,
            "https://files.example.com/download",
            "https://files.example.com/download",
        ));
        // An error, but for an unrelated site: a plain coincidence in
        // timing, not this download's own failed attempt.
        assert!(!stale_error_page_for(
            true,
            "https://unrelated.example/",
            "https://files.example.com/download",
        ));
        // A host that merely contains the right name is not the right
        // host: an exact match only, never a lookalike.
        assert!(!stale_error_page_for(
            true,
            "https://example.com/get",
            "https://example.com.attacker.test/get",
        ));
    }

    #[test]
    fn download_progress_db_writes_are_throttled_except_on_state_or_total_changes() {
        let t0 = Instant::now();
        let prev = LiveDownload {
            received: 1024,
            total: -1,
            private: false,
            last_persisted: Some(t0),
            last_state: Some(DownloadState::InProgress),
        };
        // Within 250 ms with unchanged state and unknown total: skip SQLite write.
        assert!(!should_persist_download_progress(
            Some(&prev),
            -1,
            DownloadState::InProgress,
            false,
            t0 + Duration::from_millis(50),
        ));
        // Total size newly discovered: persist immediately.
        assert!(should_persist_download_progress(
            Some(&prev),
            10_000,
            DownloadState::InProgress,
            false,
            t0 + Duration::from_millis(50),
        ));
        let corrected = LiveDownload {
            total: 5000,
            ..prev
        };
        assert!(should_persist_download_progress(
            Some(&corrected),
            10000,
            DownloadState::InProgress,
            false,
            t0
        ));
        // State transition (pause) or interruption: persist immediately.
        assert!(should_persist_download_progress(
            Some(&prev),
            -1,
            DownloadState::Paused,
            false,
            t0 + Duration::from_millis(50),
        ));
        assert!(should_persist_download_progress(
            Some(&prev),
            -1,
            DownloadState::InProgress,
            true,
            t0 + Duration::from_millis(50),
        ));
        // After interval elapses: persist again.
        assert!(should_persist_download_progress(
            Some(&prev),
            -1,
            DownloadState::InProgress,
            false,
            t0 + DOWNLOAD_PROGRESS_PERSIST_INTERVAL,
        ));
    }

    #[test]
    fn abort_queue_deduplicates_orders_and_drains_due_items() {
        let t0 = Instant::now();
        let mut queue = AbortQueue::new();
        assert_eq!(queue.next_deadline(), None);
        assert!(queue.take_due(t0).is_empty());

        queue.schedule(t0 + Duration::from_millis(400), 1u32, 10);
        queue.schedule(t0 + Duration::from_millis(200), 2u32, 20);
        queue.schedule(t0 + Duration::from_millis(600), 1u32, 10);
        assert_eq!(queue.next_deadline(), Some(t0 + Duration::from_millis(200)));
        assert!(queue.take_due(t0 + Duration::from_millis(199)).is_empty());
        assert_eq!(
            queue.take_due(t0 + Duration::from_millis(200)),
            vec![(2, 20)]
        );
        assert_eq!(queue.next_deadline(), Some(t0 + Duration::from_millis(600)));
        assert!(queue.take_due(t0 + Duration::from_millis(400)).is_empty());
        assert_eq!(
            queue.take_due(t0 + Duration::from_millis(600)),
            vec![(1, 10)]
        );
        assert_eq!(queue.next_deadline(), None);
    }

    #[test]
    fn external_prompt_limiter_blocks_repeated_non_gesture_prompts() {
        let origin = "https://flood-test.example";
        assert!(allow_external_prompt(origin, false));
        assert!(!allow_external_prompt(origin, false));
    }

    #[test]
    fn title_write_debouncer_coalesces_bursts_and_flushes_on_interval_or_url_change() {
        let t0 = Instant::now();
        let mut debouncer = TitleWriteDebouncer::new(Duration::from_secs(2));
        let url = "https://chat.example/room";
        // First update writes immediately.
        assert_eq!(
            debouncer.record(1, url, "(1) Chat", t0),
            vec![(url.to_string(), "(1) Chat".to_string())]
        );
        // Rapid burst within interval is coalesced (no immediate DB writes).
        assert!(debouncer
            .record(1, url, "(2) Chat", t0 + Duration::from_millis(200))
            .is_empty());
        assert!(debouncer
            .record(1, url, "(3) Chat", t0 + Duration::from_millis(500))
            .is_empty());
        assert!(debouncer
            .take_due(t0 + Duration::from_millis(1999))
            .is_empty());
        assert_eq!(debouncer.next_deadline(), Some(t0 + Duration::from_secs(2)));
        // After interval elapses, only the latest title is flushed.
        assert_eq!(
            debouncer.take_due(t0 + Duration::from_secs(2)),
            vec![(url.to_string(), "(3) Chat".to_string())]
        );
        assert_eq!(debouncer.next_deadline(), None);
        // Pending title flushes before navigating to a new URL.
        assert!(debouncer
            .record(1, url, "(4) Chat", t0 + Duration::from_millis(2500))
            .is_empty());
        let next = "https://other.example/";
        assert_eq!(
            debouncer.record(1, next, "Other", t0 + Duration::from_millis(2600)),
            vec![
                (url.to_string(), "(4) Chat".to_string()),
                (next.to_string(), "Other".to_string()),
            ]
        );
        assert!(debouncer.take_pending(1).is_none());
        // Exit drain flushes remaining pending titles even before interval.
        assert!(debouncer
            .record(1, next, "Updated Other", t0 + Duration::from_millis(2700))
            .is_empty());
        assert_eq!(
            debouncer.take_all(),
            vec![(next.to_string(), "Updated Other".to_string())]
        );
        assert_eq!(debouncer.next_deadline(), None);
    }

    #[test]
    fn title_write_debouncer_eviction_prefers_idle_and_flushes_pending_titles() {
        let t0 = Instant::now();
        let mut debouncer = TitleWriteDebouncer::new(Duration::from_secs(10));
        // Fill to capacity with idle entries (all within interval, none pending).
        for id in 0..TITLE_TRACKED_LIMIT as TabId {
            let url = format!("https://site-{id}.example/");
            assert_eq!(
                debouncer.record(id, &url, "Init", t0 + Duration::from_millis(id)),
                vec![(url, "Init".to_string())]
            );
        }
        // Make tab 0 have a pending debounced title.
        assert!(debouncer
            .record(
                0,
                "https://site-0.example/",
                "(1) Pending",
                t0 + Duration::from_secs(1),
            )
            .is_empty());
        // Inserting a new tab must evict the oldest idle tab (tab 1), NOT tab 0.
        let new_id = TITLE_TRACKED_LIMIT as TabId + 1;
        assert_eq!(
            debouncer.record(
                new_id,
                "https://new.example/",
                "New",
                t0 + Duration::from_secs(2),
            ),
            vec![("https://new.example/".to_string(), "New".to_string())]
        );
        assert_eq!(
            debouncer.take_pending(0),
            Some((
                "https://site-0.example/".to_string(),
                "(1) Pending".to_string()
            ))
        );

        // Now mark every tracked entry as pending and force eviction:
        // the evicted entry's pending title must be flushed rather than dropped.
        let mut all_pending = TitleWriteDebouncer::new(Duration::from_secs(10));
        for id in 0..TITLE_TRACKED_LIMIT as TabId {
            let url = format!("https://busy-{id}.example/");
            let at = t0 + Duration::from_millis(id);
            all_pending.record(id, &url, "Init", at);
            assert!(all_pending
                .record(id, &url, "Pending", at + Duration::from_secs(1))
                .is_empty());
        }
        let flushed = all_pending.record(
            new_id,
            "https://overflow.example/",
            "Overflow",
            t0 + Duration::from_secs(2),
        );
        assert_eq!(flushed.len(), 2);
        assert_eq!(
            flushed[0],
            ("https://busy-0.example/".to_string(), "Pending".to_string())
        );
        assert_eq!(
            flushed[1],
            (
                "https://overflow.example/".to_string(),
                "Overflow".to_string()
            )
        );
    }

    #[test]
    fn save_page_host_strips_www_sanitizes_caps_and_falls_back() {
        assert_eq!(
            save_page_host("https://www.rust-lang.org/learn"),
            "rust-lang.org"
        );
        assert_eq!(
            save_page_host("https://sub.example.com:8443/path"),
            "sub.example.com"
        );
        assert_eq!(save_page_host("https://[::1]/index"), "__1_");
        assert_eq!(save_page_host("https://[2001:db8::1]/"), "_2001_db8_1_");
        assert_eq!(save_page_host("https://www./"), "page");
        assert_eq!(save_page_host("velocity://settings"), "settings");
        assert_eq!(save_page_host("not a url"), "page");
        let long_host = format!("https://{}.example/", "a".repeat(80));
        assert_eq!(save_page_host(&long_host).len(), 60);
        assert_eq!(save_page_host(""), "page");
        assert!(!stale_error_page_for(true, "not-a-url", ""));
        assert!(!stale_error_page_for(
            false,
            "https://a.example/",
            "https://a.example/file.zip"
        ));
        assert_eq!(file_name(r"C:\Users\me\a.zip"), "a.zip");
        assert_eq!(file_name("/tmp/b.pdf"), "b.pdf");
        assert_eq!(file_name("plain.txt"), "plain.txt");
    }

    #[test]
    fn external_scheme_and_home_url_helpers_normalize_without_extra_work() {
        assert_eq!(external_scheme_of("  MailTo:user@example.org"), "mailto");
        assert_eq!(external_scheme_of("tg://resolve?domain=test"), "tg");
        assert_eq!(external_scheme_of("no_colon"), "no_colon");
        assert_eq!(external_scheme_of(""), "");

        assert_eq!(home_url_or_default(""), crate::settings::DEFAULT_HOMEPAGE);
        assert_eq!(
            home_url_or_default("https://example.org/"),
            "https://example.org/"
        );
    }

    #[test]
    fn stale_error_page_and_permission_helpers_cover_edge_cases() {
        assert!(stale_error_page_for(
            true,
            "https://a.example/file.zip",
            "https://a.example/file.zip?dl=1"
        ));
        assert!(!stale_error_page_for(
            true,
            "https://a.example/page",
            "https://b.example/file.zip"
        ));
        assert_eq!(effective_stored_permission(Some(true), false), Some(true));
        assert_eq!(effective_stored_permission(Some(true), true), None);
        assert_eq!(effective_stored_permission(Some(false), true), None);
        assert_eq!(
            combined_capture_permission(Some(true), Some(false)),
            Some(false)
        );
        assert_eq!(combined_capture_permission(Some(true), None), None);
        assert_eq!(
            combined_capture_permission(Some(true), Some(true)),
            Some(true)
        );
    }

    #[test]
    fn should_apply_zoom_rejects_non_finite_and_out_of_range_factors() {
        for bad in [
            f64::NAN,
            f64::INFINITY,
            f64::NEG_INFINITY,
            0.0,
            -1.0,
            0.24,
            5.01,
            1.0005,
        ] {
            assert!(!should_apply_zoom(1.0, bad), "unexpectedly accepted {bad}");
        }
        assert!(should_apply_zoom(1.0, 0.25));
        assert!(should_apply_zoom(1.0, 5.0));
        assert!(should_apply_zoom(1.0, 1.002));
        assert!(should_apply_zoom(1.0, 1.25));
    }

    #[test]
    fn abort_queue_handles_empty_drain_and_duplicate_earlier_reschedule() {
        let t0 = Instant::now();
        let mut queue = AbortQueue::new();
        assert!(queue.take_due(t0 + Duration::from_secs(10)).is_empty());
        assert_eq!(queue.next_deadline(), None);

        queue.schedule(t0 + Duration::from_millis(500), 1u32, 7);
        queue.schedule(t0 + Duration::from_millis(100), 1u32, 7);
        assert_eq!(queue.next_deadline(), Some(t0 + Duration::from_millis(100)));
        assert_eq!(
            queue.take_due(t0 + Duration::from_millis(100)),
            vec![(1, 7)]
        );
        assert!(queue.take_due(t0 + Duration::from_millis(500)).is_empty());
    }
}
