//! Bookmarks and history of Firefox.
//!
//! Both live in `places.sqlite`:
//!
//! * `moz_places` has one row per address with its totals; times are
//!   microseconds since 1970;
//! * `moz_bookmarks` is the bookmark tree: a row is a bookmark (type 1,
//!   pointing at a place), a folder (type 2) or a separator (type 3), and
//!   knows its parent and its position. The roots are known by their
//!   `guid`. Tags are folders under a root of their own, which is not read.

use std::collections::{HashMap, HashSet};

use rusqlite::Connection;

use super::{
    folder_name, pages::firefox_time_to_unix_ms, require_table, BookmarkSet, HistorySet, Item,
    KnownFolder, Language, Tally, Unusable, HISTORY_LIMIT, MAX_BOOKMARK_DEPTH, MAX_BOOKMARK_ITEMS,
    SOURCE_ROOT_DEPTH,
};
use crate::history::ImportedPage;

/// The bookmarks toolbar.
const TOOLBAR: &str = "toolbar_____";
/// The other roots by their fixed identifiers, in the order they are shown.
const ROOTS: [(&str, KnownFolder); 3] = [
    ("menu________", KnownFolder::Menu),
    ("unfiled_____", KnownFolder::Other),
    ("mobile______", KnownFolder::Mobile),
];

const TYPE_BOOKMARK: i64 = 1;
const TYPE_FOLDER: i64 = 2;

struct Row {
    id: i64,
    kind: i64,
    title: String,
    url: Option<String>,
}

/// Reads the bookmark tree.
pub(crate) fn read_bookmarks(
    conn: &Connection,
    language: Language,
) -> Result<BookmarkSet, Unusable> {
    require_table(conn, "moz_bookmarks")?;
    require_table(conn, "moz_places")?;
    // The whole tree, grouped by parent, in the order it is shown. More
    // rows than an import can take are not even looked at.
    let mut children: HashMap<i64, Vec<Row>> = HashMap::new();
    let mut roots: HashMap<String, i64> = HashMap::new();
    {
        let mut statement = conn.prepare(
            "SELECT b.id, b.type, b.parent, b.title, b.guid, p.url
             FROM moz_bookmarks b LEFT JOIN moz_places p ON p.id = b.fk
             ORDER BY b.parent, b.position, b.id
             LIMIT ?1",
        )?;
        let mut rows = statement.query([MAX_BOOKMARK_ITEMS as i64 * 4])?;
        while let Some(row) = rows.next()? {
            let (Ok(id), Ok(kind), Ok(parent)) = (
                row.get::<_, i64>(0),
                row.get::<_, i64>(1),
                row.get::<_, i64>(2),
            ) else {
                continue;
            };
            if let Ok(guid) = row.get::<_, String>(4) {
                if guid == TOOLBAR || ROOTS.iter().any(|(known, _)| *known == guid) {
                    roots.insert(guid, id);
                }
            }
            children.entry(parent).or_default().push(Row {
                id,
                kind,
                title: row.get::<_, String>(3).unwrap_or_default(),
                url: row.get::<_, String>(5).ok(),
            });
        }
    }
    if roots.is_empty() {
        return Err(Unusable("the bookmark tree has none of its roots".into()));
    }
    let mut tally = Tally::default();
    // A tree that loops back on itself is followed once.
    let mut entered = HashSet::new();
    let mut root_items = |guid: &str, tally: &mut Tally| -> Vec<Item> {
        match roots.get(guid) {
            Some(&root) if entered.insert(root) => {
                read_folder(root, SOURCE_ROOT_DEPTH + 1, &children, &mut entered, tally)
            }
            _ => Vec::new(),
        }
    };
    let bar = root_items(TOOLBAR, &mut tally);
    let mut found = Vec::new();
    for (guid, known) in ROOTS {
        let items = root_items(guid, &mut tally);
        if !items.is_empty() {
            found.push(Item::Folder {
                title: known.name(language).to_string(),
                children: items,
            });
        }
    }
    Ok(tally.finish(bar, found))
}

/// What is in the folder `id`, which is at `depth` of Velocity's tree.
fn read_folder(
    id: i64,
    depth: usize,
    children: &HashMap<i64, Vec<Row>>,
    entered: &mut HashSet<i64>,
    tally: &mut Tally,
) -> Vec<Item> {
    let mut items = Vec::new();
    for row in children.get(&id).map(Vec::as_slice).unwrap_or_default() {
        if tally.truncated {
            break;
        }
        match row.kind {
            TYPE_BOOKMARK => {
                // Addresses of the browser's own kind ("place:" queries,
                // "about:" pages) are not bookmarks anywhere else.
                let url = row.url.as_deref().unwrap_or("");
                if let Some(item) = tally.link(&row.title, url) {
                    items.push(item);
                }
            }
            TYPE_FOLDER => {
                if !children.contains_key(&row.id) {
                    continue;
                }
                if !entered.insert(row.id) {
                    continue;
                }
                if depth >= MAX_BOOKMARK_DEPTH {
                    // Deeper than the tree goes: what is in there is left.
                    tally.skipped += count_links(row.id, children, entered);
                    continue;
                }
                if !tally.folder() {
                    break;
                }
                let inside = read_folder(row.id, depth + 1, children, entered, tally);
                if !inside.is_empty() {
                    items.push(Item::Folder {
                        title: folder_name(&row.title),
                        children: inside,
                    });
                }
            }
            _ => {}
        }
    }
    items
}

/// How many bookmarks the folder `id` holds, with what is in its folders.
fn count_links(id: i64, children: &HashMap<i64, Vec<Row>>, entered: &mut HashSet<i64>) -> usize {
    let mut count = 0;
    let mut pending = vec![id];
    while let Some(folder) = pending.pop() {
        for row in children.get(&folder).map(Vec::as_slice).unwrap_or_default() {
            match row.kind {
                TYPE_BOOKMARK => count += 1,
                TYPE_FOLDER if entered.insert(row.id) => pending.push(row.id),
                _ => {}
            }
        }
    }
    count
}

/// Reads the most recently visited addresses.
pub(crate) fn read_history(conn: &Connection) -> Result<HistorySet, Unusable> {
    require_table(conn, "moz_places")?;
    let mut set = HistorySet::default();
    let mut statement = conn.prepare(
        "SELECT url, title, visit_count, typed, last_visit_date
         FROM moz_places
         WHERE hidden = 0 AND visit_count > 0 AND last_visit_date > 0
         ORDER BY last_visit_date DESC
         LIMIT ?1",
    )?;
    let mut rows = statement.query([HISTORY_LIMIT as i64 + 1])?;
    while let Some(row) = rows.next()? {
        if set.pages.len() >= HISTORY_LIMIT {
            set.truncated = true;
            break;
        }
        let (Ok(url), Ok(time)) = (row.get::<_, String>(0), row.get::<_, i64>(4)) else {
            set.skipped += 1;
            continue;
        };
        set.pages.push(ImportedPage {
            url,
            title: row.get::<_, String>(1).unwrap_or_default(),
            visit_count: row.get::<_, i64>(2).unwrap_or(1),
            typed_count: row.get::<_, i64>(3).unwrap_or(0),
            last_visit: firefox_time_to_unix_ms(time),
        });
    }
    Ok(set)
}
