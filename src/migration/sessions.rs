//! The tabs of Firefox's last session: the open tabs at the moment Firefox
//! last saved them, from `sessionstore-backups/recovery.jsonlz4`.
//!
//! Only what is open is taken: the tabs of each window, each at the entry it
//! was showing. Private windows are not saved by Firefox, and a tab of a
//! container (its own cookies and logins) is left out, as the cookies of
//! containers are. The tabs are not opened: they go into a bookmarks folder
//! of their own, which the user can open from there when they want them.

use serde::Deserialize;

use super::{files, mozlz4, Item, Part, Source, Tally};
use crate::migration::ImportError;

/// A session that is not JSON of the shape Firefox writes.
#[derive(Debug)]
pub(crate) struct Malformed;

#[derive(Deserialize)]
struct Session {
    #[serde(default)]
    windows: Vec<Window>,
}

#[derive(Deserialize)]
struct Window {
    #[serde(default, rename = "isPrivate")]
    is_private: bool,
    #[serde(default)]
    tabs: Vec<Tab>,
}

#[derive(Deserialize)]
struct Tab {
    #[serde(default)]
    entries: Vec<Entry>,
    /// Which of the entries the tab shows, counting from one; 0 when the
    /// session does not say, which means the last one.
    #[serde(default)]
    index: usize,
    /// The container the tab belongs to; 0 for an ordinary tab.
    #[serde(default, rename = "userContextId")]
    container: u64,
}

#[derive(Deserialize)]
struct Entry {
    #[serde(default)]
    url: String,
    #[serde(default)]
    title: Option<String>,
}

/// The open tabs of a session, as bookmarks ready to be written, and what
/// was left out.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct TabSet {
    pub items: Vec<Item>,
    pub skipped: usize,
    pub truncated: bool,
}

/// Whether an address is one of the web's (http or https) without control characters.
fn is_web_address(url: &str) -> bool {
    let trimmed = url.trim_start();
    if trimmed.chars().any(char::is_control) {
        return false;
    }
    let lower = trimmed.to_ascii_lowercase();
    lower.starts_with("http://") || lower.starts_with("https://")
}

/// The entry a tab is showing, if it has any.
fn current(tab: &Tab) -> Option<&Entry> {
    let last = tab.entries.len().checked_sub(1)?;
    let index = match tab.index {
        0 => last,
        shown => (shown - 1).min(last),
    };
    tab.entries.get(index)
}

/// Reads the open tabs out of the JSON of a session (already unpacked).
pub(crate) fn firefox_tabs(json: &[u8]) -> Result<TabSet, Malformed> {
    let session: Session = serde_json::from_slice(json).map_err(|_| Malformed)?;
    let mut tally = Tally::default();
    let mut items = Vec::new();
    for window in session.windows {
        if window.is_private {
            tally.skipped += window.tabs.len();
            continue;
        }
        for tab in window.tabs {
            if tab.container != 0 {
                tally.skipped += 1;
                continue;
            }
            let Some(entry) = current(&tab) else {
                tally.skipped += 1;
                continue;
            };
            // Only the web itself: a local file or one of Velocity's own
            // pages in a session is not a page the user chose to keep.
            if !is_web_address(&entry.url) {
                tally.skipped += 1;
                continue;
            }
            let title = entry.title.as_deref().unwrap_or_default();
            if let Some(item) = tally.link(title, &entry.url) {
                items.push(item);
            }
        }
    }
    Ok(TabSet {
        items,
        skipped: tally.skipped,
        truncated: tally.truncated,
    })
}

/// Decodes Chromium's binary session stream (`SNSS`, version 1 or 3), taking
/// currently open tabs of normal browser windows and leaving closed windows,
/// closed tabs, popups and internal browser pages out.
pub(crate) fn chromium_tabs(bytes: &[u8]) -> Result<TabSet, Malformed> {
    use std::collections::{BTreeMap, HashMap, HashSet};

    const SNSS_MAGIC: &[u8; 4] = b"SNSS";
    const CMD_SET_TAB_WINDOW: u8 = 0;
    const CMD_SET_TAB_INDEX: u8 = 2;
    const CMD_UPDATE_NAV: u8 = 6;
    const CMD_SELECTED_NAV: u8 = 7;
    const CMD_SET_WINDOW_TYPE: u8 = 9;
    const CMD_TAB_CLOSED: u8 = 16;
    const CMD_WINDOW_CLOSED: u8 = 17;
    const WINDOW_TYPE_NORMAL: i32 = 0;
    const MAX_SNSS_TABS: usize = 50_000;
    const MAX_SNSS_WINDOWS: usize = 4_096;

    #[derive(Default)]
    struct TabState {
        first_seen: usize,
        window_id: Option<i32>,
        index: i32,
        navs: BTreeMap<i32, (String, String)>,
        selected: Option<i32>,
    }

    fn i32_le(bytes: &[u8], at: usize) -> Option<i32> {
        let slice = bytes.get(at..at + 4)?;
        Some(i32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    fn parse_nav_pickle(body: &[u8]) -> Option<(i32, i32, String, String)> {
        let payload_len = u32::from_le_bytes(*body.get(..4)?.first_chunk::<4>()?) as usize;
        let p = body.get(4..4usize.checked_add(payload_len)?)?;
        let mut off = 0usize;
        let read_i32 = |p: &[u8], off: &mut usize| -> Option<i32> {
            let v = i32_le(p, *off)?;
            *off += 4;
            Some(v)
        };
        let tab_id = read_i32(p, &mut off)?;
        let nav_index = read_i32(p, &mut off)?;
        let url_len = usize::try_from(read_i32(p, &mut off)?).ok()?;
        let url_end = off.checked_add(url_len)?;
        let url = std::str::from_utf8(p.get(off..url_end)?).ok()?.to_string();
        let aligned_url = url_len.checked_add(3)? & !3;
        off = off.checked_add(aligned_url)?;

        let title_units = usize::try_from(read_i32(p, &mut off)?).ok()?;
        let title_bytes = title_units.checked_mul(2)?;
        let title_end = off.checked_add(title_bytes)?;
        let raw_title = p.get(off..title_end)?;
        let (pairs, _) = raw_title.as_chunks::<2>();
        let units: Vec<u16> = pairs.iter().map(|c| u16::from_le_bytes(*c)).collect();
        let title = String::from_utf16_lossy(&units);
        Some((tab_id, nav_index, url, title))
    }

    let header = bytes.get(..8).ok_or(Malformed)?;
    if &header[..4] != SNSS_MAGIC {
        return Err(Malformed);
    }
    let version = i32::from_le_bytes([header[4], header[5], header[6], header[7]]);
    if !matches!(version, 1 | 3) {
        return Err(Malformed);
    }

    let mut windows_order: HashMap<i32, usize> = HashMap::new();
    let mut window_types: HashMap<i32, i32> = HashMap::new();
    let mut closed_windows: HashSet<i32> = HashSet::new();
    let mut tabs: HashMap<i32, TabState> = HashMap::new();
    let mut closed_tabs: HashSet<i32> = HashSet::new();
    let mut seen_seq = 0usize;

    let mut ensure_window = |wid: i32| -> bool {
        if !windows_order.contains_key(&wid) && windows_order.len() >= MAX_SNSS_WINDOWS {
            return false;
        }
        let len = windows_order.len();
        windows_order.entry(wid).or_insert(len);
        true
    };
    fn ensure_tab<'a>(
        tabs: &'a mut HashMap<i32, TabState>,
        seen_seq: &mut usize,
        tid: i32,
    ) -> Option<&'a mut TabState> {
        if !tabs.contains_key(&tid) && tabs.len() >= MAX_SNSS_TABS {
            return None;
        }
        Some(tabs.entry(tid).or_insert_with(|| {
            let seq = *seen_seq;
            *seen_seq += 1;
            TabState {
                first_seen: seq,
                ..TabState::default()
            }
        }))
    }

    let mut off = 8usize;
    let mut records = 0usize;
    while off + 2 <= bytes.len() {
        let size = u16::from_le_bytes([bytes[off], bytes[off + 1]]) as usize;
        off += 2;
        if size == 0 {
            break;
        }
        let Some(end) = off.checked_add(size) else {
            return Err(Malformed);
        };
        let Some(record) = bytes.get(off..end) else {
            if records == 0 {
                return Err(Malformed);
            }
            break;
        };
        off = end;
        records += 1;

        let cmd = record[0];
        let body = &record[1..];
        match cmd {
            CMD_SET_TAB_WINDOW => {
                if let (Some(wid), Some(tid)) = (i32_le(body, 0), i32_le(body, 4)) {
                    let _ = ensure_window(wid);
                    closed_tabs.remove(&tid);
                    if let Some(entry) = ensure_tab(&mut tabs, &mut seen_seq, tid) {
                        entry.window_id = Some(wid);
                    }
                }
            }
            CMD_SET_TAB_INDEX => {
                if let (Some(tid), Some(index)) = (i32_le(body, 0), i32_le(body, 4)) {
                    if let Some(entry) = ensure_tab(&mut tabs, &mut seen_seq, tid) {
                        entry.index = index;
                    }
                }
            }
            CMD_UPDATE_NAV => {
                if let Some((tid, nav_index, url, title)) = parse_nav_pickle(body) {
                    if let Some(entry) = ensure_tab(&mut tabs, &mut seen_seq, tid) {
                        entry.navs.insert(nav_index, (url, title));
                    }
                }
            }
            CMD_SELECTED_NAV => {
                if let (Some(tid), Some(selected)) = (i32_le(body, 0), i32_le(body, 4)) {
                    if let Some(entry) = ensure_tab(&mut tabs, &mut seen_seq, tid) {
                        entry.selected = Some(selected);
                    }
                }
            }
            CMD_SET_WINDOW_TYPE => {
                if let (Some(wid), Some(wtype)) = (i32_le(body, 0), i32_le(body, 4)) {
                    closed_windows.remove(&wid);
                    if ensure_window(wid) {
                        window_types.insert(wid, wtype);
                    }
                }
            }
            CMD_TAB_CLOSED => {
                if let Some(tid) = i32_le(body, 0) {
                    if closed_tabs.len() < MAX_SNSS_TABS || closed_tabs.contains(&tid) {
                        closed_tabs.insert(tid);
                    }
                }
            }
            CMD_WINDOW_CLOSED => {
                if let Some(wid) = i32_le(body, 0) {
                    if closed_windows.len() < MAX_SNSS_WINDOWS || closed_windows.contains(&wid) {
                        closed_windows.insert(wid);
                    }
                }
            }
            _ => {}
        }
    }

    let mut ordered: Vec<(usize, i32, usize, TabState)> = tabs
        .into_iter()
        .filter_map(|(tid, state)| {
            if closed_tabs.contains(&tid) {
                return None;
            }
            let wid = state.window_id?;
            if closed_windows.contains(&wid) {
                return None;
            }
            let win_order = *windows_order.get(&wid)?;
            Some((win_order, state.index, state.first_seen, state))
        })
        .collect();
    ordered.sort_by_key(|(win_order, index, first_seen, _)| (*win_order, *index, *first_seen));

    let mut tally = Tally::default();
    let mut items = Vec::new();
    for (win_order, _, _, state) in ordered {
        let wid = state.window_id.expect("filtered above");
        let wtype = window_types
            .get(&wid)
            .copied()
            .unwrap_or(WINDOW_TYPE_NORMAL);
        let _ = win_order;
        if wtype != WINDOW_TYPE_NORMAL {
            tally.skipped += 1;
            continue;
        }
        let chosen = state
            .selected
            .and_then(|idx| state.navs.get(&idx))
            .or_else(|| state.navs.values().next_back());
        let Some((url, title)) = chosen else {
            tally.skipped += 1;
            continue;
        };
        if !is_web_address(url) {
            tally.skipped += 1;
            continue;
        }
        if let Some(item) = tally.link(title, url) {
            items.push(item);
        }
    }
    Ok(TabSet {
        items,
        skipped: tally.skipped,
        truncated: tally.truncated,
    })
}

/// Reads the open tabs of `source` from its session file.
pub(crate) fn read_tabs(source: &Source) -> Result<TabSet, ImportError> {
    let Some(file) = &source.session else {
        return Err(ImportError::Missing(Part::Tabs));
    };
    let bytes =
        files::read_limited(file, mozlz4::MAX_INPUT).map_err(|err| err.for_part(Part::Tabs))?;
    match source.family {
        super::Family::Firefox => {
            let json = mozlz4::decompress(&bytes).map_err(|err| {
                tracing::debug!(?err, "a session file did not unpack");
                ImportError::Malformed(Part::Tabs)
            })?;
            firefox_tabs(&json).map_err(|_| ImportError::Malformed(Part::Tabs))
        }
        super::Family::Chromium => {
            chromium_tabs(&bytes).map_err(|_| ImportError::Malformed(Part::Tabs))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tabs_of(json: &str) -> TabSet {
        firefox_tabs(json.as_bytes()).unwrap()
    }

    fn link_urls(set: &TabSet) -> Vec<String> {
        set.items
            .iter()
            .filter_map(|item| match item {
                Item::Link { url, .. } => Some(url.clone()),
                Item::Folder { .. } => None,
            })
            .collect()
    }

    #[test]
    fn each_tab_is_taken_at_the_entry_it_shows() {
        let set = tabs_of(
            r#"{"windows":[{"tabs":[
                {"index":2,"entries":[
                    {"url":"https://a.example/","title":"A"},
                    {"url":"https://a.example/second","title":"A two"}]},
                {"index":1,"entries":[{"url":"https://b.example/","title":"B"}]}
            ]}]}"#,
        );
        assert_eq!(
            link_urls(&set),
            ["https://a.example/second", "https://b.example/"]
        );
        assert_eq!(set.skipped, 0);
    }

    #[test]
    fn a_missing_index_means_the_last_entry() {
        let set = tabs_of(
            r#"{"windows":[{"tabs":[
                {"entries":[{"url":"https://a.example/"},{"url":"https://a.example/last"}]}
            ]}]}"#,
        );
        assert_eq!(link_urls(&set), ["https://a.example/last"]);
    }

    #[test]
    fn an_index_past_the_entries_is_the_last_one() {
        let set = tabs_of(
            r#"{"windows":[{"tabs":[
                {"index":9,"entries":[{"url":"https://a.example/"}]}
            ]}]}"#,
        );
        assert_eq!(link_urls(&set), ["https://a.example/"]);
    }

    #[test]
    fn private_windows_and_containers_are_left_out() {
        let set = tabs_of(
            r#"{"windows":[
                {"isPrivate":true,"tabs":[{"index":1,"entries":[{"url":"https://secret.example/"}]}]},
                {"tabs":[
                    {"index":1,"userContextId":2,"entries":[{"url":"https://work.example/"}]},
                    {"index":1,"entries":[{"url":"https://home.example/"}]}
                ]}
            ]}"#,
        );
        assert_eq!(link_urls(&set), ["https://home.example/"]);
        assert_eq!(set.skipped, 2);
    }

    #[test]
    fn only_web_addresses_are_taken() {
        let set = tabs_of(
            r#"{"windows":[{"tabs":[
                {"index":1,"entries":[{"url":"about:home"}]},
                {"index":1,"entries":[{"url":"javascript:alert(1)"}]},
                {"index":1,"entries":[{"url":"file:///C:/secret.txt"}]},
                {"index":1,"entries":[{"url":"https://ok.example/"}]}
            ]}]}"#,
        );
        assert_eq!(link_urls(&set), ["https://ok.example/"]);
        assert_eq!(set.skipped, 3);
    }

    #[test]
    fn a_tab_without_entries_is_skipped_and_a_missing_title_is_the_address() {
        let set = tabs_of(
            r#"{"windows":[{"tabs":[
                {"index":1,"entries":[]},
                {"index":1,"entries":[{"url":"https://t.example/path","title":null}]}
            ]}]}"#,
        );
        assert_eq!(set.skipped, 1);
        match &set.items[..] {
            [Item::Link { title, url }] => {
                assert_eq!(title, "https://t.example/path");
                assert_eq!(url, "https://t.example/path");
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn a_session_without_windows_is_empty_and_other_fields_are_ignored() {
        let set = tabs_of(r#"{"version":["sessionrestore",1],"_closedWindows":[]}"#);
        assert_eq!(set, TabSet::default());
    }

    #[test]
    fn json_of_another_shape_is_refused() {
        assert!(firefox_tabs(b"not json").is_err());
        assert!(firefox_tabs(br#"{"windows":"nope"}"#).is_err());
    }

    #[test]
    fn chromium_snss_takes_open_tabs_in_order_at_selected_entry() {
        use crate::migration::testkit::{snss_command, snss_nav_command};
        let mut bytes = b"SNSS".to_vec();
        bytes.extend_from_slice(&3i32.to_le_bytes());
        // Window 1 normal, Window 2 devtools (wtype = 3)
        bytes.extend_from_slice(&snss_command(
            9,
            &[1i32.to_le_bytes(), 0i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_command(
            9,
            &[2i32.to_le_bytes(), 3i32.to_le_bytes()].concat(),
        ));
        // Tab 10 at index 1 in window 1, two nav entries with index 1 selected
        bytes.extend_from_slice(&snss_command(
            0,
            &[1i32.to_le_bytes(), 10i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_command(
            2,
            &[10i32.to_le_bytes(), 1i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_nav_command(10, 0, "https://first.example/", "First"));
        bytes.extend_from_slice(&snss_nav_command(
            10,
            1,
            "https://second.example/",
            "Second — Вкладка",
        ));
        bytes.extend_from_slice(&snss_command(
            7,
            &[10i32.to_le_bytes(), 1i32.to_le_bytes()].concat(),
        ));
        // Tab 11 at index 0 in window 1, no title -> URL
        bytes.extend_from_slice(&snss_command(
            0,
            &[1i32.to_le_bytes(), 11i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_command(
            2,
            &[11i32.to_le_bytes(), 0i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_nav_command(11, 0, "https://zero.example/", ""));
        // Tab 12 in window 1 is closed (ignored, not counted skipped)
        bytes.extend_from_slice(&snss_command(
            0,
            &[1i32.to_le_bytes(), 12i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_nav_command(
            12,
            0,
            "https://closed.example/",
            "Closed",
        ));
        bytes.extend_from_slice(&snss_command(16, &12i32.to_le_bytes()));
        // Tab 13 in window 1 is internal URL (skipped)
        bytes.extend_from_slice(&snss_command(
            0,
            &[1i32.to_le_bytes(), 13i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_command(
            2,
            &[13i32.to_le_bytes(), 2i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_nav_command(13, 0, "edge://settings/", "Settings"));
        // Tab 14 in devtools window 2 (skipped)
        bytes.extend_from_slice(&snss_command(
            0,
            &[2i32.to_le_bytes(), 14i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_nav_command(
            14,
            0,
            "https://inspected.example/",
            "DevTools",
        ));

        let set = chromium_tabs(&bytes).unwrap();
        assert_eq!(set.skipped, 2);
        match &set.items[..] {
            [Item::Link { title: t0, url: u0 }, Item::Link { title: t1, url: u1 }] => {
                assert_eq!(u0, "https://zero.example/");
                assert_eq!(t0, "https://zero.example/");
                assert_eq!(u1, "https://second.example/");
                assert_eq!(t1, "Second — Вкладка");
            }
            other => panic!("unexpected items: {other:?}"),
        }
    }

    #[test]
    fn chromium_snss_ignores_closed_windows_and_validates_headers() {
        use crate::migration::testkit::{snss_command, snss_nav_command};
        assert!(chromium_tabs(b"").is_err());
        assert!(chromium_tabs(b"BAD!\x03\0\0\0").is_err());
        assert!(chromium_tabs(b"SNSS\x09\0\0\0").is_err());
        // Truncated first record is malformed; empty valid SNSS v1 is empty TabSet.
        assert!(chromium_tabs(b"SNSS\x03\0\0\0\x10\0").is_err());
        assert_eq!(chromium_tabs(b"SNSS\x01\0\0\0").unwrap(), TabSet::default());

        let mut bytes = b"SNSS".to_vec();
        bytes.extend_from_slice(&1i32.to_le_bytes());
        bytes.extend_from_slice(&snss_command(
            9,
            &[5i32.to_le_bytes(), 0i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_command(
            0,
            &[5i32.to_le_bytes(), 1i32.to_le_bytes()].concat(),
        ));
        bytes.extend_from_slice(&snss_nav_command(1, 0, "https://gone.example/", "Gone"));
        bytes.extend_from_slice(&snss_command(17, &5i32.to_le_bytes()));
        let set = chromium_tabs(&bytes).unwrap();
        assert_eq!(set, TabSet::default());
    }

    #[test]
    fn chromium_snss_ignores_truncated_nav_pickle_and_negative_lengths() {
        use crate::migration::testkit::snss_command;
        let mut bytes = b"SNSS".to_vec();
        bytes.extend_from_slice(&3i32.to_le_bytes());
        // CMD_UPDATE_NAV (6) with negative url_len (-1).
        let mut body = Vec::new();
        body.extend_from_slice(&12u32.to_le_bytes()); // payload_len
        body.extend_from_slice(&1i32.to_le_bytes()); // tab_id
        body.extend_from_slice(&0i32.to_le_bytes()); // nav_index
        body.extend_from_slice(&(-1i32).to_le_bytes()); // invalid url_len
        bytes.extend_from_slice(&snss_command(6, &body));
        let set = chromium_tabs(&bytes).unwrap();
        assert_eq!(set, TabSet::default());
    }

    #[test]
    fn session_urls_with_control_characters_are_skipped() {
        let set = tabs_of(
            "{\"windows\":[{\"tabs\":[\
                {\"index\":1,\"entries\":[{\"url\":\"https://evil.example/\\r\\nInjected\"}]},\
                {\"index\":1,\"entries\":[{\"url\":\"https://ok.example/\"}]}\
            ]}]}",
        );
        assert_eq!(link_urls(&set), ["https://ok.example/"]);
        assert_eq!(set.skipped, 1);
    }
}
