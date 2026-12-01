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

/// Whether an address is one of the web's (http or https).
fn is_web_address(url: &str) -> bool {
    let lower = url.trim_start().to_ascii_lowercase();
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

/// Reads the open tabs of `source` from its session file.
pub(crate) fn read_tabs(source: &Source) -> Result<TabSet, ImportError> {
    let Some(file) = &source.session else {
        return Err(ImportError::Missing(Part::Tabs));
    };
    let packed =
        files::read_limited(file, mozlz4::MAX_INPUT).map_err(|err| err.for_part(Part::Tabs))?;
    let json = mozlz4::decompress(&packed).map_err(|err| {
        tracing::debug!(?err, "a session file did not unpack");
        ImportError::Malformed(Part::Tabs)
    })?;
    firefox_tabs(&json).map_err(|_| ImportError::Malformed(Part::Tabs))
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
}
