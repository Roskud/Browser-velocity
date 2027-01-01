//! Queries used by the manager and the bookmark editor. Keep the whole
//! tree for export, but fetch links only for the folder the user opened.
use super::{BookmarkError, Result, BAR_ID, OTHER_ID};
use rusqlite::Connection;
use serde::Serialize;
use std::collections::{HashMap, HashSet};

#[derive(Serialize, Debug)]
pub struct Folder {
    pub id: i64,
    pub title: String,
    pub depth: usize,
}

#[derive(Serialize, Debug)]
pub struct Row {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub title: String,
    pub is_folder: bool,
    pub child_count: i64,
    pub url: Option<String>,
    pub host: String,
}

#[derive(Serialize, Debug)]
pub struct Page {
    pub path: Vec<Folder>,
    pub items: Vec<Row>,
}

impl Page {
    /// One lookup per host, including sites without a stored icon.
    pub fn hosts(&self) -> Vec<String> {
        unique_hosts(self.items.iter().map(|row| row.host.as_str()))
    }
}

#[derive(Serialize)]
struct SearchRow {
    #[serde(flatten)]
    bookmark: super::Bookmark,
    host: String,
}

#[derive(Serialize)]
pub struct SearchPage {
    items: Vec<SearchRow>,
    icons: HashMap<String, String>,
    #[serde(skip)]
    hosts: Vec<String>,
}

impl SearchPage {
    /// Parse each address once on the database worker. Keep image bytes
    /// separate from rows, including when many matches share one host.
    pub fn load(conn: &Connection, text: &str) -> Result<Self> {
        Self::from_rows(conn, super::search(conn, text, 200)?)
    }

    pub fn window(
        conn: &Connection,
        text: &str,
        mode: &str,
        before: Option<(i64, i64)>,
    ) -> Result<(Self, bool)> {
        let mut rows = super::search_window(conn, text, mode, before, 201)?;
        let more = rows.len() > 200;
        rows.truncate(200);
        Ok((Self::from_rows(conn, rows)?, more))
    }

    fn from_rows(conn: &Connection, rows: Vec<super::Bookmark>) -> Result<Self> {
        let items: Vec<_> = rows
            .into_iter()
            .map(|bookmark| {
                let host = bookmark
                    .url
                    .as_deref()
                    .map(crate::navigation::host_of)
                    .unwrap_or_default();
                SearchRow { bookmark, host }
            })
            .collect();
        let hosts = unique_hosts(items.iter().map(|row| row.host.as_str()));
        let icons = crate::history::favicons_of(conn, &hosts)?;
        Ok(Self {
            items,
            icons,
            hosts,
        })
    }

    pub fn prefer_live_icons<'a>(&mut self, lookup: impl Fn(&str) -> Option<&'a str>) {
        for host in &self.hosts {
            if let Some(icon) = lookup(host) {
                self.icons.insert(host.clone(), icon.to_owned());
            }
        }
    }

    /// Keep the original IPC array shape for callers without grouped icons.
    pub fn legacy(&self) -> impl Serialize + '_ {
        #[derive(Serialize)]
        struct Legacy<'a> {
            #[serde(flatten)]
            bookmark: &'a super::Bookmark,
            favicon: Option<&'a String>,
        }
        self.items
            .iter()
            .map(|row| Legacy {
                bookmark: &row.bookmark,
                favicon: self.icons.get(&row.host),
            })
            .collect::<Vec<_>>()
    }
}

/// The toolbar's maximum resident button count. The overflow menu asks for
/// its first row using the *actual* number of buttons that fit on screen.
pub const BAR_BUTTONS: usize = 120;
const MENU_BATCH: usize = 64;

#[derive(Debug, Serialize)]
pub struct MenuItem {
    pub id: i64,
    pub title: String,
    pub url: Option<String>,
    pub is_folder: bool,
    pub host: String,
}

#[derive(Debug, Serialize)]
pub struct Menu {
    pub items: Vec<MenuItem>,
    pub next_offset: Option<u32>,
}

impl Menu {
    pub fn hosts(&self) -> Vec<String> {
        unique_hosts(self.items.iter().map(|item| item.host.as_str()))
    }
}

/// Group favicon recipients once per page. Distinct bookmarked copies
/// of the same URL keep their own identity, position and parent.
pub fn index_sites(view: &mut serde_json::Value) {
    let mut groups = std::collections::BTreeMap::<String, Vec<usize>>::new();
    for (i, row) in view["items"].as_array().into_iter().flatten().enumerate() {
        let Some(host) = row["host"].as_str().filter(|h| !h.is_empty()) else {
            continue;
        };
        if row["is_folder"] == true {
            continue;
        }
        let lower = host.to_ascii_lowercase();
        groups
            .entry(lower.strip_prefix("www.").unwrap_or(&lower).to_owned())
            .or_default()
            .push(i);
    }
    view["site_groups"] = serde_json::json!(groups);
}

#[test]
fn aliases_share_one_group_without_losing_bookmarks() {
    let mut view = serde_json::json!({"items":[{"host":"WWW.Example.org"},{"is_folder":true},{"host":"example.org"}]});
    index_sites(&mut view);
    assert_eq!(
        view["site_groups"],
        serde_json::json!({"example.org":[0,2]})
    );
}

fn unique_hosts<'a>(hosts: impl Iterator<Item = &'a str>) -> Vec<String> {
    let mut seen = HashSet::with_capacity(hosts.size_hint().0);
    hosts
        .filter(|host| !host.is_empty() && seen.insert(*host))
        .map(str::to_owned)
        .collect()
}

fn menu(conn: &Connection, folder: i64, offset: u32, limit: usize) -> Result<Menu> {
    // One extra row tells us whether to offer another page. Avoid loading
    // either the rest of the folder or the icon blobs for those rows.
    let mut stmt = conn.prepare_cached(
        "SELECT id, title, url, is_folder FROM bookmarks WHERE parent_id = ?1
         ORDER BY position, id LIMIT ?2 OFFSET ?3",
    )?;
    let mut items = stmt
        .query_map(rusqlite::params![folder, limit as i64 + 1, offset], |row| {
            let url: Option<String> = row.get(2)?;
            let host = url
                .as_deref()
                .map(crate::navigation::host_of)
                .unwrap_or_default();
            Ok(MenuItem {
                id: row.get(0)?,
                title: row.get(1)?,
                url,
                is_folder: row.get(3)?,
                host,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next_offset = if items.len() > limit {
        items.pop();
        offset.checked_add(limit as u32)
    } else {
        None
    };
    Ok(Menu { items, next_offset })
}

pub fn toolbar(conn: &Connection) -> Result<(Menu, bool)> {
    let other = conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM bookmarks WHERE parent_id = ?1)")?
        .query_row([OTHER_ID], |row| row.get(0))?;
    Ok((menu(conn, BAR_ID, 0, BAR_BUTTONS)?, other))
}

pub fn menu_page(conn: &Connection, folder: i64, offset: u32) -> Result<Menu> {
    menu(conn, folder, offset, MENU_BATCH)
}

fn ancestors(conn: &Connection, id: i64) -> Result<Vec<Folder>> {
    // UNION stops on a repeated node even in a damaged profile.
    let mut statement = conn.prepare_cached(
        "WITH RECURSIVE path(id, parent_id, title) AS (
           SELECT id, parent_id, title FROM bookmarks WHERE id = ?1 AND is_folder = 1
           UNION
           SELECT b.id, b.parent_id, b.title FROM bookmarks b
             JOIN path ON b.id = path.parent_id WHERE b.is_folder = 1
         ) SELECT id, parent_id, title FROM path",
    )?;
    let mut parents = HashMap::new();
    let mut rows = statement.query([id])?;
    while let Some(row) = rows.next()? {
        parents.insert(
            row.get::<_, i64>(0)?,
            (row.get::<_, Option<i64>>(1)?, row.get::<_, String>(2)?),
        );
    }
    let mut path = Vec::new();
    let mut next = Some(id);
    while let Some(key) = next {
        let Some((parent, title)) = parents.remove(&key) else {
            return Ok(Vec::new());
        };
        path.push(Folder {
            id: key,
            title,
            depth: 0,
        });
        next = parent;
    }
    path.reverse();
    for (depth, folder) in path.iter_mut().enumerate() {
        folder.depth = depth;
    }
    Ok(path)
}

pub fn page(conn: &Connection, id: i64) -> Result<Page> {
    page_window(conn, id, None, None).map(|(page, _)| page)
}

pub fn page_window(
    conn: &Connection,
    id: i64,
    offset: Option<u32>,
    cursor: Option<(i64, i64)>,
) -> Result<(Page, bool)> {
    let mut path = ancestors(conn, id)?;
    // A folder may have been deleted in another window.
    if !path
        .first()
        .is_some_and(|root| matches!(root.id, BAR_ID | OTHER_ID))
    {
        path = ancestors(conn, BAR_ID)?;
    }
    let current = path.last().ok_or(BookmarkError::NotFound)?.id;
    let paged = offset.is_some() || cursor.is_some();
    let (position, anchor) = cursor.unwrap_or((i64::MIN, i64::MIN));
    let mut statement = conn.prepare_cached(
        "SELECT b.id, b.parent_id, b.title, b.is_folder, b.url,
                CASE WHEN b.is_folder = 1 THEN
                  (SELECT COUNT(*) FROM bookmarks c WHERE c.parent_id = b.id)
                ELSE 0 END
         FROM bookmarks b WHERE b.parent_id = ?1 AND (b.position,b.id) > (?4,?5)
         ORDER BY b.position, b.id LIMIT ?2 OFFSET ?3",
    )?;
    let mut items = statement
        .query_map(
            [
                current,
                if paged { 201 } else { -1 },
                if cursor.is_some() {
                    0
                } else {
                    i64::from(offset.unwrap_or_default())
                },
                position,
                anchor,
            ],
            |row| {
                let url: Option<String> = row.get(4)?;
                let host = url
                    .as_deref()
                    .map(crate::navigation::host_of)
                    .unwrap_or_default();
                Ok(Row {
                    id: row.get(0)?,
                    parent_id: row.get(1)?,
                    title: row.get(2)?,
                    is_folder: row.get(3)?,
                    child_count: row.get(5)?,
                    url,
                    host,
                })
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let more = paged && items.len() > 200;
    if more {
        items.truncate(200);
    }
    if current == BAR_ID && !more {
        let count = super::child_count(conn, OTHER_ID)?;
        if count > 0 {
            items.push(Row {
                id: OTHER_ID,
                parent_id: None,
                title: String::new(),
                is_folder: true,
                child_count: count,
                url: None,
                host: String::new(),
            });
        }
    }
    Ok((Page { path, items }, more))
}

/// Preorder for both editors. Excluding a folder excludes all descendants.
/// No bookmark URLs or icons are needed to choose a destination.
pub fn destinations(conn: &Connection, exclude: Option<i64>) -> Result<Vec<Folder>> {
    let mut children: HashMap<Option<i64>, Vec<Folder>> = HashMap::new();
    let mut statement = conn.prepare_cached(
        "SELECT id, parent_id, title FROM bookmarks WHERE is_folder = 1 ORDER BY parent_id, position, id"
    )?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let id = row.get(0)?;
        if Some(id) != exclude {
            children.entry(row.get(1)?).or_default().push(Folder {
                id,
                title: row.get(2)?,
                depth: 0,
            });
        }
    }
    let mut pending = children.remove(&None).unwrap_or_default();
    pending.reverse();
    let mut out = Vec::new();
    while let Some(folder) = pending.pop() {
        if let Some(nested) = children.remove(&Some(folder.id)) {
            for mut child in nested.into_iter().rev() {
                child.depth = folder.depth + 1;
                pending.push(child);
            }
        }
        out.push(folder);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::bookmarks::{add, append, remove, tree, NewBookmark};
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    #[test]
    fn search_shares_images_and_preserves_legacy_fields() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        for n in 0..210 {
            add(
                &db,
                BAR_ID,
                "Result",
                Some(&format!("https://example.org/{n}")),
                None,
            )
            .unwrap();
        }
        db.execute(
            "INSERT INTO favicons VALUES('www.example.org', 'disk', 1)",
            [],
        )
        .unwrap();
        let mut page = SearchPage::load(&db, "result").unwrap();
        assert_eq!(page.items.len(), 200);
        assert_eq!(page.hosts, ["example.org"]);
        assert_eq!(page.icons["example.org"], "disk");
        let live = "live image".to_owned();
        page.prefer_live_icons(|_| Some(&live));
        let grouped = serde_json::to_value(&page).unwrap();
        assert_eq!(grouped["items"][0]["host"], "example.org");
        assert_eq!(grouped.to_string().matches("live image").count(), 1);
        let legacy = serde_json::to_value(page.legacy()).unwrap();
        assert_eq!(legacy[0]["favicon"], "live image");
        assert_eq!(legacy[0]["parent_id"], BAR_ID);
        assert_eq!(legacy[0]["id"], grouped["items"][0]["id"]);
        assert!(legacy[0].get("host").is_none());
    }

    #[test]
    fn toolbar_and_overflow_page_through_a_large_folder_in_order() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        assert!(!toolbar(&db).unwrap().1);
        let rows = vec![
            NewBookmark {
                title: "Test",
                url: Some("https://docs.example/index")
            };
            1000
        ];
        let ids = append(&db, BAR_ID, &rows).unwrap();
        add(&db, OTHER_ID, "Other", None, None).unwrap();
        let (bar, other) = toolbar(&db).unwrap();
        assert!(other);
        assert_eq!(bar.items.len(), BAR_BUTTONS);
        assert_eq!(bar.hosts(), ["docs.example"]);
        assert_eq!(bar.next_offset, Some(BAR_BUTTONS as u32));
        for visible in [0, 3, 40, BAR_BUTTONS] {
            let mut shown: Vec<_> = bar.items.iter().take(visible).map(|row| row.id).collect();
            let mut offset = Some(visible as u32);
            while let Some(from) = offset {
                let part = menu_page(&db, BAR_ID, from).unwrap();
                assert!(part.items.len() <= MENU_BATCH);
                shown.extend(part.items.iter().map(|row| row.id));
                offset = part.next_offset;
            }
            assert_eq!(shown, ids);
        }
        let end = menu_page(&db, BAR_ID, u32::MAX).unwrap();
        assert!(end.items.is_empty() && end.next_offset.is_none());
    }

    #[test]
    fn one_folder_counts_and_recovery_after_deletion() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let work = add(&db, BAR_ID, "Work", None, None).unwrap();
        let sub = add(&db, work, "Sub", None, None).unwrap();
        let link = add(&db, sub, "Docs", Some("https://docs.rs/"), None).unwrap();
        assert_eq!(page(&db, BAR_ID).unwrap().items.len(), 1);
        add(
            &db,
            OTHER_ID,
            "Elsewhere",
            Some("https://other.example/"),
            None,
        )
        .unwrap();
        let root = page(&db, BAR_ID).unwrap();
        assert_eq!(
            root.items
                .iter()
                .map(|r| (r.id, r.child_count))
                .collect::<Vec<_>>(),
            [(work, 1), (OTHER_ID, 1)]
        );
        let view = page(&db, sub).unwrap();
        assert_eq!(view.items[0].id, link);
        assert_eq!(view.hosts(), ["docs.rs"]);
        assert_eq!(
            view.path
                .iter()
                .map(|f| (f.id, f.depth))
                .collect::<Vec<_>>(),
            [(BAR_ID, 0), (work, 1), (sub, 2)]
        );
        assert_eq!(page(&db, link).unwrap().path[0].id, BAR_ID);
        remove(&db, work).unwrap();
        assert_eq!(page(&db, sub).unwrap().path[0].id, BAR_ID);
    }

    #[test]
    fn editor_excludes_the_whole_subtree_and_preserves_sibling_order() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let a = add(&db, BAR_ID, "Work", None, None).unwrap();
        let b = add(&db, a, "Deep", None, None).unwrap();
        let c = add(&db, BAR_ID, "Home", None, Some(0)).unwrap();
        let list = |skip| {
            destinations(&db, skip)
                .unwrap()
                .iter()
                .map(|f| (f.id, f.depth))
                .collect::<Vec<_>>()
        };
        assert_eq!(
            list(None),
            [(BAR_ID, 0), (c, 1), (a, 1), (b, 2), (OTHER_ID, 0)]
        );
        assert_eq!(list(Some(a)), [(BAR_ID, 0), (c, 1), (OTHER_ID, 0)]);
    }

    #[test]
    fn measure_bookmark_pages() {
        for n in [100, 1000, 10000] {
            let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
            let folder = add(&db, BAR_ID, "Archive", None, None).unwrap();
            let item = NewBookmark {
                title: "Page",
                url: Some("https://example.org/doc"),
            };
            append(&db, BAR_ID, &[item; 10]).unwrap();
            append(&db, folder, &vec![item; n]).unwrap();
            let old = serde_json::to_vec(&tree(&db).unwrap()).unwrap().len();
            let view = page(&db, BAR_ID).unwrap();
            let bytes = serde_json::to_vec(&view).unwrap().len();
            assert_eq!(view.hosts(), ["example.org"]);
            assert_eq!(view.items.len(), 11);
            assert_eq!(view.items[0].child_count, n as i64);
            assert!(bytes < old);
            eprintln!("{n} archived links: tree {old}, visible page {bytes}");
        }
    }

    #[test]
    fn ancestors_depths_remain_zero_based_from_root() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let a = add(&db, BAR_ID, "A", None, None).unwrap();
        let b = add(&db, a, "B", None, None).unwrap();
        let path = ancestors(&db, b).unwrap();
        let depths: Vec<(i64, usize)> = path.iter().map(|f| (f.id, f.depth)).collect();
        assert_eq!(depths, vec![(BAR_ID, 0), (a, 1), (b, 2)]);
    }

    #[test]
    fn ancestors_and_page_recover_cleanly_from_corrupt_folder_cycle() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let a = add(&db, BAR_ID, "A", None, None).unwrap();
        let b = add(&db, a, "B", None, None).unwrap();
        db.execute("UPDATE bookmarks SET parent_id = ?2 WHERE id = ?1", [a, b])
            .unwrap();
        assert!(ancestors(&db, a).unwrap().is_empty());
        assert_eq!(page(&db, a).unwrap().path[0].id, BAR_ID);
    }

    #[test]
    fn destinations_handles_corrupt_cycle_and_missing_exclude_cleanly() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let a = add(&db, BAR_ID, "A", None, None).unwrap();
        let b = add(&db, a, "B", None, None).unwrap();
        let c = add(&db, OTHER_ID, "C", None, None).unwrap();
        // Inject a corrupt cycle A <-> B detached from BAR_ID.
        db.execute("UPDATE bookmarks SET parent_id = ?2 WHERE id = ?1", [a, b])
            .unwrap();
        let ids: Vec<i64> = destinations(&db, Some(99_999))
            .unwrap()
            .into_iter()
            .map(|f| f.id)
            .collect();
        assert_eq!(ids, vec![BAR_ID, OTHER_ID, c]);
    }

    #[test]
    fn page_on_deleted_folder_or_leaf_falls_back_to_bookmarks_bar() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let leaf = add(&db, BAR_ID, "Leaf", Some("https://leaf.example/"), None).unwrap();
        assert_eq!(page(&db, leaf).unwrap().path[0].id, BAR_ID);
        assert_eq!(page(&db, 99_999).unwrap().path[0].id, BAR_ID);
        let empty = SearchPage::load(&db, "does-not-exist").unwrap();
        assert!(empty.items.is_empty());
        assert!(empty.icons.is_empty());
    }

    #[test]
    fn page_window_cursor_without_offset_still_pages_and_defers_other_root() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let data: Vec<(String, String)> = (0..205)
            .map(|i| (format!("Item {i:03}"), format!("https://w.example/{i}")))
            .collect();
        let entries: Vec<NewBookmark<'_>> = data
            .iter()
            .map(|(t, u)| NewBookmark {
                title: t,
                url: Some(u),
            })
            .collect();
        let ids = append(&db, BAR_ID, &entries).unwrap();
        add(&db, OTHER_ID, "Other", Some("https://o.example/"), None).unwrap();

        let (first, more1) = page_window(&db, BAR_ID, Some(0), None).unwrap();
        assert!(more1);
        assert_eq!(first.items.len(), 200);
        assert!(first.items.iter().all(|r| r.id != OTHER_ID));

        let (second, more2) = page_window(&db, BAR_ID, None, Some((199, ids[199]))).unwrap();
        assert!(!more2);
        assert_eq!(second.items.len(), 6); // 5 remaining + OTHER_ID
        assert_eq!(second.items.last().unwrap().id, OTHER_ID);
    }

    #[test]
    fn search_window_url_mode_dedups_and_fuzzy_mode_matches() {
        let db = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let old = add(
            &db,
            BAR_ID,
            "GitHub Old",
            Some("https://github.com/rust"),
            None,
        )
        .unwrap();
        let new = add(
            &db,
            OTHER_ID,
            "GitHub New",
            Some("https://github.com/rust"),
            None,
        )
        .unwrap();
        db.execute("UPDATE bookmarks SET created_at = 10 WHERE id = ?1", [old])
            .unwrap();
        db.execute("UPDATE bookmarks SET created_at = 20 WHERE id = ?1", [new])
            .unwrap();
        let (deduped, more) = SearchPage::window(&db, "github", "url", None).unwrap();
        assert!(!more);
        assert_eq!(deduped.items.len(), 1);
        assert_eq!(deduped.items[0].bookmark.id, new);

        let (fuzzy, _) = SearchPage::window(&db, "gthb", "fuzzy", None).unwrap();
        assert_eq!(fuzzy.items.len(), 2);
    }
}
