//! Bookmarks and history of the Chromium family.
//!
//! * `Bookmarks` is a JSON file: a few root folders (`bookmark_bar`,
//!   `other`, `synced`) of nodes that are either `url` or `folder`. Chrome
//!   keeps the bookmarks of a signed-in account that does not sync in a
//!   second file of the same format, `AccountBookmarks`; Opera adds roots of
//!   its own (Speed Dial, unsorted bookmarks) under `custom_root`.
//! * `History` is an SQLite database; the table `urls` has one row per
//!   address with its totals. Times are microseconds since 1601.

use std::{io, path::Path};

use rusqlite::Connection;
use serde_json::{Map, Value};

use super::{
    files::{self, SnapshotError},
    folder_name,
    pages::chromium_time_to_unix_ms,
    require_table, BookmarkSet, HistorySet, ImportError, Item, KnownFolder, Language, Part, Tally,
    Unusable, HISTORY_LIMIT, MAX_BOOKMARK_DEPTH, SOURCE_ROOT_DEPTH,
};
use crate::history::ImportedPage;

/// The largest bookmark file read.
const MAX_BOOKMARKS_BYTES: u64 = 32 * 1024 * 1024;
/// The file beside `Bookmarks` that holds the bookmarks of the account.
pub(crate) const ACCOUNT_FILE: &str = "AccountBookmarks";
/// Most roots of a browser's own making that are taken.
const MAX_CUSTOM_ROOTS: usize = 16;

/// Reads the bookmark file of a profile (and the account's, if there is
/// one beside it).
pub(crate) fn read_bookmarks(file: &Path, language: Language) -> Result<BookmarkSet, ImportError> {
    let account_file = file.with_file_name(ACCOUNT_FILE);
    let mut own_not_found = false;
    let own = match files::read_limited(file, MAX_BOOKMARKS_BYTES) {
        // A profile can have the account's bookmarks and none of its own
        // usable - whether the file is missing, or present but too
        // damaged to parse (a crash mid-write truncates it, among other
        // ways); either way the account's file, if any, is still tried
        // below before giving up.
        Ok(bytes) => roots_of(&bytes),
        Err(SnapshotError::Unreadable(io::ErrorKind::NotFound)) => {
            own_not_found = true;
            None
        }
        Err(err) => return Err(err.for_part(Part::Bookmarks)),
    };
    // The account's file is an addition: read directly via `read_limited` so
    // `stays_on_this_computer` runs before any symlink/metadata probe.
    let account_bytes = files::read_limited(&account_file, MAX_BOOKMARKS_BYTES).ok();
    if own_not_found && account_bytes.is_none() {
        return Err(ImportError::Unreadable(
            Part::Bookmarks,
            io::ErrorKind::NotFound,
        ));
    }
    let account = account_bytes.and_then(|bytes| roots_of(&bytes));
    if own.is_none() && account.is_none() {
        return Err(ImportError::Malformed(Part::Bookmarks));
    }

    let mut tally = Tally::default();
    let mut bar = Vec::new();
    let mut other = Vec::new();
    let mut mobile = Vec::new();
    let mut custom: Vec<(String, Vec<Item>)> = Vec::new();
    for roots in [own, account].into_iter().flatten() {
        for (key, into) in [
            ("bookmark_bar", &mut bar),
            ("other", &mut other),
            ("synced", &mut mobile),
        ] {
            if let Some(children) = children_of(roots.get(key)) {
                into.extend(read_nodes(children, SOURCE_ROOT_DEPTH + 1, &mut tally));
            }
        }
        let Some(own_roots) = roots.get("custom_root").and_then(Value::as_object) else {
            continue;
        };
        for (key, root) in own_roots.iter().take(MAX_CUSTOM_ROOTS) {
            // What the user threw away stays thrown away.
            if key == "trash" {
                continue;
            }
            let Some(children) = children_of(Some(root)) else {
                continue;
            };
            let items = read_nodes(children, SOURCE_ROOT_DEPTH + 1, &mut tally);
            if items.is_empty() {
                continue;
            }
            let name = root.get("name").and_then(Value::as_str).unwrap_or("");
            let title = folder_name(if name.trim().is_empty() { key } else { name });
            match custom.iter_mut().find(|(known, _)| *known == title) {
                Some((_, known)) => known.extend(items),
                None => custom.push((title, items)),
            }
        }
    }
    let mut roots = Vec::new();
    for (known, children) in [(KnownFolder::Other, other), (KnownFolder::Mobile, mobile)] {
        if !children.is_empty() {
            roots.push(Item::Folder {
                title: known.name(language).to_string(),
                children,
            });
        }
    }
    for (title, children) in custom {
        roots.push(Item::Folder { title, children });
    }
    Ok(tally.finish(bar, roots))
}

/// The root folders of a bookmark file, if it is one.
fn roots_of(bytes: &[u8]) -> Option<Map<String, Value>> {
    let mut document: Value = serde_json::from_slice(bytes).ok()?;
    match document.get_mut("roots").map(Value::take) {
        Some(Value::Object(roots)) => Some(roots),
        _ => None,
    }
}

/// What is in a folder node, if it has anything.
fn children_of(node: Option<&Value>) -> Option<&[Value]> {
    node?
        .get("children")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .filter(|children| !children.is_empty())
}

/// The nodes of one folder, which is at `depth` of Velocity's tree.
fn read_nodes(nodes: &[Value], depth: usize, tally: &mut Tally) -> Vec<Item> {
    let mut items = Vec::new();
    for node in nodes {
        if tally.truncated {
            break;
        }
        let name = node.get("name").and_then(Value::as_str).unwrap_or("");
        match node.get("type").and_then(Value::as_str) {
            Some("url") => {
                let url = node.get("url").and_then(Value::as_str).unwrap_or("");
                if let Some(item) = tally.link(name, url) {
                    items.push(item);
                }
            }
            Some("folder") => {
                let children = children_of(Some(node)).unwrap_or_default();
                if depth >= MAX_BOOKMARK_DEPTH {
                    // Deeper than the tree goes: what is in there is left.
                    tally.skipped += count_links(children);
                    continue;
                }
                if children.is_empty() {
                    continue;
                }
                if !tally.folder() {
                    break;
                }
                let children = read_nodes(children, depth + 1, tally);
                // A folder without a single usable bookmark is not worth
                // a folder.
                if !children.is_empty() {
                    items.push(Item::Folder {
                        title: folder_name(name),
                        children,
                    });
                }
            }
            _ => {}
        }
    }
    items
}

/// How many bookmarks a subtree holds.
fn count_links(nodes: &[Value]) -> usize {
    let mut count = 0;
    let mut pending: Vec<&Value> = nodes.iter().collect();
    while let Some(node) = pending.pop() {
        match node.get("type").and_then(Value::as_str) {
            Some("url") => count += 1,
            Some("folder") => pending.extend(children_of(Some(node)).unwrap_or_default()),
            _ => {}
        }
    }
    count
}

/// Reads the most recently visited addresses of a history database.
pub(crate) fn read_history(conn: &Connection) -> Result<HistorySet, Unusable> {
    require_table(conn, "urls")?;
    let mut set = HistorySet::default();
    // One more than is taken, to know whether there was more.
    let mut statement = conn.prepare(
        "SELECT url, title, visit_count, typed_count, last_visit_time
         FROM urls
         WHERE hidden = 0 AND last_visit_time > 0
         ORDER BY last_visit_time DESC
         LIMIT ?1",
    )?;
    let mut rows = statement.query([HISTORY_LIMIT as i64 + 1])?;
    while let Some(row) = rows.next()? {
        if set.pages.len() >= HISTORY_LIMIT {
            set.truncated = true;
            break;
        }
        // A column of the wrong kind in one row is that row's problem.
        let (Ok(url), Ok(time)) = (row.get::<_, String>(0), row.get::<_, i64>(4)) else {
            set.skipped += 1;
            continue;
        };
        set.pages.push(ImportedPage {
            url,
            title: row.get::<_, String>(1).unwrap_or_default(),
            visit_count: row.get::<_, i64>(2).unwrap_or(1).max(0),
            typed_count: row.get::<_, i64>(3).unwrap_or(0).max(0),
            last_visit: chromium_time_to_unix_ms(time),
        });
    }
    Ok(set)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn read_bookmarks_falls_back_to_account_file_and_reports_not_found_when_both_absent() {
        let dir = tempfile::tempdir().unwrap();
        let bookmarks = dir.path().join("Bookmarks");
        let account = dir.path().join(ACCOUNT_FILE);

        assert!(matches!(
            read_bookmarks(&bookmarks, Language::English),
            Err(ImportError::Unreadable(
                Part::Bookmarks,
                io::ErrorKind::NotFound
            ))
        ));

        fs::write(
            &account,
            br#"{"roots":{"bookmark_bar":{"children":[{"type":"url","name":"Acct","url":"https://acct.example/"}]}}}"#,
        )
        .unwrap();
        let from_missing = read_bookmarks(&bookmarks, Language::English).unwrap();
        assert_eq!(from_missing.bar.len(), 1);

        // Corrupt primary Bookmarks still falls back to valid AccountBookmarks.
        fs::write(&bookmarks, b"{truncated").unwrap();
        let from_corrupt = read_bookmarks(&bookmarks, Language::English).unwrap();
        assert_eq!(from_corrupt.bar.len(), 1);
    }

    #[test]
    fn read_history_skips_rows_with_wrong_column_types_or_invalid_utf8() {
        let conn = Connection::open_in_memory().unwrap();
        conn.execute_batch(
            "CREATE TABLE urls (url BLOB, title TEXT, visit_count INT, typed_count INT, last_visit_time INT, hidden INT NOT NULL DEFAULT 0);
             INSERT INTO urls VALUES (X'FFFE', 'bad', 1, 0, 13348540800000000, 0);
             INSERT INTO urls VALUES ('https://ok.example/', 'OK', -3, -1, 13348540800000000, 0);",
        )
        .unwrap();
        let set = read_history(&conn).unwrap();
        assert_eq!(set.skipped, 1);
        assert_eq!(set.pages.len(), 1);
        assert_eq!(set.pages[0].url, "https://ok.example/");
        assert_eq!(set.pages[0].visit_count, 0);
        assert_eq!(set.pages[0].typed_count, 0);
    }
}
