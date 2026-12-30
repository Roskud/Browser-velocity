//! Session persistence: which windows and tabs were open.
//!
//! The session is stored as one JSON document per kind:
//! * `current` - continuously updated while the browser runs,
//! * `previous` - the session of the last run, rotated in at start-up so it
//!   can be restored on request even when the start-up mode is "new tab".
//!
//! Only URLs and tab metadata are stored. WebView2 has no API to serialize a
//! tab's back/forward list, so that part of a tab cannot survive a restart.

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};

use super::{is_restorable, ClosedTab, Tab, TabStrip, CLOSED_TABS_LIMIT, DEFAULT_CONTEXT};
use crate::storage::{self, now_ms};

pub const SESSION_VERSION: u32 = 1;

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SessionTab {
    pub url: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub pinned: bool,
    #[serde(default = "default_context")]
    pub context: String,
    #[serde(default = "default_zoom")]
    pub zoom: f64,
    #[serde(default)]
    pub last_active_ms: i64,
}

fn default_context() -> String {
    DEFAULT_CONTEXT.to_string()
}

fn default_zoom() -> f64 {
    1.0
}

/// Position and size of a window (physical pixels of the outer frame).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct WindowPlacement {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub maximized: bool,
}

impl WindowPlacement {
    /// Rejects placements that could not be a usable window (corrupt data or
    /// a monitor that no longer exists is handled by the shell separately).
    pub fn is_sane(&self) -> bool {
        (320..=16384).contains(&self.width)
            && (240..=16384).contains(&self.height)
            && (-32768..=32767).contains(&self.x)
            && (-32768..=32767).contains(&self.y)
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
pub struct SessionWindow {
    pub tabs: Vec<SessionTab>,
    #[serde(default)]
    pub active: usize,
    #[serde(default)]
    pub placement: Option<WindowPlacement>,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct Session {
    pub version: u32,
    pub windows: Vec<SessionWindow>,
    #[serde(default)]
    pub saved_at_ms: i64,
    /// False while the browser is running; set on orderly shutdown. A session
    /// found with `clean_exit == false` at start-up means the last run crashed.
    #[serde(default)]
    pub clean_exit: bool,
}

impl Default for Session {
    fn default() -> Self {
        Session {
            version: SESSION_VERSION,
            windows: Vec::new(),
            saved_at_ms: 0,
            clean_exit: true,
        }
    }
}

impl Session {
    /// Hand borrowed windows to the shell in saved focus order. Only failed
    /// windows remain for recovery, without duplicating successful ones.
    pub fn restore_windows<T>(
        &mut self,
        mut open: impl FnMut(&SessionWindow) -> Option<T>,
    ) -> Vec<T> {
        let mut opened = Vec::with_capacity(self.windows.len());
        self.windows.retain(|window| {
            if window.tabs.is_empty() {
                return false;
            }
            if let Some(id) = open(window) {
                opened.push(id);
                false
            } else {
                true
            }
        });
        opened
    }

    pub fn tab_count(&self) -> usize {
        self.windows.iter().map(|w| w.tabs.len()).sum()
    }

    pub fn is_empty(&self) -> bool {
        self.windows.iter().all(|window| window.tabs.is_empty())
    }
}

/// Snapshot of a window's tab strip for the session file.
pub fn snapshot_window(strip: &TabStrip, placement: Option<WindowPlacement>) -> SessionWindow {
    let mut tabs = Vec::with_capacity(strip.len());
    let mut active = None;
    let mut fallback = None;
    // A selected empty tab is omitted. Track its most recent predecessor
    // while serializing, so the common fallback needs no second scan or map.
    let predecessor = strip
        .mru()
        .iter()
        .rev()
        .copied()
        .find(|&id| Some(id) != strip.active_id());
    let mut previous = None;
    for tab in strip.tabs() {
        if !is_restorable(&tab.url) && !tab.pinned {
            continue;
        }
        if strip.active_id() == Some(tab.id) {
            active = Some(tabs.len());
        } else if Some(tab.id) == predecessor {
            previous = Some(tabs.len());
        }
        let candidate = (tabs.len(), tab.last_active_ms);
        if fallback.is_none_or(|(_, last_active_ms)| candidate.1 > last_active_ms) {
            fallback = Some(candidate);
        }
        tabs.push(SessionTab {
            url: tab.url.clone(),
            title: tab.title.clone(),
            pinned: tab.pinned,
            context: tab.context.clone(),
            zoom: if (0.25..=5.0).contains(&tab.zoom) {
                tab.zoom
            } else {
                1.0
            },
            last_active_ms: tab.last_active_ms,
        });
    }
    let active = active.or(previous).or_else(|| {
        if tabs.is_empty() || strip.mru().is_empty() {
            return None;
        }
        let mut saved_indices = std::collections::HashMap::with_capacity(tabs.len());
        for (index, tab) in strip
            .tabs()
            .iter()
            .filter(|tab| is_restorable(&tab.url) || tab.pinned)
            .enumerate()
        {
            saved_indices.insert(tab.id, index);
        }
        strip
            .mru()
            .iter()
            .rev()
            .find_map(|id| saved_indices.get(id).copied())
    });
    SessionWindow {
        tabs,
        // An empty new tab is not saved. Prefer actually activated tabs:
        // a background open also sets the timestamp. If no saved tab was
        // activated in this run, fall back to the stored timestamps.
        active: active
            .or_else(|| fallback.map(|(index, _)| index))
            .unwrap_or(0),
        placement,
    }
}

/// Whether a URL from a persisted session file is safe to restore into a tab.
fn safe_session_url(url: &str) -> bool {
    if url.is_empty() || url.len() > 8192 || url.chars().any(char::is_control) {
        return false;
    }
    if url == "about:blank" {
        return true;
    }
    let Some((scheme, _)) = url.split_once(':') else {
        return false;
    };
    if scheme.eq_ignore_ascii_case("file") {
        return crate::navigation::is_local_file_url(url);
    }
    ["http", "https", "velocity", "chrome-extension"]
        .iter()
        .any(|allowed| scheme.eq_ignore_ascii_case(allowed))
}

/// Rebuilds unloaded tabs from a saved window. Returns the strip; the caller
/// creates a WebView only for the active tab (lazy restore).
pub fn restore_window(window: &SessionWindow) -> TabStrip {
    restore_window_with_volumes(window, &std::collections::HashMap::new())
}

/// Use the current profile's levels, including for tabs loaded only later.
/// A restored tab already has its URL, so loading it need not change hosts.
pub fn restore_window_with_volumes(
    window: &SessionWindow,
    volumes: &std::collections::HashMap<String, u16>,
) -> TabStrip {
    let mut strip = TabStrip::new();
    if let Some(id) = append_saved_tabs(&mut strip, window, volumes, |_| None) {
        strip.activate(id);
    }
    strip
}

/// Append saved tabs without creating any views or replacing existing tabs.
/// The caller may activate the saved selection if it survived validation.
pub(crate) fn append_saved_tabs(
    strip: &mut TabStrip,
    window: &SessionWindow,
    volumes: &std::collections::HashMap<String, u16>,
    mut favicon_for_url: impl FnMut(&str) -> Option<std::sync::Arc<str>>,
) -> Option<super::TabId> {
    let mut active_id = None;
    strip.tabs.reserve(window.tabs.len());
    // Pinned tabs first, preserving relative order (older files or manual
    // edits might not have them in front).
    // Only the prefix through the last pin can need reordering.
    let end = window
        .tabs
        .iter()
        .rposition(|tab| tab.pinned)
        .map_or(0, |i| i + 1);
    let saved = window.tabs.iter().enumerate();
    let prefix = saved.clone().take(end);
    let ordered = prefix
        .clone()
        .filter(|(_, tab)| tab.pinned)
        .chain(prefix.filter(|(_, tab)| !tab.pinned))
        .chain(saved.skip(end));
    for (index, saved) in ordered {
        if !safe_session_url(&saved.url) {
            continue;
        }
        let id = strip.allocate_id();
        let mut tab = Tab::new(id, saved.url.clone());
        tab.favicon = favicon_for_url(&saved.url);
        if !saved.title.is_empty() {
            tab.title.clone_from(&saved.title);
        }
        if !volumes.is_empty() {
            if let Some(parsed) = crate::navigation::parse_web_url(&saved.url) {
                let level = parsed
                    .host_str()
                    .and_then(|host| volumes.get(host))
                    .copied();
                tab.volume = crate::browser::volume::volume_for_site(level);
            }
        }
        tab.pinned = saved.pinned;
        if !saved.context.is_empty() && saved.context != DEFAULT_CONTEXT {
            tab.context.clone_from(&saved.context);
        }
        tab.zoom = if (0.25..=5.0).contains(&saved.zoom) {
            saved.zoom
        } else {
            1.0
        };
        tab.last_active_ms = saved.last_active_ms;
        strip.insert(tab, super::InsertAt::End, false);
        if index == window.active {
            active_id = Some(id);
        }
    }
    active_id
}

pub fn save(conn: &Connection, kind: &str, session: &Session) -> storage::Result<()> {
    let data =
        serde_json::to_string(session).map_err(|e| storage::Error::Invalid(e.to_string()))?;
    conn.prepare_cached(
        "INSERT INTO sessions (kind, data, updated_at) VALUES (?1, ?2, ?3)
         ON CONFLICT(kind) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at
         WHERE sessions.data IS NOT excluded.data",
    )?
    .execute(params![kind, data, now_ms()])?;
    Ok(())
}

/// Loads a session. A corrupt or incompatible document is logged and treated
/// as absent so startup can still proceed.
pub fn load(conn: &Connection, kind: &str) -> storage::Result<Option<Session>> {
    let mut statement = conn.prepare_cached("SELECT data FROM sessions WHERE kind = ?1")?;
    let mut rows = statement.query([kind])?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    // Borrow the SQLite text during decoding. Invalid UTF-8 is a corrupt
    // document too, not a reason to prevent the browser from opening.
    let data = match row.get_ref(0)?.as_str() {
        Ok(data) => data,
        Err(err) => {
            tracing::warn!(kind, %err, "ignoring session with invalid UTF-8");
            return Ok(None);
        }
    };
    let session = match serde_json::from_str::<Session>(data) {
        Ok(session) => session,
        Err(err) => {
            tracing::warn!(kind, %err, "ignoring corrupt session JSON");
            return Ok(None);
        }
    };
    if session.version != SESSION_VERSION {
        tracing::warn!(
            kind,
            found = session.version,
            supported = SESSION_VERSION,
            "ignoring session with unsupported version"
        );
        return Ok(None);
    }
    Ok(Some(session))
}

pub fn delete(conn: &Connection, kind: &str) -> storage::Result<()> {
    conn.prepare_cached("DELETE FROM sessions WHERE kind = ?1")?
        .execute([kind])?;
    Ok(())
}

/// Start-up rotation: the last run's `current` session becomes `previous`.
/// Returns that session (if any) so the caller can decide what to restore.
pub fn rotate_at_startup(conn: &Connection) -> storage::Result<Option<Session>> {
    rotate_session(conn, false)
}

fn rotate_session(conn: &Connection, keep_current: bool) -> storage::Result<Option<Session>> {
    conn.execute_batch("SAVEPOINT session_rotate")?;
    let outcome = (|| -> storage::Result<Option<Session>> {
        let last = load(conn, "current")?;
        if last.as_ref().is_some_and(|session| !session.is_empty()) {
            // Copy the same validated row in this transaction. Re-encoding
            // it would drop fields added by newer builds of this format.
            conn.prepare_cached(
                "INSERT INTO sessions(kind, data, updated_at)
                 SELECT 'previous', data, ?1 FROM sessions WHERE kind = 'current'
                 ON CONFLICT(kind) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at
                 WHERE sessions.data IS NOT excluded.data",
            )?.execute([now_ms()])?;
        }
        if !keep_current {
            delete(conn, "current")?;
        }
        Ok(last)
    })()
    .and_then(|last| {
        conn.execute_batch("RELEASE session_rotate")?;
        Ok(last)
    });
    if outcome.is_err() {
        let _ = conn.execute_batch("ROLLBACK TO session_rotate; RELEASE session_rotate");
    }
    outcome
}

/// A supervisor can restart us before the first new session is saved.
/// Keep `current` intact during startup, including an empty private-only
/// session; retrying must neither lose tabs nor resurrect an older run.
pub fn begin_supervised_run(
    conn: &Connection,
    recovering: bool,
) -> storage::Result<Option<Session>> {
    if recovering {
        load(conn, "current")
    } else {
        rotate_session(conn, true)
    }
}

/// Merges per-window closed-tab lists (each newest-first) into a single
/// newest-first list capped at [`CLOSED_TABS_LIMIT`]. Pass windows most
/// recently focused first: keeping only the top `CLOSED_TABS_LIMIT` references
/// avoids sorting or cloning entries past the limit, and preserves both
/// intra-window recency order and focus order on timestamp ties.
pub fn merge_closed_tabs<'a>(
    windows: impl IntoIterator<Item = impl IntoIterator<Item = &'a ClosedTab>>,
) -> Vec<ClosedTab> {
    let mut top: Vec<&'a ClosedTab> = Vec::with_capacity(CLOSED_TABS_LIMIT);
    let mut sorted = false;
    for tab in windows.into_iter().flatten() {
        if top.len() < CLOSED_TABS_LIMIT {
            top.push(tab);
            continue;
        }
        if !sorted {
            top.sort_by_key(|t| std::cmp::Reverse(t.closed_at_ms));
            sorted = true;
        }
        if let Some(last) = top.last() {
            if tab.closed_at_ms <= last.closed_at_ms {
                continue;
            }
        }
        let index = top.partition_point(|existing| existing.closed_at_ms >= tab.closed_at_ms);
        if index < CLOSED_TABS_LIMIT {
            top.pop();
            top.insert(index, tab);
        }
    }
    if !sorted {
        top.sort_by_key(|t| std::cmp::Reverse(t.closed_at_ms));
    }
    top.into_iter().cloned().collect()
}

/// Saves the current window snapshot and recently closed tabs as one
/// checkpoint. In particular, closing a tab cannot be persisted in only
/// one of the two collections if the second write fails.
pub fn save_current_with_closed_tabs(
    conn: &mut Connection,
    session: &Session,
    newest_first: &[ClosedTab],
) -> storage::Result<()> {
    let tx = conn.transaction()?;
    save(&tx, "current", session)?;
    replace_closed_tabs(&tx, newest_first)?;
    tx.commit()?;
    Ok(())
}

/// Saves the recent history in the newest-first order returned by `TabStrip::closed`.
#[cfg(test)]
fn save_closed_tabs(conn: &mut Connection, newest_first: &[ClosedTab]) -> storage::Result<()> {
    let tx = conn.transaction()?;
    replace_closed_tabs(&tx, newest_first)?;
    tx.commit()?;
    Ok(())
}

fn replace_closed_tabs(conn: &Connection, newest_first: &[ClosedTab]) -> storage::Result<()> {
    // IDs encode recency, even if several tabs closed in one millisecond.
    // Reuse the identical oldest prefix. Only replace the differing suffix
    // (usually a single push/pop, or nothing on a regular checkpoint).
    let mut existing =
        conn.prepare_cached("SELECT id, data, closed_at FROM closed_tabs ORDER BY id")?;
    let mut rows = existing.query([])?;
    let mut keep = None;
    // Keep one serialization buffer even when all entries have changed.
    // The first mismatch is still in the buffer when we start writing.
    let mut data = Vec::new();
    let mut tabs = newest_first.iter().take(CLOSED_TABS_LIMIT).rev();
    let mut first_change = None;
    for tab in tabs.by_ref() {
        data.clear();
        serde_json::to_writer(&mut data, tab)
            .map_err(|e| storage::Error::Invalid(e.to_string()))?;
        if let Some(row) = rows.next()? {
            if row
                .get_ref(1)?
                .as_str()
                .is_ok_and(|text| text.as_bytes() == data.as_slice())
                && row.get_ref(2)?.as_i64().ok() == Some(tab.closed_at_ms)
            {
                keep = Some(row.get::<_, i64>(0)?);
                continue;
            }
        }
        first_change = Some(tab);
        break;
    }
    if first_change.is_none() && rows.next()?.is_none() {
        return Ok(());
    }
    drop(rows);
    if let Some(id) = keep {
        conn.prepare_cached("DELETE FROM closed_tabs WHERE id > ?1")?
            .execute([id])?;
    } else {
        conn.execute("DELETE FROM closed_tabs", [])?;
    }
    if let Some(mut tab) = first_change {
        let mut stmt =
            conn.prepare_cached("INSERT INTO closed_tabs (data, closed_at) VALUES (?1, ?2)")?;
        loop {
            let text =
                std::str::from_utf8(&data).map_err(|e| storage::Error::Invalid(e.to_string()))?;
            stmt.execute(params![text, tab.closed_at_ms])?;
            let Some(next) = tabs.next() else { break };
            tab = next;
            data.clear();
            serde_json::to_writer(&mut data, tab)
                .map_err(|e| storage::Error::Invalid(e.to_string()))?;
        }
    }
    Ok(())
}

/// Read only after any pending exit cleanup. Loading first would leave a
/// stale copy in the window, which the first session checkpoint writes back.
pub fn startup_closed_tabs(
    conn: &mut Connection,
    clear: &crate::settings::ClearOnExit,
    pending: bool,
) -> storage::Result<Vec<ClosedTab>> {
    if pending {
        crate::history::clear_on_exit(conn, clear)?;
        if clear.history {
            return Ok(Vec::new());
        }
    }
    load_closed_tabs(conn)
}

/// Loads remembered closed tabs, oldest first (push them in order).
pub fn load_closed_tabs(conn: &Connection) -> storage::Result<Vec<ClosedTab>> {
    let mut stmt = conn.prepare_cached("SELECT data FROM closed_tabs ORDER BY id DESC LIMIT ?1")?;
    let mut rows = stmt.query([CLOSED_TABS_LIMIT as i64])?;
    let mut tabs = Vec::new();
    while let Some(row) = rows.next()? {
        // Skip a malformed document without discarding its valid neighbours.
        // Query errors still propagate to the caller.
        if let Some(tab) = row
            .get_ref(0)?
            .as_str()
            .ok()
            .and_then(|data| serde_json::from_str::<ClosedTab>(data).ok())
            .filter(|tab| safe_session_url(&tab.url))
        {
            tabs.push(tab);
        }
    }
    tabs.reverse();
    Ok(tabs)
}

// The event loop is not a storage acknowledgement. Keep a single scheduled
// write while SQLite is busy, and rebuild from the live windows on retry.
// An immediate window/exit save supersedes any previous acknowledgement.
#[cfg(any(shell, test))]
#[derive(Default)]
pub(crate) struct SaveSchedule {
    due: Option<std::time::Instant>,
    serial: u64,
    busy: bool,
    failures: u32,
}

#[cfg(any(shell, test))]
impl SaveSchedule {
    // The first recovery checkpoint has no debounce, but must wait for
    // acknowledgement and respect the same backoff as ordinary saves.
    #[cfg(any(test, all(windows, target_arch = "x86_64", feature = "cef-engine")))]
    pub fn can_start_now(&self, now: std::time::Instant) -> bool {
        !self.busy && self.due.is_none_or(|due| now >= due)
    }

    pub fn deadline(&self) -> Option<std::time::Instant> {
        self.due
    }

    pub fn ready(&mut self, now: std::time::Instant, dirty: bool) -> bool {
        if self.busy {
            return false;
        }
        // An explicit checkpoint can clear dirty flags during debounce.
        // A failed write still owns its retry even without another edit.
        if !dirty && self.failures == 0 {
            self.due = None;
            return false;
        }
        if dirty && self.due.is_none() {
            self.due = Some(now + std::time::Duration::from_millis(1500));
        }
        self.due.is_some_and(|due| now >= due)
    }

    pub fn begin(&mut self) -> u64 {
        self.due = None;
        self.busy = true;
        self.serial = self.serial.wrapping_add(1);
        self.serial
    }

    pub fn finish(&mut self, serial: u64, success: bool, now: std::time::Instant) {
        if serial != self.serial || !self.busy {
            return;
        }
        self.busy = false;
        if success {
            self.failures = 0;
        } else {
            // 2, 4, 8, 16, 32 seconds. Never spin on a full disk.
            self.failures = (self.failures + 1).min(5);
            self.due = Some(now + std::time::Duration::from_secs(1 << self.failures));
        }
    }
}

#[test]
fn cleared_dirty_flags_cancel_a_debounced_checkpoint() {
    let now = std::time::Instant::now();
    let mut schedule = SaveSchedule::default();
    assert!(!schedule.ready(now, true));
    let due = schedule.deadline().unwrap();
    assert!(!schedule.ready(due, false));
    assert_eq!(schedule.deadline(), None);
}

#[test]
fn retry_latest_session_after_failure_without_another_edit() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut schedule = SaveSchedule::default();
    assert!(!schedule.ready(now, false));
    assert_eq!(schedule.deadline(), None);
    assert!(!schedule.ready(now, true));
    assert!(schedule.ready(now + Duration::from_secs(2), true));
    let old = schedule.begin();
    assert!(!schedule.ready(now + Duration::from_secs(60), true));
    let current = schedule.begin();
    schedule.finish(old, false, now);
    assert_eq!(schedule.deadline(), None);
    schedule.finish(current, false, now);
    assert!(!schedule.ready(now, false));
    assert!(schedule.ready(now + Duration::from_secs(2), false));
    let retry = schedule.begin();
    schedule.finish(retry, true, now);
    schedule.finish(current, false, now);
    assert_eq!(schedule.deadline(), None);
    for delay in [2, 4, 8, 16, 32, 32] {
        let n = schedule.begin();
        schedule.finish(n, false, now);
        assert_eq!(schedule.deadline(), Some(now + Duration::from_secs(delay)));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        storage::{open_memory_connection, PROFILE_SCHEMA},
        tabs::InsertAt,
    };

    fn sample_strip() -> TabStrip {
        let mut strip = TabStrip::new();
        for (i, url) in [
            "https://a.example/",
            "velocity://newtab",
            "https://b.example/page",
            "velocity://settings",
        ]
        .iter()
        .enumerate()
        {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, *url);
            tab.title = format!("Tab {i}");
            strip.insert(tab, InsertAt::End, false);
        }
        strip
    }

    #[test]
    fn snapshot_skips_blank_tabs_and_tracks_active() {
        let mut strip = sample_strip();
        let ids = strip.ids();
        strip.activate(ids[2]);
        let window = snapshot_window(&strip, None);
        assert_eq!(window.tabs.len(), 3);
        assert_eq!(window.tabs[window.active].url, "https://b.example/page");
    }

    #[test]
    fn selected_empty_tab_restores_the_most_recent_saved_tab() {
        let mut strip = sample_strip();
        let ids = strip.ids();
        strip.set_pinned(ids[0], true);
        strip.activate_at(ids[0], 10);
        strip.activate_at(ids[2], 20);
        strip.activate_at(ids[1], 30);
        // Opening a tab in the background stamps it without activating it.
        strip.get_mut(ids[3]).unwrap().last_active_ms = 31;

        let snapshot = snapshot_window(&strip, None);
        assert_eq!(snapshot.tabs.len(), 3);
        assert_eq!(
            restore_window(&snapshot).active().unwrap().url,
            "https://b.example/page"
        );
    }

    #[test]
    fn restored_tabs_use_current_site_volumes_before_the_first_load() {
        let mut strip = sample_strip();
        let ids = strip.ids();
        strip.activate(ids[0]);
        let window = snapshot_window(&strip, None);
        let levels = std::collections::HashMap::from([
            ("a.example".to_string(), 0),
            ("b.example".to_string(), 175),
            ("settings".to_string(), 70),
        ]);
        let restored = restore_window_with_volumes(&window, &levels);
        assert_eq!(restored.active().unwrap().volume, 0);
        assert_eq!(restored.tabs()[1].volume, 175);
        assert_eq!(restored.tabs()[2].volume, 100);
        assert_eq!(restore_window(&window).active().unwrap().volume, 100);
    }

    #[test]
    fn partial_window_restore_keeps_only_failed_windows_in_original_order() {
        let mut session = Session::default();
        for n in 0..5 {
            let mut window = snapshot_window(&sample_strip(), None);
            window.tabs[0].title = n.to_string();
            session.windows.push(window);
        }
        session.windows.insert(2, SessionWindow::default());
        let opened = session.restore_windows(|window| {
            let n = window.tabs[0].title.parse::<usize>().unwrap();
            (n % 2 == 0).then_some(n)
        });
        assert_eq!(opened, [0, 2, 4]);
        let retried = session.restore_windows(|window| Some(window.tabs[0].title.clone()));
        assert_eq!(retried, ["1", "3"]);
        assert!(session.windows.is_empty());
    }

    #[test]
    fn restore_roundtrip_is_lazy() {
        let mut strip = sample_strip();
        let ids = strip.ids();
        strip.set_pinned(ids[2], true);
        strip.get_mut(ids[0]).unwrap().zoom = 1.25;
        strip.get_mut(ids[0]).unwrap().context = "proxy:7".into();
        strip.activate(ids[0]);
        let window = snapshot_window(&strip, None);
        let restored = restore_window(&window);
        assert_eq!(restored.len(), 3);
        assert!(restored.tabs()[0].pinned);
        assert_eq!(restored.tabs()[0].url, "https://b.example/page");
        let active = restored.active().unwrap();
        assert_eq!(active.url, "https://a.example/");
        assert_eq!(active.zoom, 1.25);
        assert_eq!(active.context, "proxy:7");
        assert!(restored
            .tabs()
            .iter()
            .all(|t| t.state == crate::tabs::TabState::Unloaded));
    }

    #[test]
    fn startup_preserves_extra_fields_of_a_supported_session() {
        for supervised in [false, true] {
            let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
            let raw = r#"{"version":1,"windows":[{"tabs":[{"url":"https://example.org/","extra":3}]}],"future":true}"#;
            conn.execute(
                "INSERT INTO sessions(kind, data, updated_at) VALUES ('current', ?1, 0)",
                [raw],
            )
            .unwrap();
            let last = if supervised {
                begin_supervised_run(&conn, false)
            } else {
                rotate_at_startup(&conn)
            }
            .unwrap()
            .unwrap();
            assert_eq!(last.windows[0].tabs.len(), 1);
            let previous: String = conn
                .query_row(
                    "SELECT data FROM sessions WHERE kind='previous'",
                    [],
                    |row| row.get(0),
                )
                .unwrap();
            assert_eq!(previous, raw);
            assert_eq!(load(&conn, "current").unwrap().is_some(), supervised);
        }
    }

    #[test]
    fn measure_supervised_startup() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        for n in [1, 10, 20, 50, 100] {
            let mut session = Session::default();
            let mut window = snapshot_window(&sample_strip(), None);
            window.tabs.resize(n, window.tabs[0].clone());
            session.windows.push(window);
            save(&conn, "current", &session).unwrap();
            let start = std::time::Instant::now();
            for _ in 0..500 {
                let last = begin_supervised_run(&conn, false).unwrap().unwrap();
                assert_eq!(last.windows[0].tabs.len(), n);
            }
            eprintln!("{n} tabs: {:?} per rotation", start.elapsed() / 500);
        }
    }

    #[test]
    fn invalid_text_does_not_block_startup_or_replace_the_last_backup() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let backup = Session {
            windows: vec![snapshot_window(&sample_strip(), None)],
            ..Default::default()
        };
        save(&conn, "previous", &backup).unwrap();
        conn.execute("INSERT INTO sessions(kind, data, updated_at) VALUES ('current', CAST(X'FF' AS TEXT), 0)", []).unwrap();
        assert_eq!(begin_supervised_run(&conn, false).unwrap(), None);
        assert_eq!(rotate_at_startup(&conn).unwrap(), None);
        assert_eq!(load(&conn, "previous").unwrap(), Some(backup));
    }

    #[test]
    fn restore_only_accepts_local_file_tabs() {
        let window: SessionWindow = serde_json::from_str(
            r#"{"tabs":[{"url":"file://server/share/test.html"},
                        {"url":"file:////server/share"},
                        {"url":"file:///C:/Documents/test.html"},
                        {"url":"HTTPS://example.org/"}],"active":3}"#,
        )
        .unwrap();
        let strip = restore_window(&window);
        assert_eq!(strip.len(), 2);
        assert_eq!(strip.tabs()[0].url, "file:///C:/Documents/test.html");
        assert_eq!(strip.active().unwrap().url, "HTTPS://example.org/");
    }

    #[test]
    fn save_load_and_rotate() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        assert_eq!(load(&conn, "current").unwrap(), None);
        let strip = sample_strip();
        let session = Session {
            windows: vec![snapshot_window(
                &strip,
                Some(WindowPlacement {
                    x: 10,
                    y: 20,
                    width: 1280,
                    height: 800,
                    maximized: false,
                }),
            )],
            clean_exit: false,
            ..Default::default()
        };
        save(&conn, "current", &session).unwrap();
        assert_eq!(load(&conn, "current").unwrap().as_ref(), Some(&session));

        let last = rotate_at_startup(&conn).unwrap().unwrap();
        assert!(!last.clean_exit);
        assert_eq!(load(&conn, "current").unwrap(), None);
        assert_eq!(load(&conn, "previous").unwrap(), Some(session));
        // A second start-up with no session must not wipe `previous`.
        assert_eq!(rotate_at_startup(&conn).unwrap(), None);
        assert!(load(&conn, "previous").unwrap().is_some());
    }

    #[test]
    fn a_crash_before_ready_keeps_the_session_for_another_attempt() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let session = Session {
            windows: vec![snapshot_window(&sample_strip(), None)],
            clean_exit: false,
            ..Default::default()
        };
        save(&conn, "current", &session).unwrap();
        assert_eq!(
            begin_supervised_run(&conn, false).unwrap(),
            Some(session.clone())
        );
        for _ in 0..3 {
            assert_eq!(
                begin_supervised_run(&conn, true).unwrap(),
                Some(session.clone())
            );
            assert_eq!(load(&conn, "current").unwrap(), Some(session.clone()));
        }
        assert_eq!(load(&conn, "previous").unwrap(), Some(session.clone()));
        // A private-only run saved no windows. Its retry must not resurrect
        // the normal windows still present in the older `previous` record.
        let empty = Session::default();
        save(&conn, "current", &empty).unwrap();
        assert_eq!(begin_supervised_run(&conn, true).unwrap(), Some(empty));
        assert_eq!(load(&conn, "previous").unwrap(), Some(session));
    }

    #[test]
    fn failed_rotation_does_not_replace_previous_with_unclean_current() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let strip = sample_strip();
        let previous = Session {
            windows: vec![snapshot_window(&strip, None)],
            saved_at_ms: 10,
            ..Session::default()
        };
        let current = Session {
            saved_at_ms: 20,
            clean_exit: false,
            windows: vec![snapshot_window(&strip, None), snapshot_window(&strip, None)],
            ..Session::default()
        };
        save(&conn, "previous", &previous).unwrap();
        save(&conn, "current", &current).unwrap();
        // Non-supervised startup writes "previous" first. Failing the
        // subsequent removal of "current" must roll back that first write.
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_rotation BEFORE DELETE ON sessions
             WHEN OLD.kind = 'current' BEGIN SELECT RAISE(ABORT, 'fixture delete failure'); END;",
        )
        .unwrap();
        assert!(rotate_at_startup(&conn).is_err());
        assert_eq!(load(&conn, "previous").unwrap(), Some(previous));
        assert_eq!(load(&conn, "current").unwrap().as_ref(), Some(&current));

        conn.execute_batch("DROP TRIGGER fail_rotation").unwrap();
        assert_eq!(rotate_at_startup(&conn).unwrap().as_ref(), Some(&current));
        assert_eq!(load(&conn, "previous").unwrap(), Some(current));
        assert_eq!(load(&conn, "current").unwrap(), None);
    }

    #[test]
    fn corrupt_session_is_ignored() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        conn.execute(
            "INSERT INTO sessions (kind, data, updated_at) VALUES ('current', '{not json', 0)",
            [],
        )
        .unwrap();
        assert_eq!(load(&conn, "current").unwrap(), None);
        conn.execute(
            "UPDATE sessions SET data = '{\"version\": 999, \"windows\": []}'",
            [],
        )
        .unwrap();
        assert_eq!(load(&conn, "current").unwrap(), None);
    }

    #[test]
    fn restore_tolerates_bad_values() {
        let window: SessionWindow = serde_json::from_str(
            r#"{"tabs":[{"url":"https://a.example/","zoom":99.0,"context":""},
                        {"url":"javascript:alert(1)"},
                        {"url":"data:text/html,hi"},
                        {"url":"https://b.example/"}],"active":7}"#,
        )
        .unwrap();
        let strip = restore_window(&window);
        assert_eq!(strip.len(), 2);
        assert_eq!(strip.tabs()[0].zoom, 1.0);
        assert_eq!(strip.tabs()[0].context, DEFAULT_CONTEXT);
        // Out-of-range active index falls back to the first tab.
        assert_eq!(strip.active_id(), Some(strip.tabs()[0].id));
    }

    #[test]
    fn manual_restore_appends_lazy_tabs_and_keeps_saved_metadata() {
        let mut strip = sample_strip();
        let original = strip.active_id().unwrap();
        strip.set_pinned(original, true);
        let saved: SessionWindow = serde_json::from_str(
            r#"{"tabs":[{"url":"https://restored.example/","title":"Saved title","zoom":1.5,
                        "context":"proxy:7","last_active_ms":500},
                        {"url":"chrome-extension://example/settings.html","pinned":true}],
                "active":0}"#,
        )
        .unwrap();
        let volumes = std::collections::HashMap::from([("restored.example".to_string(), 175)]);
        let selected = append_saved_tabs(&mut strip, &saved, &volumes, |url| {
            (url == "https://restored.example/").then(|| "cached icon".into())
        })
        .unwrap();
        assert_eq!(strip.active_id(), Some(original));
        assert_eq!(strip.tabs()[0].id, original);
        assert!(strip.tabs()[1].pinned);
        assert_eq!(
            strip.tabs()[1].url,
            "chrome-extension://example/settings.html"
        );
        let restored = strip.get(selected).unwrap();
        assert_eq!(restored.title, "Saved title");
        assert_eq!(restored.zoom, 1.5);
        assert_eq!(restored.context, "proxy:7");
        assert_eq!(restored.volume, 175);
        assert_eq!(restored.last_active_ms, 500);
        assert_eq!(restored.favicon.as_deref(), Some("cached icon"));
        assert_eq!(restored.state, crate::tabs::TabState::Unloaded);
        assert_eq!(strip.tabs()[1].state, crate::tabs::TabState::Unloaded);
    }

    #[test]
    fn manual_restore_does_not_replace_the_active_tab_when_saved_selection_is_invalid() {
        let mut strip = sample_strip();
        let original = strip.active_id();
        let saved: SessionWindow = serde_json::from_str(
            r#"{"tabs":[{"url":"data:text/plain,unexpected"},{"url":"https://saved.example/"}]}"#,
        )
        .unwrap();
        let count = strip.len();
        assert_eq!(
            append_saved_tabs(&mut strip, &saved, &Default::default(), |_| None),
            None
        );
        assert_eq!(strip.len(), count + 1);
        assert_eq!(strip.active_id(), original);
    }

    #[test]
    fn placement_sanity() {
        let ok = WindowPlacement {
            x: -8,
            y: -8,
            width: 1936,
            height: 1056,
            maximized: true,
        };
        assert!(ok.is_sane());
        assert!(!WindowPlacement { width: 10, ..ok }.is_sane());
        assert!(!WindowPlacement { x: 1_000_000, ..ok }.is_sane());
    }

    #[test]
    fn failed_closed_tab_write_keeps_the_entire_previous_checkpoint() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut strip = sample_strip();
        let ids = strip.ids();
        strip.close(ids[0], 100);
        let before = Session {
            windows: vec![snapshot_window(&strip, None)],
            ..Session::default()
        };
        let old_closed: Vec<_> = strip.closed().cloned().collect();
        save_current_with_closed_tabs(&mut conn, &before, &old_closed).unwrap();

        strip.close(ids[2], 101);
        let after = Session {
            windows: vec![snapshot_window(&strip, None)],
            ..Session::default()
        };
        let new_closed: Vec<_> = strip.closed().cloned().collect();
        // Fail after the current snapshot was written but before
        // the additional closed tab has been inserted.
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_second_closed_tab BEFORE INSERT ON closed_tabs
             WHEN NEW.closed_at = 101 BEGIN SELECT RAISE(ABORT, 'fixture write failure'); END;",
        )
        .unwrap();
        assert!(save_current_with_closed_tabs(&mut conn, &after, &new_closed).is_err());
        assert_eq!(load(&conn, "current").unwrap(), Some(before));
        assert_eq!(load_closed_tabs(&conn).unwrap(), old_closed);

        conn.execute_batch("DROP TRIGGER fail_second_closed_tab")
            .unwrap();
        save_current_with_closed_tabs(&mut conn, &after, &new_closed).unwrap();
        assert_eq!(load(&conn, "current").unwrap(), Some(after));
        assert_eq!(
            load_closed_tabs(&conn).unwrap(),
            new_closed.into_iter().rev().collect::<Vec<_>>(),
        );
    }

    #[test]
    fn checkpoints_keep_unchanged_closed_rows_and_reconcile_the_tail() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut closed = Vec::new();
        let mut session = Session::default();
        for index in 0..CLOSED_TABS_LIMIT {
            closed.insert(
                0,
                ClosedTab {
                    url: format!("https://example.org/{index}"),
                    title: "Test".into(),
                    pinned: false,
                    context: "default".into(),
                    index,
                    closed_at_ms: 100,
                },
            );
        }
        let mut write = |conn: &mut Connection, tabs: &[ClosedTab]| {
            session.saved_at_ms += 1;
            let before = conn.total_changes();
            save_current_with_closed_tabs(conn, &session, tabs).unwrap();
            assert_eq!(load(conn, "current").unwrap().as_ref(), Some(&session));
            let actual = load_closed_tabs(conn).unwrap();
            assert_eq!(
                actual.iter().rev().collect::<Vec<_>>(),
                tabs.iter().take(CLOSED_TABS_LIMIT).collect::<Vec<_>>()
            );
            conn.total_changes() - before
        };
        write(&mut conn, &closed);
        assert_eq!(write(&mut conn, &closed), 1);
        let last = closed.remove(0);
        assert_eq!(write(&mut conn, &closed), 2);
        closed.insert(0, last);
        assert_eq!(write(&mut conn, &closed), 2);
        closed.remove(10);
        closed[12].title = "Renamed".into();
        write(&mut conn, &closed);
        closed.insert(0, closed[1].clone());
        closed.insert(0, closed[2].clone());
        write(&mut conn, &closed);
        write(&mut conn, &[]);
    }

    #[test]
    fn crash_cleanup_cannot_repopulate_the_closed_list_on_the_next_save() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut strip = sample_strip();
        let first = strip.ids()[0];
        strip.close(first, 42);
        let closed: Vec<_> = strip.closed().cloned().collect();
        save_closed_tabs(&mut conn, &closed).unwrap();
        let clear = crate::settings::ClearOnExit {
            history: true,
            ..Default::default()
        };
        // At startup a snapshot must never escape from before cleanup.
        assert_eq!(
            startup_closed_tabs(&mut conn, &clear, false).unwrap(),
            closed
        );
        assert_eq!(
            startup_closed_tabs(&mut conn, &Default::default(), true).unwrap(),
            closed
        );
        let restored = startup_closed_tabs(&mut conn, &clear, true).unwrap();
        assert!(load_closed_tabs(&conn).unwrap().is_empty());
        save_closed_tabs(&mut conn, &restored).unwrap();
        assert!(load_closed_tabs(&conn).unwrap().is_empty());
    }

    #[test]
    fn exit_cleanup_omits_interrupted_download_records_without_touching_files() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("unfinished.zip");
        std::fs::write(&path, "partial").unwrap();
        let id = crate::downloads::insert(
            &conn,
            "https://a.example/f",
            &path.to_string_lossy(),
            "",
            10,
            false,
        )
        .unwrap();
        let clear = crate::settings::ClearOnExit {
            downloads: true,
            ..Default::default()
        };
        crate::history::clear_on_exit(&mut conn, &clear).unwrap();
        crate::downloads::mark_stale_interrupted(&conn).unwrap();
        assert!(crate::downloads::get(&conn, id).unwrap().is_none());
        assert_eq!(std::fs::read(path).unwrap(), b"partial");
    }

    #[test]
    fn one_broken_closed_tab_cannot_prevent_startup() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut strip = sample_strip();
        strip.close(strip.ids()[0], 100);
        let closed: Vec<_> = strip.closed().cloned().collect();
        save_closed_tabs(&mut conn, &closed).unwrap();
        conn.execute(
            "INSERT INTO closed_tabs (data, closed_at) VALUES (CAST(X'FF' AS TEXT), 101)",
            [],
        )
        .unwrap();
        let mut network = closed[0].clone();
        network.url = "file://server/share".into();
        conn.execute(
            "INSERT INTO closed_tabs (data, closed_at) VALUES (?1, 102)",
            [serde_json::to_string(&network).unwrap()],
        )
        .unwrap();
        assert_eq!(
            startup_closed_tabs(&mut conn, &Default::default(), false).unwrap(),
            closed
        );
        save_closed_tabs(&mut conn, &closed).unwrap();
        assert_eq!(
            conn.query_row("SELECT count(*) FROM closed_tabs", [], |row| row
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
    }

    #[test]
    fn closed_tabs_persist_in_order() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut strip = sample_strip();
        let ids = strip.ids();
        // Two tabs may close in the same millisecond. Recency comes from the
        // order of the strip, not from sorting the timestamps.
        strip.close(ids[0], 100);
        strip.close(ids[2], 100);
        let closed: Vec<_> = strip.closed().cloned().collect();
        save_closed_tabs(&mut conn, &closed).unwrap();
        let loaded = load_closed_tabs(&conn).unwrap();
        assert_eq!(loaded.len(), 2);
        assert_eq!(loaded[0].url, "https://a.example/");
        assert_eq!(loaded[1].url, "https://b.example/page");

        let mut fresh = TabStrip::new();
        for tab in loaded {
            fresh.push_closed(tab);
        }
        assert_eq!(fresh.pop_closed().unwrap().url, "https://b.example/page");

        save_closed_tabs(&mut conn, &[]).unwrap();
        assert!(load_closed_tabs(&conn).unwrap().is_empty());
    }

    #[test]
    fn hundred_tab_session_restores_lazily_with_unique_ids() {
        let mut strip = TabStrip::new();
        for i in 0..100 {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, format!("https://site-{i}.example/article/{i}"));
            tab.title = format!("Article {i}");
            tab.pinned = i % 25 == 0;
            tab.last_active_ms = 1_000_000 + i as i64;
            strip.insert(tab, InsertAt::End, false);
        }
        let chosen = strip.ids()[57];
        let chosen_url = strip.get(chosen).unwrap().url.clone();
        strip.activate(chosen);

        let window = snapshot_window(&strip, None);
        assert_eq!(window.tabs.len(), 100);

        let restored = restore_window(&window);
        assert_eq!(restored.len(), 100);
        assert_eq!(restored.active().unwrap().url, chosen_url);
        assert!(restored.tabs()[..4].iter().all(|t| t.pinned));
        assert!(restored.tabs()[4..].iter().all(|t| !t.pinned));
        assert!(restored
            .tabs()
            .iter()
            .all(|t| t.state == crate::tabs::TabState::Unloaded));

        let unique: std::collections::HashSet<_> = restored.ids().into_iter().collect();
        assert_eq!(unique.len(), 100);
    }

    #[test]
    fn merge_closed_tabs_preserves_all_windows_and_respects_recency_and_limit() {
        let mk = |url: &str, ms: i64| ClosedTab {
            url: url.into(),
            title: url.into(),
            pinned: false,
            context: DEFAULT_CONTEXT.into(),
            index: 0,
            closed_at_ms: ms,
        };
        // Window B is focused (most recent) with an empty closed list; Window A
        // has two closed tabs sharing the same millisecond (newest-first).
        let win_b: Vec<ClosedTab> = Vec::new();
        let win_a = [
            mk("https://a2.example/", 100),
            mk("https://a1.example/", 100),
        ];
        let win_c = [mk("https://c1.example/", 200)];
        let merged = merge_closed_tabs([win_b.iter(), win_a.iter(), win_c.iter()]);
        let urls: Vec<&str> = merged.iter().map(|t| t.url.as_str()).collect();
        assert_eq!(
            urls,
            vec![
                "https://c1.example/",
                "https://a2.example/",
                "https://a1.example/"
            ]
        );

        let many: Vec<ClosedTab> = (0..(CLOSED_TABS_LIMIT + 10))
            .map(|i| mk(&format!("https://t{i}.example/"), i as i64))
            .collect();
        let capped = merge_closed_tabs([many.iter()]);
        assert_eq!(capped.len(), CLOSED_TABS_LIMIT);
        assert_eq!(capped[0].closed_at_ms, (CLOSED_TABS_LIMIT + 9) as i64);
    }

    #[test]
    fn merge_closed_tabs_handles_empty_cross_window_ties_and_many_windows() {
        let mk = |url: &str, ms: i64| ClosedTab {
            url: url.into(),
            title: url.into(),
            pinned: false,
            context: DEFAULT_CONTEXT.into(),
            index: 0,
            closed_at_ms: ms,
        };
        let empty: [ClosedTab; 0] = [];
        assert!(merge_closed_tabs([empty.iter()]).is_empty());

        // Focus order breaks cross-window ties (first window passed wins).
        let focused = [mk("https://focused.example/", 500)];
        let background = [mk("https://bg.example/", 500)];
        let tied = merge_closed_tabs([focused.iter(), background.iter()]);
        assert_eq!(tied[0].url, "https://focused.example/");
        assert_eq!(tied[1].url, "https://bg.example/");

        // 4 windows x 20 entries: only the newest CLOSED_TABS_LIMIT survive.
        let windows: Vec<Vec<ClosedTab>> = (0..4)
            .map(|w| {
                (0..20)
                    .map(|i| mk(&format!("https://w{w}-{i}.example/"), (w * 100 + i) as i64))
                    .collect()
            })
            .collect();
        let merged = merge_closed_tabs(windows.iter().map(|w| w.iter()));
        assert_eq!(merged.len(), CLOSED_TABS_LIMIT);
        assert_eq!(merged[0].closed_at_ms, 319);
        assert!(merged
            .windows(2)
            .all(|p| p[0].closed_at_ms >= p[1].closed_at_ms));
    }

    #[test]
    fn two_hundred_tab_multi_window_session_roundtrips_with_mru_and_bad_zoom() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut strip = TabStrip::new();
        for i in 0..200 {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, format!("https://site-{i}.example/item/{i}"));
            tab.title = format!("Item {i}");
            tab.pinned = i < 15;
            tab.context = if i % 10 == 0 {
                format!("proxy:{}", i / 10 + 1)
            } else {
                DEFAULT_CONTEXT.into()
            };
            tab.zoom = match i {
                5 => f64::NAN,
                6 => -1.0,
                7 => 99.0,
                _ => 1.0,
            };
            tab.last_active_ms = 5_000 + i as i64;
            strip.insert(tab, InsertAt::End, false);
        }
        let ids = strip.ids();
        // Activate a restorable tab, then open a newtab and make it active so
        // snapshot_window falls back to MRU instead of the trailing timestamp.
        strip.activate(ids[42]);
        let blank_id = strip.allocate_id();
        strip.insert(Tab::new(blank_id, "velocity://newtab"), InsertAt::End, true);

        let window = snapshot_window(&strip, None);
        assert_eq!(window.tabs.len(), 200);
        assert_eq!(
            window.tabs[window.active].url,
            "https://site-42.example/item/42"
        );

        let session = Session {
            windows: vec![window.clone(), window],
            saved_at_ms: 99_999,
            clean_exit: true,
            ..Default::default()
        };
        let closed: Vec<ClosedTab> = (0..40)
            .map(|i| ClosedTab {
                url: format!("https://closed-{i}.example/"),
                title: format!("Closed {i}"),
                pinned: false,
                context: DEFAULT_CONTEXT.into(),
                index: i,
                closed_at_ms: 10_000 + i as i64,
            })
            .collect();
        save_current_with_closed_tabs(&mut conn, &session, &closed).unwrap();
        let loaded = load(&conn, "current").unwrap().unwrap();
        assert_eq!(loaded.tab_count(), 400);
        assert_eq!(load_closed_tabs(&conn).unwrap().len(), CLOSED_TABS_LIMIT);

        let restored = restore_window(&loaded.windows[0]);
        assert_eq!(restored.len(), 200);
        assert!(restored.tabs()[..15].iter().all(|t| t.pinned));
        assert_eq!(
            restored.active().unwrap().url,
            "https://site-42.example/item/42"
        );
        assert_eq!(restored.tabs()[5].zoom, 1.0);
        assert_eq!(restored.tabs()[6].zoom, 1.0);
        assert_eq!(restored.tabs()[7].zoom, 1.0);
        assert_eq!(restored.tabs()[0].context, "proxy:1");
        assert!(restored
            .tabs()
            .iter()
            .all(|t| t.state == crate::tabs::TabState::Unloaded));
    }

    #[test]
    fn safe_session_url_rejects_control_chars_oversize_and_non_web_schemes() {
        assert!(safe_session_url("about:blank"));
        assert!(safe_session_url("https://example.org/path?a=1"));
        assert!(safe_session_url("velocity://settings"));
        assert!(safe_session_url("chrome-extension://abcdef/popup.html"));
        assert!(!safe_session_url(""));
        assert!(!safe_session_url("javascript:alert(1)"));
        assert!(!safe_session_url("data:text/html,hi"));
        assert!(!safe_session_url("https://example.org/\nnewline"));
        assert!(!safe_session_url("https://example.org/\0nul"));
        assert!(!safe_session_url(&format!(
            "https://example.org/{}",
            "a".repeat(8200)
        )));
    }

    #[test]
    fn append_saved_tabs_preserves_default_context_and_clamps_zoom_boundaries() {
        let mut strip = TabStrip::new();
        let saved = SessionWindow {
            tabs: vec![
                SessionTab {
                    url: "https://one.example/".into(),
                    title: String::new(),
                    pinned: false,
                    context: String::new(),
                    zoom: 0.24,
                    last_active_ms: 1,
                },
                SessionTab {
                    url: "https://two.example/".into(),
                    title: "Two".into(),
                    pinned: false,
                    context: DEFAULT_CONTEXT.into(),
                    zoom: 5.01,
                    last_active_ms: 2,
                },
                SessionTab {
                    url: "https://three.example/".into(),
                    title: "Three".into(),
                    pinned: false,
                    context: "proxy:9".into(),
                    zoom: 0.25,
                    last_active_ms: 3,
                },
            ],
            active: 2,
            placement: None,
        };
        let selected = append_saved_tabs(
            &mut strip,
            &saved,
            &std::collections::HashMap::new(),
            |_| None,
        )
        .unwrap();
        assert_eq!(strip.tabs()[0].context, DEFAULT_CONTEXT);
        assert_eq!(strip.tabs()[0].zoom, 1.0);
        assert_eq!(strip.tabs()[1].context, DEFAULT_CONTEXT);
        assert_eq!(strip.tabs()[1].zoom, 1.0);
        assert_eq!(strip.get(selected).unwrap().context, "proxy:9");
        assert_eq!(strip.get(selected).unwrap().zoom, 0.25);

        // Placement exact boundaries.
        let min_ok = WindowPlacement {
            x: -32768,
            y: -32768,
            width: 320,
            height: 240,
            maximized: false,
        };
        let max_ok = WindowPlacement {
            x: 32767,
            y: 32767,
            width: 16384,
            height: 16384,
            maximized: false,
        };
        assert!(min_ok.is_sane());
        assert!(max_ok.is_sane());
        assert!(!WindowPlacement {
            width: 319,
            ..min_ok
        }
        .is_sane());
        assert!(!WindowPlacement {
            height: 239,
            ..min_ok
        }
        .is_sane());
        assert!(!WindowPlacement {
            x: -32769,
            ..min_ok
        }
        .is_sane());
        assert!(!WindowPlacement { y: 32768, ..max_ok }.is_sane());
    }

    #[test]
    fn merge_closed_tabs_bounded_top_k_matches_full_stable_sort_across_many_windows() {
        let mk = |w: usize, i: usize, ms: i64| ClosedTab {
            url: format!("https://w{w}-t{i}.example/"),
            title: format!("W{w} T{i}"),
            pinned: false,
            context: DEFAULT_CONTEXT.into(),
            index: i,
            closed_at_ms: ms,
        };
        for win_count in [0usize, 1, 2, 5, 12] {
            let windows: Vec<Vec<ClosedTab>> = (0..win_count)
                .map(|w| {
                    (0..15)
                        .map(|i| mk(w, i, ((w * 13 + i * 7) % 11) as i64 - 3))
                        .collect()
                })
                .collect();
            let got = merge_closed_tabs(windows.iter().map(|w| w.iter()));
            let mut expected: Vec<ClosedTab> = windows.iter().flatten().cloned().collect();
            expected.sort_by_key(|t| std::cmp::Reverse(t.closed_at_ms));
            expected.truncate(CLOSED_TABS_LIMIT);
            assert_eq!(got, expected, "win_count={win_count}");
        }
    }

    #[test]
    fn replace_closed_tabs_rolls_back_on_error_and_handles_shrink_and_grow() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let make = |n: usize| -> Vec<ClosedTab> {
            (0..n)
                .map(|i| ClosedTab {
                    url: format!("https://c{i}.example/"),
                    title: format!("C{i}"),
                    pinned: false,
                    context: DEFAULT_CONTEXT.into(),
                    index: i,
                    closed_at_ms: 100 + i as i64,
                })
                .collect()
        };
        let initial = make(5);
        save_closed_tabs(&mut conn, &initial).unwrap();
        let longer = make(10);
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_closed_insert BEFORE INSERT ON closed_tabs
             WHEN NEW.closed_at = 108 BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(save_closed_tabs(&mut conn, &longer).is_err());
        assert_eq!(
            load_closed_tabs(&conn).unwrap(),
            initial.iter().rev().cloned().collect::<Vec<_>>()
        );
        conn.execute_batch("DROP TRIGGER fail_closed_insert")
            .unwrap();
        save_closed_tabs(&mut conn, &make(2)).unwrap();
        assert_eq!(load_closed_tabs(&conn).unwrap().len(), 2);
    }

    #[test]
    fn two_hundred_tab_session_snapshot_save_restore_and_closed_merge() {
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let mut strip = TabStrip::new();
        let mut active_id = None;
        for i in 0..200usize {
            let id = strip.allocate_id();
            let url = if i == 50 || i == 150 {
                "velocity://newtab".to_string()
            } else {
                format!("https://tab-{i}.example/")
            };
            let mut tab = Tab::new(id, url);
            tab.title = format!("Title {i}");
            tab.zoom = if i % 2 == 0 { 1.25 } else { 1.0 };
            tab.context = if i % 5 == 0 {
                "proxy:3".into()
            } else {
                DEFAULT_CONTEXT.into()
            };
            strip.insert(tab, InsertAt::End, false);
            if i < 12 {
                strip.set_pinned(id, true);
            }
            if i == 147 {
                active_id = Some(id);
            }
        }
        strip.activate(active_id.unwrap());
        let window = snapshot_window(&strip, None);
        assert_eq!(window.tabs.len(), 198);
        let session = Session {
            windows: vec![window],
            ..Session::default()
        };
        let closed: Vec<ClosedTab> = (0..(CLOSED_TABS_LIMIT + 10))
            .map(|i| ClosedTab {
                url: format!("https://closed-{i}.example/"),
                title: format!("Closed {i}"),
                pinned: false,
                context: DEFAULT_CONTEXT.into(),
                index: i,
                closed_at_ms: 1_000 + i as i64,
            })
            .collect();
        // save_current_with_closed_tabs expects newest-first order.
        let closed_newest_first: Vec<ClosedTab> = closed.into_iter().rev().collect();
        save_current_with_closed_tabs(&mut conn, &session, &closed_newest_first).unwrap();

        let rotated = rotate_at_startup(&conn).unwrap().unwrap();
        assert_eq!(rotated.windows.len(), 1);
        let restored = restore_window(&rotated.windows[0]);
        assert_eq!(restored.len(), 198);
        assert!(restored.tabs()[..12].iter().all(|t| t.pinned));
        assert!(restored.tabs()[12..].iter().all(|t| !t.pinned));
        let active = restored.get(restored.active_id().unwrap()).unwrap();
        assert_eq!(active.url, "https://tab-147.example/");
        assert_eq!(active.title, "Title 147");
        let saved_closed = load_closed_tabs(&conn).unwrap();
        assert_eq!(saved_closed.len(), CLOSED_TABS_LIMIT);
        // load_closed_tabs returns oldest-first so callers can push in order.
        assert_eq!(saved_closed[0].url, "https://closed-10.example/");
        assert_eq!(
            saved_closed.last().unwrap().url,
            format!("https://closed-{}.example/", CLOSED_TABS_LIMIT + 9)
        );
    }

    #[test]
    fn merge_closed_tabs_handles_empty_and_extreme_timestamps() {
        let mk = |url: &str, ms: i64| ClosedTab {
            url: url.into(),
            title: String::new(),
            pinned: false,
            context: DEFAULT_CONTEXT.into(),
            index: 0,
            closed_at_ms: ms,
        };
        let empty: Vec<Vec<ClosedTab>> = vec![vec![], vec![]];
        assert!(merge_closed_tabs(empty.iter().map(|w| w.iter())).is_empty());

        let windows = [
            vec![
                mk("https://min.example/", i64::MIN),
                mk("https://zero.example/", 0),
            ],
            vec![mk("https://max.example/", i64::MAX)],
        ];
        let merged = merge_closed_tabs(windows.iter().map(|w| w.iter()));
        assert_eq!(
            merged.iter().map(|t| t.closed_at_ms).collect::<Vec<_>>(),
            vec![i64::MAX, 0, i64::MIN]
        );
    }

    #[test]
    fn save_skips_rewriting_identical_session_row() {
        let conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let strip = sample_strip();
        let session = Session {
            windows: vec![snapshot_window(&strip, None)],
            ..Session::default()
        };
        let before = conn.total_changes();
        save(&conn, "current", &session).unwrap();
        let after_first = conn.total_changes();
        assert_eq!(after_first, before + 1);

        // Repeating an identical snapshot must not dirty a WAL page.
        save(&conn, "current", &session).unwrap();
        assert_eq!(conn.total_changes(), after_first);

        // Changing the session writes exactly once.
        let mut changed = session.clone();
        changed.windows[0].active = 1;
        save(&conn, "current", &changed).unwrap();
        assert_eq!(conn.total_changes(), after_first + 1);

        // Rotating an identical current session into previous also skips the second write.
        rotate_session(&conn, true).unwrap();
        let after_rotate = conn.total_changes();
        assert_eq!(after_rotate, after_first + 2);
        rotate_session(&conn, true).unwrap();
        assert_eq!(conn.total_changes(), after_rotate);
    }
}

#[test]
fn first_checkpoint_has_one_writer_and_retries_only_after_backoff() {
    use std::time::{Duration, Instant};
    let now = Instant::now();
    let mut schedule = SaveSchedule::default();
    assert!(schedule.can_start_now(now));
    let first = schedule.begin();
    assert!(!schedule.can_start_now(now + Duration::from_secs(60)));
    schedule.finish(first, false, now);
    assert!(!schedule.can_start_now(now + Duration::from_secs(1)));
    assert!(schedule.can_start_now(now + Duration::from_secs(2)));
    let second = schedule.begin();
    schedule.finish(first, true, now);
    assert!(!schedule.can_start_now(now + Duration::from_secs(3)));
    schedule.finish(second, true, now);
    assert_eq!(schedule.deadline(), None);
}
