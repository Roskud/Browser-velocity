//! Session persistence: which windows and tabs were open.
//!
//! The session is stored as one JSON document per kind:
//! * `current` - continuously updated while the browser runs,
//! * `previous` - the session of the last run, rotated in at start-up so it
//!   can be restored on request even when the start-up mode is "new tab".
//!
//! Only URLs and tab metadata are stored. WebView2 has no API to serialize a
//! tab's back/forward list, so that part of a tab cannot survive a restart.

use rusqlite::{params, Connection, OptionalExtension};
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
        self.tab_count() == 0
    }
}

/// Snapshot of a window's tab strip for the session file.
pub fn snapshot_window(strip: &TabStrip, placement: Option<WindowPlacement>) -> SessionWindow {
    let mut tabs = Vec::new();
    let mut active = None;
    let mut fallback = None;
    for tab in strip.tabs() {
        if !is_restorable(&tab.url) && !tab.pinned {
            continue;
        }
        if strip.active_id() == Some(tab.id) {
            active = Some(tabs.len());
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
            zoom: tab.zoom,
            last_active_ms: tab.last_active_ms,
        });
    }
    let active = active.or_else(|| {
        let saved_indices: std::collections::HashMap<_, _> = strip
            .tabs()
            .iter()
            .filter(|tab| is_restorable(&tab.url) || tab.pinned)
            .enumerate()
            .map(|(index, tab)| (tab.id, index))
            .collect();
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
    matches!(
        scheme.to_ascii_lowercase().as_str(),
        "http" | "https" | "velocity" | "file" | "chrome-extension"
    )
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
    mut favicon_for_url: impl FnMut(&str) -> Option<String>,
) -> Option<super::TabId> {
    let mut active_id = None;
    strip.tabs.reserve(window.tabs.len());
    // Pinned tabs first, preserving relative order (older files or manual
    // edits might not have them in front).
    let saved = window.tabs.iter().enumerate();
    let ordered = saved
        .clone()
        .filter(|(_, tab)| tab.pinned)
        .chain(saved.filter(|(_, tab)| !tab.pinned));
    for (index, saved) in ordered {
        if !safe_session_url(&saved.url) {
            continue;
        }
        let id = strip.allocate_id();
        let mut tab = Tab::new(id, saved.url.clone());
        tab.favicon = favicon_for_url(&saved.url);
        if !saved.title.is_empty() {
            tab.title = saved.title.clone();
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
        tab.context = if saved.context.is_empty() {
            DEFAULT_CONTEXT.to_string()
        } else {
            saved.context.clone()
        };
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
         ON CONFLICT(kind) DO UPDATE SET data = excluded.data, updated_at = excluded.updated_at",
    )?
    .execute(params![kind, data, now_ms()])?;
    Ok(())
}

/// Loads a session. A corrupt or incompatible document is treated as absent.
pub fn load(conn: &Connection, kind: &str) -> storage::Result<Option<Session>> {
    let data: Option<String> = conn
        .prepare_cached("SELECT data FROM sessions WHERE kind = ?1")?
        .query_row([kind], |row| row.get(0))
        .optional()?;
    Ok(data
        .and_then(|data| serde_json::from_str::<Session>(&data).ok())
        .filter(|session| session.version == SESSION_VERSION))
}

pub fn delete(conn: &Connection, kind: &str) -> storage::Result<()> {
    conn.execute("DELETE FROM sessions WHERE kind = ?1", [kind])?;
    Ok(())
}

/// Start-up rotation: the last run's `current` session becomes `previous`.
/// Returns that session (if any) so the caller can decide what to restore.
pub fn rotate_at_startup(conn: &Connection) -> storage::Result<Option<Session>> {
    conn.execute_batch("SAVEPOINT session_rotate")?;
    let outcome = (|| -> storage::Result<Option<Session>> {
        let last = load(conn, "current")?;
        if let Some(session) = &last {
            if !session.is_empty() {
                save(conn, "previous", session)?;
            }
        }
        delete(conn, "current")?;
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
    let last = load(conn, "current")?;
    if !recovering {
        if let Some(session) = last.as_ref().filter(|session| !session.is_empty()) {
            save(conn, "previous", session)?;
        }
    }
    Ok(last)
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
    conn.execute("DELETE FROM closed_tabs", [])?;
    let mut stmt =
        conn.prepare_cached("INSERT INTO closed_tabs (data, closed_at) VALUES (?1, ?2)")?;
    // Oldest first so ids ascend with recency.
    for tab in newest_first.iter().take(CLOSED_TABS_LIMIT).rev() {
        let data =
            serde_json::to_string(tab).map_err(|e| storage::Error::Invalid(e.to_string()))?;
        stmt.execute(params![data, tab.closed_at_ms])?;
    }
    Ok(())
}

/// Loads remembered closed tabs, oldest first (push them in order).
pub fn load_closed_tabs(conn: &Connection) -> storage::Result<Vec<ClosedTab>> {
    let mut stmt = conn.prepare_cached("SELECT data FROM closed_tabs ORDER BY id DESC LIMIT ?1")?;
    let rows = stmt.query_map([CLOSED_TABS_LIMIT as i64], |row| row.get::<_, String>(0))?;
    let mut tabs = Vec::new();
    for row in rows {
        if let Ok(tab) = serde_json::from_str::<ClosedTab>(&row?) {
            tabs.push(tab);
        }
    }
    tabs.reverse();
    Ok(tabs)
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
            (url == "https://restored.example/").then(|| "cached icon".to_string())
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
        // Fail after the current snapshot was written and the old rows
        // deleted, and after one replacement row has already been inserted.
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
}
