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
        let mut seen = HashSet::new();
        self.items
            .iter()
            .filter(|row| !row.host.is_empty() && seen.insert(row.host.as_str()))
            .map(|row| row.host.clone())
            .collect()
    }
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
            depth: parents.len(),
        });
        next = parent;
    }
    path.reverse();
    Ok(path)
}

pub fn page(conn: &Connection, id: i64) -> Result<Page> {
    let mut path = ancestors(conn, id)?;
    // A folder may have been deleted in another window.
    if !path
        .first()
        .is_some_and(|root| matches!(root.id, BAR_ID | OTHER_ID))
    {
        path = ancestors(conn, BAR_ID)?;
    }
    let current = path.last().ok_or(BookmarkError::NotFound)?.id;
    let mut statement = conn.prepare_cached(
        "SELECT b.id, b.parent_id, b.title, b.is_folder, b.url,
                CASE WHEN b.is_folder = 1 THEN
                  (SELECT COUNT(*) FROM bookmarks c WHERE c.parent_id = b.id)
                ELSE 0 END
         FROM bookmarks b WHERE b.parent_id = ?1 ORDER BY b.position, b.id",
    )?;
    let mut items = statement
        .query_map([current], |row| {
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
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    if current == BAR_ID {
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
    Ok(Page { path, items })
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
}
