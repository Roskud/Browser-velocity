//! Bookmarks: a tree of folders and URLs with two fixed roots.

mod html;
pub mod view;

pub use html::{export_html, import_html, ImportStats};

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::storage::{self, now_ms};

/// Root folder shown in the bookmarks bar.
pub const BAR_ID: i64 = 1;
/// Root folder for everything else.
pub const OTHER_ID: i64 = 2;

#[derive(Debug, thiserror::Error)]
pub enum BookmarkError {
    #[error("bookmark not found")]
    NotFound,
    #[error("the root folders cannot be changed")]
    RootIsFixed,
    #[error("a folder cannot be moved into itself")]
    Cycle,
    #[error("the parent is not a folder")]
    ParentNotFolder,
    #[error("this kind of URL cannot be bookmarked")]
    UrlNotAllowed,
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

impl From<rusqlite::Error> for BookmarkError {
    fn from(err: rusqlite::Error) -> Self {
        BookmarkError::Storage(err.into())
    }
}

type Result<T> = std::result::Result<T, BookmarkError>;

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Bookmark {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub position: i64,
    pub is_folder: bool,
    pub title: String,
    pub url: Option<String>,
    pub created_at: i64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct BookmarkNode {
    #[serde(flatten)]
    pub bookmark: Bookmark,
    pub children: Vec<BookmarkNode>,
}

/// URLs that may be stored as bookmarks. Script URLs (bookmarklets) are
/// refused: opening one would run arbitrary script in the current page.
pub fn is_allowed_url(url: &str) -> bool {
    if url.len() > 4096 || url.bytes().any(|b| b < 0x20 || b == 0x7f) {
        return false;
    }
    let bytes = url.trim_start().as_bytes();
    ["http://", "https://", "file://", "velocity://"]
        .into_iter()
        .any(|scheme| {
            bytes
                .get(..scheme.len())
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case(scheme.as_bytes()))
        })
}

fn search_text(title: &str, url: Option<&str>) -> String {
    format!(
        "{} {}",
        crate::history::fold(title),
        crate::history::fold(url.unwrap_or(""))
    )
}

fn row_to_bookmark(row: &rusqlite::Row<'_>) -> rusqlite::Result<Bookmark> {
    Ok(Bookmark {
        id: row.get(0)?,
        parent_id: row.get(1)?,
        position: row.get(2)?,
        is_folder: row.get::<_, i64>(3)? != 0,
        title: row.get(4)?,
        url: row.get(5)?,
        created_at: row.get(6)?,
    })
}

pub fn get(conn: &Connection, id: i64) -> Result<Bookmark> {
    conn.prepare_cached(
        "SELECT id, parent_id, position, is_folder, title, url, created_at
         FROM bookmarks WHERE id = ?1",
    )?
    .query_row([id], row_to_bookmark)
    .optional()?
    .ok_or(BookmarkError::NotFound)
}

fn require_folder(conn: &Connection, id: i64) -> Result<()> {
    match get(conn, id) {
        Ok(b) if b.is_folder => Ok(()),
        Ok(_) => Err(BookmarkError::ParentNotFolder),
        Err(e) => Err(e),
    }
}

fn child_count(conn: &Connection, parent_id: i64) -> Result<i64> {
    Ok(conn
        .prepare_cached("SELECT COUNT(*) FROM bookmarks WHERE parent_id = ?1")?
        .query_row([parent_id], |r| r.get(0))?)
}

/// Runs `body` inside a SQLite savepoint so mutations are atomic whether or not
/// the caller already opened a transaction. Rolls back cleanly even if
/// `RELEASE` itself fails.
fn with_savepoint<T>(conn: &Connection, name: &str, body: impl FnOnce() -> Result<T>) -> Result<T> {
    conn.execute_batch(&format!("SAVEPOINT {name}"))?;
    let outcome = body();
    if outcome.is_ok() {
        if let Err(err) = conn.execute_batch(&format!("RELEASE {name}")) {
            let _ = conn.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"));
            return Err(err.into());
        }
    } else {
        let _ = conn.execute_batch(&format!("ROLLBACK TO {name}; RELEASE {name}"));
    }
    outcome
}

/// Rewrites positions of a folder's children to 0..n in their current order,
/// touching only rows whose stored position actually changed.
fn renumber(conn: &Connection, parent_id: i64) -> Result<()> {
    let rows: Vec<(i64, i64)> = conn
        .prepare_cached(
            "SELECT id, position FROM bookmarks WHERE parent_id = ?1 ORDER BY position, id",
        )?
        .query_map([parent_id], |r| Ok((r.get(0)?, r.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let mut stmt = conn.prepare_cached("UPDATE bookmarks SET position = ?2 WHERE id = ?1")?;
    for (expected, (id, current)) in rows.into_iter().enumerate() {
        let expected = expected as i64;
        if current != expected {
            stmt.execute(params![id, expected])?;
        }
    }
    Ok(())
}

/// Adds a bookmark (`url = Some`) or a folder (`url = None`). `position` of
/// `None` appends.
pub fn add(
    conn: &Connection,
    parent_id: i64,
    title: &str,
    url: Option<&str>,
    position: Option<i64>,
) -> Result<i64> {
    require_folder(conn, parent_id)?;
    if let Some(url) = url {
        if !is_allowed_url(url) {
            return Err(BookmarkError::UrlNotAllowed);
        }
    }
    let title: String = title.chars().take(512).collect();
    with_savepoint(conn, "bookmark_add", || {
        let count = child_count(conn, parent_id)?;
        let position = position.map_or(count, |p| p.clamp(0, count));
        if position < count {
            conn.prepare_cached(
                "UPDATE bookmarks SET position = position + 1 WHERE parent_id = ?1 AND position >= ?2",
            )?
            .execute(params![parent_id, position])?;
        }
        conn.prepare_cached(
            "INSERT INTO bookmarks (parent_id, position, is_folder, title, url, search_text, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?
        .execute(params![
            parent_id,
            position,
            url.is_none() as i64,
            title,
            url,
            search_text(&title, url),
            now_ms()
        ])?;
        Ok(conn.last_insert_rowid())
    })
}

/// A bookmark (`url = Some`) or a folder (`url = None`) for [`append`].
#[derive(Clone, Copy, Debug)]
pub struct NewBookmark<'a> {
    pub title: &'a str,
    pub url: Option<&'a str>,
}

/// Appends bookmarks and folders to a folder, in order, and returns their
/// ids. It does for each what [`add`] does, but looks at the folder once
/// rather than once per entry - which matters when thousands are added.
pub fn append(conn: &Connection, parent_id: i64, entries: &[NewBookmark<'_>]) -> Result<Vec<i64>> {
    require_folder(conn, parent_id)?;
    if entries
        .iter()
        .any(|entry| entry.url.is_some_and(|url| !is_allowed_url(url)))
    {
        return Err(BookmarkError::UrlNotAllowed);
    }
    if entries.is_empty() {
        return Ok(Vec::new());
    }
    with_savepoint(conn, "bookmark_append", || {
        let first = child_count(conn, parent_id)?;
        let now = now_ms();
        let mut insert = conn.prepare_cached(
            "INSERT INTO bookmarks (parent_id, position, is_folder, title, url, search_text, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        let mut ids = Vec::with_capacity(entries.len());
        for (offset, entry) in entries.iter().enumerate() {
            let pos = first
                .checked_add(offset as i64)
                .ok_or_else(|| storage::Error::Invalid("bookmark position overflow".into()))?;
            let title: String = entry.title.chars().take(512).collect();
            insert.execute(params![
                parent_id,
                pos,
                entry.url.is_none() as i64,
                title,
                entry.url,
                search_text(&title, entry.url),
                now
            ])?;
            ids.push(conn.last_insert_rowid());
        }
        Ok(ids)
    })
}

/// Every address that is bookmarked, wherever in the tree.
pub fn all_urls(conn: &Connection) -> Result<std::collections::HashSet<String>> {
    let mut statement = conn.prepare_cached("SELECT url FROM bookmarks WHERE url IS NOT NULL")?;
    let urls = statement
        .query_map([], |row| row.get::<_, String>(0))?
        .collect::<rusqlite::Result<_>>()?;
    Ok(urls)
}

/// Changes title and/or URL.
pub fn update(conn: &Connection, id: i64, title: Option<&str>, url: Option<&str>) -> Result<()> {
    update_inner(conn, id, title, url).map(|_| ())
}

fn update_inner(
    conn: &Connection,
    id: i64,
    title: Option<&str>,
    url: Option<&str>,
) -> Result<Option<i64>> {
    let existing = get(conn, id)?;
    if existing.parent_id.is_none() {
        return Err(BookmarkError::RootIsFixed);
    }
    let title: String = title
        .map(|t| t.chars().take(512).collect())
        .unwrap_or(existing.title);
    let url = match (existing.is_folder, url) {
        (true, _) => None,
        (false, Some(url)) => {
            if !is_allowed_url(url) {
                return Err(BookmarkError::UrlNotAllowed);
            }
            Some(url.to_string())
        }
        (false, None) => existing.url,
    };
    conn.prepare_cached(
        "UPDATE bookmarks SET title = ?2, url = ?3, search_text = ?4 WHERE id = ?1",
    )?
    .execute(params![id, title, url, search_text(&title, url.as_deref())])?;
    Ok(existing.parent_id)
}

/// What the dialog of a bookmark or folder changes at once: its name (and
/// the address of a bookmark) with [`update`], and its folder with
/// [`move_to`] when `parent` is another one. All or nothing: when the move
/// is refused - a folder cannot go into itself or into a folder of its own
/// - the new name is not kept either.
pub fn edit(
    conn: &mut Connection,
    id: i64,
    title: Option<&str>,
    url: Option<&str>,
    parent: Option<i64>,
) -> Result<()> {
    // Without the transaction, a refused move would leave the rename
    // behind while the user is told that saving failed.
    let tx = conn.transaction()?;
    let current_parent = update_inner(&tx, id, title, url)?;
    if let Some(parent) = parent {
        if current_parent != Some(parent) {
            move_to(&tx, id, parent, None)?;
        }
    }
    tx.commit()?;
    Ok(())
}

/// Snapshot of a deleted bookmark or folder subtree for undo restore.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeletedBookmark {
    pub parent_id: i64,
    pub position: i64,
    /// Root entry first, followed by descendants in parent-before-child order.
    pub entries: Vec<Bookmark>,
}

/// Removes a bookmark or a folder with everything in it, returning a snapshot
/// that [`restore_snapshot`] can put back in the same place.
pub fn remove_with_snapshot(conn: &Connection, id: i64) -> Result<DeletedBookmark> {
    let existing = get(conn, id)?;
    let Some(parent_id) = existing.parent_id else {
        return Err(BookmarkError::RootIsFixed);
    };
    let position = existing.position;
    let mut entries = vec![existing];
    with_savepoint(conn, "bookmark_remove", || {
        let mut cursor = 0usize;
        while cursor < entries.len() {
            let parent = entries[cursor].id;
            let is_folder = entries[cursor].is_folder;
            cursor += 1;
            if !is_folder {
                continue;
            }
            let children: Vec<Bookmark> = conn
                .prepare_cached(
                    "SELECT id, parent_id, position, is_folder, title, url, created_at
                     FROM bookmarks WHERE parent_id = ?1 ORDER BY position, id",
                )?
                .query_map([parent], row_to_bookmark)?
                .collect::<rusqlite::Result<_>>()?;
            entries.extend(children);
        }
        conn.prepare_cached("DELETE FROM bookmarks WHERE id = ?1")?
            .execute([id])?;
        renumber(conn, parent_id)?;
        Ok(DeletedBookmark {
            parent_id,
            position,
            entries,
        })
    })
}

/// Restores a previously deleted bookmark or folder subtree, returning the new
/// ID of its root row. If the original parent folder no longer exists, falls
/// back to [`OTHER_ID`].
pub fn restore_snapshot(conn: &Connection, snapshot: &DeletedBookmark) -> Result<i64> {
    let Some(root) = snapshot.entries.first() else {
        return Err(BookmarkError::NotFound);
    };
    with_savepoint(conn, "bookmark_restore", || {
        let target_parent = match get(conn, snapshot.parent_id) {
            Ok(b) if b.is_folder => snapshot.parent_id,
            _ => OTHER_ID,
        };
        let count = child_count(conn, target_parent)?;
        let pos = snapshot.position.clamp(0, count);
        conn.prepare_cached(
            "UPDATE bookmarks SET position = position + 1 WHERE parent_id = ?1 AND position >= ?2",
        )?
        .execute(params![target_parent, pos])?;
        let mut id_map = std::collections::HashMap::with_capacity(snapshot.entries.len());
        let mut insert = conn.prepare_cached(
            "INSERT INTO bookmarks (parent_id, position, is_folder, title, url, search_text, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        )?;
        let mut root_id = 0i64;
        for (idx, entry) in snapshot.entries.iter().enumerate() {
            let (parent_id, position) = if idx == 0 {
                (target_parent, pos)
            } else {
                let mapped = entry
                    .parent_id
                    .and_then(|old| id_map.get(&old).copied())
                    .unwrap_or(root_id);
                (mapped, entry.position)
            };
            insert.execute(params![
                parent_id,
                position,
                i64::from(entry.is_folder),
                entry.title,
                entry.url,
                search_text(&entry.title, entry.url.as_deref()),
                entry.created_at,
            ])?;
            let new_id = conn.last_insert_rowid();
            id_map.insert(entry.id, new_id);
            if idx == 0 {
                root_id = new_id;
            }
        }
        let _ = root;
        Ok(root_id)
    })
}

/// Removes a bookmark or a folder with everything in it.
pub fn remove(conn: &Connection, id: i64) -> Result<()> {
    remove_with_snapshot(conn, id).map(|_| ())
}

/// Removes several bookmarks/folders atomically in one savepoint. Root folders
/// and missing IDs are skipped; affected parents are renumbered once each.
pub fn remove_many(conn: &Connection, ids: &[i64]) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let mut parents = std::collections::BTreeSet::new();
    let mut removed = 0usize;
    with_savepoint(conn, "bookmark_remove_many", || {
        let mut del = conn.prepare_cached("DELETE FROM bookmarks WHERE id = ?1")?;
        for &id in ids {
            let Some(existing) = conn
                .prepare_cached(
                    "SELECT id, parent_id, position, is_folder, title, url, created_at
                     FROM bookmarks WHERE id = ?1",
                )?
                .query_row([id], row_to_bookmark)
                .optional()?
            else {
                continue;
            };
            let Some(parent_id) = existing.parent_id else {
                continue;
            };
            if del.execute([id])? > 0 {
                removed += 1;
                parents.insert(parent_id);
            }
        }
        for parent_id in parents {
            renumber(conn, parent_id)?;
        }
        Ok(removed)
    })
}

/// Sort order for a bookmark folder (folders are always placed before links).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    NameAsc,
    NameDesc,
    Url,
    Newest,
}

/// Sorts direct children of `parent_id`, keeping folders before bookmarks and
/// updating only rows whose position actually changed.
pub fn sort_folder(conn: &Connection, parent_id: i64, order: SortOrder) -> Result<usize> {
    require_folder(conn, parent_id)?;
    let mut rows = children(conn, parent_id)?;
    if rows.len() < 2 {
        return Ok(0);
    }
    let original_ids: Vec<i64> = rows.iter().map(|b| b.id).collect();
    rows.sort_by(|a, b| {
        b.is_folder.cmp(&a.is_folder).then_with(|| match order {
            SortOrder::NameAsc => a
                .title
                .to_lowercase()
                .cmp(&b.title.to_lowercase())
                .then_with(|| a.id.cmp(&b.id)),
            SortOrder::NameDesc => b
                .title
                .to_lowercase()
                .cmp(&a.title.to_lowercase())
                .then_with(|| a.id.cmp(&b.id)),
            SortOrder::Url => a
                .url
                .as_deref()
                .unwrap_or("")
                .to_lowercase()
                .cmp(&b.url.as_deref().unwrap_or("").to_lowercase())
                .then_with(|| a.title.to_lowercase().cmp(&b.title.to_lowercase()))
                .then_with(|| a.id.cmp(&b.id)),
            SortOrder::Newest => b
                .created_at
                .cmp(&a.created_at)
                .then_with(|| a.id.cmp(&b.id)),
        })
    });
    let mut changed = 0usize;
    with_savepoint(conn, "bookmark_sort", || {
        let mut update = conn.prepare_cached("UPDATE bookmarks SET position = ?2 WHERE id = ?1")?;
        for (pos, (row, old_id)) in rows.iter().zip(original_ids.iter()).enumerate() {
            if row.id != *old_id || row.position != pos as i64 {
                update.execute(params![row.id, pos as i64])?;
                changed += 1;
            }
        }
        Ok(changed)
    })
}

/// A group of bookmarks sharing the same normalized URL.
#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct DuplicateGroup {
    pub url: String,
    pub keep_id: i64,
    pub items: Vec<Bookmark>,
}

fn normalized_dup_key(url: &str) -> String {
    let trimmed = url.trim();
    if let Ok(parsed) = url::Url::parse(trimmed) {
        let mut out = format!(
            "{}://{}",
            parsed.scheme().to_ascii_lowercase(),
            parsed.host_str().unwrap_or("").to_ascii_lowercase()
        );
        if let Some(port) = parsed.port() {
            out.push(':');
            out.push_str(&port.to_string());
        }
        let path = parsed.path();
        if path != "/" || parsed.query().is_some() {
            out.push_str(path);
        }
        if let Some(q) = parsed.query() {
            out.push('?');
            out.push_str(q);
        }
        if let Some(f) = parsed.fragment() {
            out.push('#');
            out.push_str(f);
        }
        out
    } else {
        trimmed.to_lowercase()
    }
}

/// Finds all URLs appearing more than once across the bookmark tree.
/// When `keep_bar` is true, prefers keeping a copy sitting directly on the
/// bookmarks bar (`BAR_ID`), breaking ties by oldest creation time then ID.
pub fn find_duplicates(conn: &Connection, keep_bar: bool) -> Result<Vec<DuplicateGroup>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, parent_id, position, is_folder, title, url, created_at
         FROM bookmarks
         WHERE is_folder = 0 AND url IS NOT NULL AND url != ''
         ORDER BY created_at, id",
    )?;
    let all: Vec<Bookmark> = stmt
        .query_map([], row_to_bookmark)?
        .collect::<rusqlite::Result<_>>()?;
    let mut by_key: std::collections::BTreeMap<String, Vec<Bookmark>> =
        std::collections::BTreeMap::new();
    for bm in all {
        if let Some(url) = bm.url.as_deref() {
            by_key.entry(normalized_dup_key(url)).or_default().push(bm);
        }
    }
    let mut groups = Vec::new();
    for (key, items) in by_key {
        if items.len() < 2 {
            continue;
        }
        let keep_id = if keep_bar {
            items
                .iter()
                .find(|b| b.parent_id == Some(BAR_ID))
                .unwrap_or(&items[0])
                .id
        } else {
            items[0].id
        };
        groups.push(DuplicateGroup {
            url: key,
            keep_id,
            items,
        });
    }
    Ok(groups)
}

fn is_descendant(conn: &Connection, candidate: i64, ancestor: i64) -> Result<bool> {
    let mut current = Some(candidate);
    let mut hops = 0;
    while let Some(id) = current {
        if id == ancestor {
            return Ok(true);
        }
        current = conn
            .prepare_cached("SELECT parent_id FROM bookmarks WHERE id = ?1")?
            .query_row([id], |r| r.get::<_, Option<i64>>(0))
            .optional()?
            .flatten();
        hops += 1;
        if hops > 10_000 {
            return Ok(true); // corrupt tree: refuse the move
        }
    }
    Ok(false)
}

/// Moves a bookmark to `new_parent` at `position` (index among the new
/// siblings; `None` appends).
pub fn move_to(conn: &Connection, id: i64, new_parent: i64, position: Option<i64>) -> Result<()> {
    let existing = get(conn, id)?;
    let Some(old_parent) = existing.parent_id else {
        return Err(BookmarkError::RootIsFixed);
    };
    require_folder(conn, new_parent)?;
    if old_parent != new_parent && is_descendant(conn, new_parent, id)? {
        return Err(BookmarkError::Cycle);
    }
    // A savepoint is a transaction when none is open (move_to called
    // directly, e.g. from the bookmarks.move command) and part of the open
    // one otherwise (through edit). Without it, a failure partway through
    // detach/renumber/reinsert leaves the bookmark orphaned with parent_id = NULL.
    with_savepoint(conn, "bookmark_move", || {
        if old_parent == new_parent {
            let mut rows: Vec<(i64, i64)> = conn
                .prepare_cached(
                    "SELECT id, position FROM bookmarks WHERE parent_id = ?1 ORDER BY position, id",
                )?
                .query_map([old_parent], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect::<rusqlite::Result<_>>()?;
            let Some(from) = rows.iter().position(|(row_id, _)| *row_id == id) else {
                return Err(BookmarkError::NotFound);
            };
            let target = position.map_or(rows.len() - 1, |p| {
                p.clamp(0, rows.len() as i64 - 1) as usize
            });
            if target != from {
                let moved = rows.remove(from);
                rows.insert(target, moved);
            }
            let mut update =
                conn.prepare_cached("UPDATE bookmarks SET position = ?2 WHERE id = ?1")?;
            for (expected, (row_id, current)) in rows.into_iter().enumerate() {
                let expected = expected as i64;
                if current != expected {
                    update.execute(params![row_id, expected])?;
                }
            }
            return Ok(());
        }
        // Detach, close the gap, then insert at the requested slot.
        conn.prepare_cached("UPDATE bookmarks SET parent_id = NULL, position = -1 WHERE id = ?1")?
            .execute([id])?;
        renumber(conn, old_parent)?;
        let count = child_count(conn, new_parent)?;
        let position = position.map_or(count, |p| p.clamp(0, count));
        if position < count {
            conn.prepare_cached(
                "UPDATE bookmarks SET position = position + 1 WHERE parent_id = ?1 AND position >= ?2",
            )?
            .execute(params![new_parent, position])?;
        }
        conn.prepare_cached("UPDATE bookmarks SET parent_id = ?2, position = ?3 WHERE id = ?1")?
            .execute(params![id, new_parent, position])?;
        Ok(())
    })
}

pub fn children(conn: &Connection, parent_id: i64) -> Result<Vec<Bookmark>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, parent_id, position, is_folder, title, url, created_at
         FROM bookmarks WHERE parent_id = ?1 ORDER BY position, id",
    )?;
    let rows = stmt.query_map([parent_id], row_to_bookmark)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// The whole tree: the two roots with nested children.
pub fn tree(conn: &Connection) -> Result<Vec<BookmarkNode>> {
    use std::collections::HashMap;

    let mut stmt = conn.prepare_cached(
        "SELECT id, parent_id, position, is_folder, title, url, created_at
         FROM bookmarks ORDER BY parent_id IS NOT NULL, parent_id, position, id",
    )?;
    let mut by_parent: HashMap<Option<i64>, Vec<Bookmark>> = HashMap::new();
    for row in stmt.query_map([], row_to_bookmark)? {
        let bookmark = row?;
        by_parent
            .entry(bookmark.parent_id)
            .or_default()
            .push(bookmark);
    }
    fn build(
        by_parent: &mut HashMap<Option<i64>, Vec<Bookmark>>,
        parent: Option<i64>,
        depth: usize,
    ) -> Vec<BookmarkNode> {
        if depth > 64 {
            return Vec::new();
        }
        let Some(entries) = by_parent.remove(&parent) else {
            return Vec::new();
        };
        entries
            .into_iter()
            .map(|bookmark| {
                let children = if bookmark.is_folder {
                    build(by_parent, Some(bookmark.id), depth + 1)
                } else {
                    Vec::new()
                };
                BookmarkNode { bookmark, children }
            })
            .collect()
    }
    Ok(build(&mut by_parent, None, 0))
}

/// Bookmarks (not folders) pointing at `url`.
pub fn find_by_url(conn: &Connection, url: &str) -> Result<Vec<Bookmark>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, parent_id, position, is_folder, title, url, created_at
         FROM bookmarks WHERE url = ?1 ORDER BY id",
    )?;
    let rows = stmt.query_map([url], row_to_bookmark)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub fn is_bookmarked(conn: &Connection, url: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM bookmarks WHERE url = ?1)")?
        .query_row([url], |r| r.get::<_, i64>(0))?
        != 0)
}

/// Case-insensitive search over titles and URLs.
pub fn search(conn: &Connection, text: &str, limit: u32) -> Result<Vec<Bookmark>> {
    let needle = crate::history::fold(text.trim());
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let pattern = format!("%{}%", crate::history::escape_like(&needle));
    let mut stmt = conn.prepare_cached(
        "SELECT id, parent_id, position, is_folder, title, url, created_at
         FROM bookmarks
         WHERE is_folder = 0 AND search_text LIKE ?1 ESCAPE '\\'
         ORDER BY created_at DESC LIMIT ?2",
    )?;
    let rows = stmt.query_map(params![pattern, limit], row_to_bookmark)?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Page only the bookmark manager. Keep legacy literal search and folder
/// positions intact. URL mode chooses the newest *matching* bookmark.
pub(super) fn search_window(
    conn: &Connection,
    text: &str,
    mode: &str,
    before: Option<(i64, i64)>,
    limit: usize,
) -> Result<Vec<Bookmark>> {
    let query = crate::history::fold(text.trim());
    if query.is_empty() {
        return Ok(Vec::new());
    }
    let pattern = format!("%{}%", crate::history::escape_like(&query));
    let (time, id) = before.unwrap_or((i64::MAX, i64::MAX));
    let mut stmt = if mode == "url" {
        conn.prepare_cached(
            "WITH matches AS (
                SELECT id, parent_id, position, is_folder, title, url, created_at, search_text,
                       row_number() OVER (PARTITION BY url ORDER BY created_at DESC, id DESC) AS rn
                FROM bookmarks WHERE is_folder = 0 AND search_text LIKE ?3 ESCAPE '\\'
             )
             SELECT id, parent_id, position, is_folder, title, url, created_at, search_text
             FROM matches WHERE rn = 1 AND (created_at, id) < (?1, ?2)
             ORDER BY created_at DESC, id DESC LIMIT ?4",
        )?
    } else {
        conn.prepare_cached(
            "SELECT id, parent_id, position, is_folder, title, url, created_at, search_text
             FROM bookmarks
             WHERE is_folder = 0 AND (created_at, id) < (?1, ?2)
               AND (?3 IS NULL OR search_text LIKE ?3 ESCAPE '\\')
             ORDER BY created_at DESC, id DESC LIMIT ?4",
        )?
    };
    let fuzzy = mode == "fuzzy";
    let max_rows = if fuzzy { -1i64 } else { limit as i64 };
    let mut rows = stmt.query(params![time, id, (!fuzzy).then_some(pattern), max_rows])?;
    let matches = crate::history::matches_folded(&query);
    let mut items = Vec::with_capacity(limit);
    while items.len() < limit {
        let Some(row) = rows.next()? else {
            break;
        };
        if !fuzzy || matches(row.get_ref(7)?.as_str().unwrap_or_default()) {
            items.push(row_to_bookmark(row)?);
        }
    }
    Ok(items)
}

pub fn count(conn: &Connection) -> Result<i64> {
    Ok(conn
        .prepare_cached("SELECT COUNT(*) FROM bookmarks WHERE is_folder = 0")?
        .query_row([], |r| r.get(0))?)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    fn conn() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    fn titles(conn: &Connection, parent: i64) -> Vec<String> {
        children(conn, parent)
            .unwrap()
            .into_iter()
            .map(|b| b.title)
            .collect()
    }

    #[test]
    fn appending_many_keeps_their_order_after_what_is_there() {
        let conn = conn();
        add(&conn, BAR_ID, "First", Some("https://first.example/"), None).unwrap();
        let long = "x".repeat(600);
        let ids = append(
            &conn,
            BAR_ID,
            &[
                NewBookmark {
                    title: "A",
                    url: Some("https://a.example/"),
                },
                NewBookmark {
                    title: "Folder",
                    url: None,
                },
                NewBookmark {
                    title: &long,
                    url: Some("https://long.example/"),
                },
            ],
        )
        .unwrap();
        assert_eq!(ids.len(), 3);
        let listed = children(&conn, BAR_ID).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|b| (b.position, b.is_folder, b.id))
                .collect::<Vec<_>>(),
            [
                (0, false, listed[0].id),
                (1, false, ids[0]),
                (2, true, ids[1]),
                (3, false, ids[2])
            ]
        );
        assert_eq!(listed[3].title.chars().count(), 512);
        // Found like any other bookmark.
        assert_eq!(search(&conn, "a.example", 10).unwrap().len(), 1);
        assert!(all_urls(&conn).unwrap().contains("https://long.example/"));
        assert_eq!(all_urls(&conn).unwrap().len(), 3);
        // Into the folder that was just made; an empty list is nothing.
        append(
            &conn,
            ids[1],
            &[NewBookmark {
                title: "Inside",
                url: Some("https://inside.example/"),
            }],
        )
        .unwrap();
        assert!(append(&conn, ids[1], &[]).unwrap().is_empty());
        assert_eq!(titles(&conn, ids[1]), ["Inside"]);

        // One address that cannot be bookmarked: none of the list is added.
        let refused = append(
            &conn,
            BAR_ID,
            &[
                NewBookmark {
                    title: "Fine",
                    url: Some("https://fine.example/"),
                },
                NewBookmark {
                    title: "Script",
                    url: Some("javascript:alert(1)"),
                },
            ],
        );
        assert!(matches!(refused, Err(BookmarkError::UrlNotAllowed)));
        assert_eq!(children(&conn, BAR_ID).unwrap().len(), 4);
        // A bookmark is not a folder to append to.
        let refused = append(
            &conn,
            ids[0],
            &[NewBookmark {
                title: "X",
                url: None,
            }],
        );
        assert!(matches!(refused, Err(BookmarkError::ParentNotFolder)));
    }

    #[test]
    fn add_and_order() {
        let conn = conn();
        add(&conn, BAR_ID, "A", Some("https://a.example/"), None).unwrap();
        add(&conn, BAR_ID, "C", Some("https://c.example/"), None).unwrap();
        add(&conn, BAR_ID, "B", Some("https://b.example/"), Some(1)).unwrap();
        add(&conn, BAR_ID, "First", Some("https://f.example/"), Some(-5)).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["First", "A", "B", "C"]);
        let positions: Vec<i64> = children(&conn, BAR_ID)
            .unwrap()
            .iter()
            .map(|b| b.position)
            .collect();
        assert_eq!(positions, [0, 1, 2, 3]);
    }

    #[test]
    fn rejects_script_urls_and_bad_parents() {
        let conn = conn();
        for url in [
            "javascript:alert(1)",
            " JavaScript:alert(1)",
            "data:text/html,x",
            "vbscript:x",
        ] {
            assert!(matches!(
                add(&conn, BAR_ID, "x", Some(url), None),
                Err(BookmarkError::UrlNotAllowed)
            ));
        }
        let leaf = add(&conn, BAR_ID, "leaf", Some("https://a.example/"), None).unwrap();
        assert!(matches!(
            add(&conn, leaf, "x", Some("https://b.example/"), None),
            Err(BookmarkError::ParentNotFolder)
        ));
        assert!(matches!(
            add(&conn, 9999, "x", Some("https://b.example/"), None),
            Err(BookmarkError::NotFound)
        ));
        assert!(matches!(
            update(&conn, leaf, None, Some("javascript:alert(1)")),
            Err(BookmarkError::UrlNotAllowed)
        ));
    }

    #[test]
    fn bookmark_scheme_matches_only_the_trimmed_ascii_prefix_within_the_byte_limit() {
        for url in [
            "\u{2003}HtTpS://example.org/путь",
            "HTTP://example.org/",
            "FiLe:///tmp/a",
            "VELOCITY://settings",
        ] {
            assert!(is_allowed_url(url), "{url}");
        }
        for url in ["hтtps://example.org/", "about:blank", "https:", ""] {
            assert!(!is_allowed_url(url), "{url}");
        }
        let base = "https://example.org/";
        let max = format!("{base}{}", "a".repeat(4096 - base.len()));
        assert!(is_allowed_url(&max));
        assert!(!is_allowed_url(&format!(" {max}")));
    }

    #[test]
    fn roots_are_protected() {
        let conn = conn();
        assert!(matches!(
            remove(&conn, BAR_ID),
            Err(BookmarkError::RootIsFixed)
        ));
        assert!(matches!(
            update(&conn, OTHER_ID, Some("x"), None),
            Err(BookmarkError::RootIsFixed)
        ));
        assert!(matches!(
            move_to(&conn, BAR_ID, OTHER_ID, None),
            Err(BookmarkError::RootIsFixed)
        ));
    }

    #[test]
    fn remove_folder_cascades_and_renumbers() {
        let conn = conn();
        add(&conn, BAR_ID, "A", Some("https://a.example/"), None).unwrap();
        let folder = add(&conn, BAR_ID, "Folder", None, None).unwrap();
        add(&conn, folder, "Inner", Some("https://i.example/"), None).unwrap();
        let sub = add(&conn, folder, "Sub", None, None).unwrap();
        add(&conn, sub, "Deep", Some("https://d.example/"), None).unwrap();
        add(&conn, BAR_ID, "Z", Some("https://z.example/"), None).unwrap();
        assert_eq!(count(&conn).unwrap(), 4);
        remove(&conn, folder).unwrap();
        assert_eq!(count(&conn).unwrap(), 2);
        assert_eq!(titles(&conn, BAR_ID), ["A", "Z"]);
        let positions: Vec<i64> = children(&conn, BAR_ID)
            .unwrap()
            .iter()
            .map(|b| b.position)
            .collect();
        assert_eq!(positions, [0, 1]);
    }

    #[test]
    fn move_between_and_within_folders() {
        let conn = conn();
        let a = add(&conn, BAR_ID, "A", Some("https://a.example/"), None).unwrap();
        let b = add(&conn, BAR_ID, "B", Some("https://b.example/"), None).unwrap();
        let c = add(&conn, BAR_ID, "C", Some("https://c.example/"), None).unwrap();
        move_to(&conn, c, BAR_ID, Some(0)).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["C", "A", "B"]);
        move_to(&conn, c, BAR_ID, None).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["A", "B", "C"]);
        move_to(&conn, a, OTHER_ID, None).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["B", "C"]);
        assert_eq!(titles(&conn, OTHER_ID), ["A"]);
        assert_eq!(get(&conn, b).unwrap().position, 0);
    }

    #[test]
    fn a_failure_partway_through_a_move_leaves_nothing_half_done() {
        let conn = conn();
        let folder_a = add(&conn, BAR_ID, "A", None, None).unwrap();
        let folder_b = add(&conn, BAR_ID, "B", None, None).unwrap();
        let moved = add(
            &conn,
            folder_a,
            "Moved",
            Some("https://moved.example/"),
            None,
        )
        .unwrap();
        add(
            &conn,
            folder_a,
            "Sibling",
            Some("https://sibling.example/"),
            None,
        )
        .unwrap();

        // Fails exactly the reattach step of move_to - the one after the
        // detach and the old folder's renumber have already run - the way
        // SQLITE_BUSY or a full disk could on a real move.
        conn.execute_batch(
            "CREATE TEMP TRIGGER sabotage_reattach BEFORE UPDATE ON bookmarks
             WHEN old.parent_id IS NULL AND new.parent_id IS NOT NULL
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(move_to(&conn, moved, folder_b, None).is_err());
        conn.execute_batch("DROP TRIGGER sabotage_reattach")
            .unwrap();

        // Nothing moved: the bookmark is still exactly where it was, not
        // orphaned with parent_id = NULL and invisible to tree()/children().
        let still = get(&conn, moved).unwrap();
        assert_eq!(still.parent_id, Some(folder_a));
        assert_eq!(still.position, 0);
        assert_eq!(titles(&conn, folder_a), ["Moved", "Sibling"]);
        assert_eq!(titles(&conn, folder_b), Vec::<String>::new());
    }

    #[test]
    fn cycles_are_refused() {
        let conn = conn();
        let outer = add(&conn, BAR_ID, "Outer", None, None).unwrap();
        let inner = add(&conn, outer, "Inner", None, None).unwrap();
        assert!(matches!(
            move_to(&conn, outer, inner, None),
            Err(BookmarkError::Cycle)
        ));
        assert!(matches!(
            move_to(&conn, outer, outer, None),
            Err(BookmarkError::Cycle)
        ));
        move_to(&conn, inner, BAR_ID, None).unwrap();
    }

    #[test]
    fn a_refused_move_keeps_the_old_name_too() {
        let mut conn = conn();
        let work = add(&conn, BAR_ID, "Work", None, None).unwrap();
        let sub = add(&conn, work, "Sub", None, None).unwrap();
        let deep = add(&conn, sub, "Deep", None, None).unwrap();
        // Renamed and put into a folder of its own: refused as a whole.
        for into in [work, sub, deep] {
            assert!(matches!(
                edit(&mut conn, work, Some("Job"), None, Some(into)),
                Err(BookmarkError::Cycle)
            ));
        }
        let kept = get(&conn, work).unwrap();
        assert_eq!(
            (kept.title.as_str(), kept.parent_id),
            ("Work", Some(BAR_ID))
        );

        // Allowed: the new name and the new place together.
        edit(&mut conn, sub, Some("Inner"), None, Some(OTHER_ID)).unwrap();
        let moved = get(&conn, sub).unwrap();
        assert_eq!(
            (moved.title.as_str(), moved.parent_id),
            ("Inner", Some(OTHER_ID))
        );
        assert_eq!(titles(&conn, OTHER_ID), ["Inner"]);
        assert_eq!(titles(&conn, sub), ["Deep"]);
        // The same folder: renamed only, kept in its place.
        let a = add(&conn, BAR_ID, "A", Some("https://a.example/"), None).unwrap();
        edit(
            &mut conn,
            a,
            Some("A2"),
            Some("https://a2.example/"),
            Some(BAR_ID),
        )
        .unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["Work", "A2"]);
        // A bad address is refused before anything moves.
        assert!(matches!(
            edit(
                &mut conn,
                a,
                Some("A3"),
                Some("javascript:alert(1)"),
                Some(OTHER_ID)
            ),
            Err(BookmarkError::UrlNotAllowed)
        ));
        assert_eq!(get(&conn, a).unwrap().title, "A2");
    }

    #[test]
    fn tree_structure() {
        let conn = conn();
        let folder = add(&conn, BAR_ID, "Folder", None, None).unwrap();
        add(&conn, folder, "Inner", Some("https://i.example/"), None).unwrap();
        add(&conn, OTHER_ID, "Other", Some("https://o.example/"), None).unwrap();
        let tree = tree(&conn).unwrap();
        assert_eq!(tree.len(), 2);
        assert_eq!(tree[0].bookmark.id, BAR_ID);
        assert_eq!(tree[0].children[0].bookmark.title, "Folder");
        assert_eq!(tree[0].children[0].children[0].bookmark.title, "Inner");
        assert_eq!(tree[1].children[0].bookmark.title, "Other");
        let json = serde_json::to_value(&tree).unwrap();
        assert_eq!(json[0]["children"][0]["title"], "Folder");
    }

    #[test]
    fn lookup_and_search() {
        let conn = conn();
        add(
            &conn,
            BAR_ID,
            "Rust Язык",
            Some("https://rust-lang.org/"),
            None,
        )
        .unwrap();
        add(
            &conn,
            OTHER_ID,
            "Rust again",
            Some("https://rust-lang.org/"),
            None,
        )
        .unwrap();
        assert!(is_bookmarked(&conn, "https://rust-lang.org/").unwrap());
        assert!(!is_bookmarked(&conn, "https://other.example/").unwrap());
        assert_eq!(
            find_by_url(&conn, "https://rust-lang.org/").unwrap().len(),
            2
        );
        assert_eq!(search(&conn, "язык", 10).unwrap().len(), 1);
        assert_eq!(search(&conn, "RUST-LANG", 10).unwrap().len(), 2);
        assert!(search(&conn, " ", 10).unwrap().is_empty());
    }

    #[test]
    fn update_changes_fields() {
        let conn = conn();
        let id = add(&conn, BAR_ID, "Old", Some("https://old.example/"), None).unwrap();
        update(&conn, id, Some("New"), None).unwrap();
        update(&conn, id, None, Some("https://new.example/")).unwrap();
        let b = get(&conn, id).unwrap();
        assert_eq!(
            (b.title.as_str(), b.url.as_deref()),
            ("New", Some("https://new.example/"))
        );
        assert_eq!(search(&conn, "new.example", 10).unwrap().len(), 1);
        assert_eq!(search(&conn, "old", 10).unwrap().len(), 0);
    }

    #[test]
    fn large_tree_preserves_order_and_nesting() {
        let conn = conn();
        let folder_titles: Vec<String> = (0..100).map(|i| format!("Folder {i:03}")).collect();
        let new_folders: Vec<NewBookmark<'_>> = folder_titles
            .iter()
            .map(|t| NewBookmark {
                title: t,
                url: None,
            })
            .collect();
        let folder_ids = append(&conn, BAR_ID, &new_folders).unwrap();
        let item_data: Vec<(String, String)> = (0..20)
            .map(|j| (format!("Item {j:02}"), format!("https://example.test/{j}")))
            .collect();
        let new_items: Vec<NewBookmark<'_>> = item_data
            .iter()
            .map(|(t, u)| NewBookmark {
                title: t,
                url: Some(u),
            })
            .collect();
        for &fid in &folder_ids {
            append(&conn, fid, &new_items).unwrap();
        }

        let roots = tree(&conn).unwrap();
        assert_eq!(roots.len(), 2);
        assert_eq!(roots[0].bookmark.id, BAR_ID);
        assert_eq!(roots[0].children.len(), 100);
        for (i, folder) in roots[0].children.iter().enumerate() {
            assert_eq!(folder.bookmark.title, format!("Folder {i:03}"));
            assert_eq!(folder.children.len(), 20);
            assert_eq!(folder.children[0].bookmark.title, "Item 00");
            assert_eq!(folder.children[19].bookmark.title, "Item 19");
        }
    }

    #[test]
    fn large_folder_add_remove_and_renumber_only_touch_shifted_rows() {
        let conn = conn();
        let data: Vec<(String, String)> = (0..2000)
            .map(|i| (format!("Mark {i:04}"), format!("https://marks.example/{i}")))
            .collect();
        let entries: Vec<NewBookmark<'_>> = data
            .iter()
            .map(|(t, u)| NewBookmark {
                title: t,
                url: Some(u),
            })
            .collect();
        let ids = append(&conn, BAR_ID, &entries).unwrap();
        assert_eq!(ids.len(), 2000);

        // Removing the last item touches 0 sibling positions during renumber.
        let before = conn.total_changes();
        remove(&conn, ids[1999]).unwrap();
        assert_eq!(
            conn.total_changes() - before,
            1,
            "removing the tail bookmark must only execute the DELETE"
        );

        // Removing the second-to-last touches only DELETE + 1 shifted row.
        let before = conn.total_changes();
        remove(&conn, ids[1997]).unwrap();
        assert_eq!(conn.total_changes() - before, 2);

        // Appending at the end executes only the INSERT, no position shift UPDATE.
        let before = conn.total_changes();
        let appended = add(
            &conn,
            BAR_ID,
            "Tail",
            Some("https://marks.example/tail"),
            None,
        )
        .unwrap();
        assert_eq!(conn.total_changes() - before, 1);

        let items = children(&conn, BAR_ID).unwrap();
        assert_eq!(items.len(), 1999);
        assert_eq!(items.last().unwrap().id, appended);
        for (idx, item) in items.iter().enumerate() {
            assert_eq!(item.position, idx as i64);
        }
    }

    #[test]
    fn move_to_clamps_positions_and_keeps_contiguous_order() {
        let conn = conn();
        let a = add(&conn, BAR_ID, "A", Some("https://a.example/"), None).unwrap();
        let b = add(&conn, BAR_ID, "B", Some("https://b.example/"), None).unwrap();
        let c = add(&conn, BAR_ID, "C", Some("https://c.example/"), None).unwrap();
        let d = add(&conn, BAR_ID, "D", Some("https://d.example/"), None).unwrap();

        move_to(&conn, d, BAR_ID, Some(-99)).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["D", "A", "B", "C"]);
        move_to(&conn, a, BAR_ID, Some(999)).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["D", "B", "C", "A"]);
        move_to(&conn, b, BAR_ID, Some(2)).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["D", "C", "B", "A"]);
        move_to(&conn, c, BAR_ID, Some(0)).unwrap();
        assert_eq!(titles(&conn, BAR_ID), ["C", "D", "B", "A"]);
        let positions: Vec<i64> = children(&conn, BAR_ID)
            .unwrap()
            .iter()
            .map(|row| row.position)
            .collect();
        assert_eq!(positions, [0, 1, 2, 3]);
    }

    #[test]
    fn append_rolls_back_all_entries_on_mid_batch_error() {
        let conn = conn();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_third_append BEFORE INSERT ON bookmarks
             WHEN NEW.url = 'https://fail.example/'
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        let entries = [
            NewBookmark {
                title: "One",
                url: Some("https://one.example/"),
            },
            NewBookmark {
                title: "Two",
                url: Some("https://two.example/"),
            },
            NewBookmark {
                title: "Boom",
                url: Some("https://fail.example/"),
            },
        ];
        assert!(append(&conn, BAR_ID, &entries).is_err());
        assert_eq!(count(&conn).unwrap(), 0);
        assert!(children(&conn, BAR_ID).unwrap().is_empty());
    }

    #[test]
    fn edit_rolls_back_rename_when_target_parent_is_invalid() {
        let mut conn = conn();
        let leaf = add(&conn, BAR_ID, "Leaf", Some("https://leaf.example/"), None).unwrap();
        assert!(matches!(
            edit(&mut conn, leaf, Some("Renamed"), None, Some(leaf)),
            Err(BookmarkError::ParentNotFolder)
        ));
        assert!(matches!(
            edit(&mut conn, leaf, Some("Renamed"), None, Some(99_999)),
            Err(BookmarkError::NotFound)
        ));
        assert_eq!(get(&conn, leaf).unwrap().title, "Leaf");
    }

    #[test]
    fn remove_rolls_back_delete_when_renumber_fails() {
        let conn = conn();
        let first = add(&conn, BAR_ID, "First", Some("https://first.example/"), None).unwrap();
        add(
            &conn,
            BAR_ID,
            "Second",
            Some("https://second.example/"),
            None,
        )
        .unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_bm_renumber BEFORE UPDATE ON bookmarks
             BEGIN SELECT RAISE(ABORT, 'simulated renumber failure'); END;",
        )
        .unwrap();
        assert!(remove(&conn, first).is_err());
        assert_eq!(titles(&conn, BAR_ID), ["First", "Second"]);
    }

    #[test]
    fn search_escapes_wildcards_and_folds_cyrillic_yo() {
        let conn = conn();
        add(
            &conn,
            BAR_ID,
            "Ёлка 100%_ok",
            Some("https://example.org/tree"),
            None,
        )
        .unwrap();
        add(
            &conn,
            BAR_ID,
            "Other item",
            Some("https://example.org/other"),
            None,
        )
        .unwrap();
        assert_eq!(search(&conn, "елка", 10).unwrap().len(), 1);
        assert_eq!(search(&conn, "%_ok", 10).unwrap().len(), 1);
        assert_eq!(search(&conn, "100%", 10).unwrap().len(), 1);
        assert!(search(&conn, "___", 10).unwrap().is_empty());
    }

    #[test]
    fn move_to_same_parent_is_minimal_and_noop_when_unchanged() {
        let conn = conn();
        let data: Vec<(String, String)> = (0..500)
            .map(|i| (format!("M{i:03}"), format!("https://m.example/{i}")))
            .collect();
        let entries: Vec<NewBookmark<'_>> = data
            .iter()
            .map(|(t, u)| NewBookmark {
                title: t,
                url: Some(u),
            })
            .collect();
        let ids = append(&conn, BAR_ID, &entries).unwrap();

        // Moving to the same slot performs zero writes.
        let before = conn.total_changes();
        move_to(&conn, ids[10], BAR_ID, Some(10)).unwrap();
        assert_eq!(conn.total_changes(), before);

        // Moving the last item with None performs zero writes.
        move_to(&conn, ids[499], BAR_ID, None).unwrap();
        assert_eq!(conn.total_changes(), before);

        // Adjacent swap touches only the 2 swapped rows (not all 500).
        move_to(&conn, ids[10], BAR_ID, Some(11)).unwrap();
        assert_eq!(conn.total_changes() - before, 2);

        // Moving from index 2 to 5 touches only indices 2..=5 (4 rows).
        let before_shift = conn.total_changes();
        move_to(&conn, ids[2], BAR_ID, Some(5)).unwrap();
        assert_eq!(conn.total_changes() - before_shift, 4);

        let items = children(&conn, BAR_ID).unwrap();
        assert_eq!(items.len(), 500);
        assert_eq!(items[5].id, ids[2]);
        assert_eq!(items[10].id, ids[11]);
        assert_eq!(items[11].id, ids[10]);
        for (idx, item) in items.iter().enumerate() {
            assert_eq!(item.position, idx as i64);
        }

        // Cross-parent append to tail does not run a shift update.
        let other = add(
            &conn,
            OTHER_ID,
            "Existing",
            Some("https://o.example/"),
            None,
        )
        .unwrap();
        let before_cross = conn.total_changes();
        move_to(&conn, ids[499], OTHER_ID, None).unwrap();
        // detach (1) + reattach (1); BAR_ID tail removal shifts 0 rows, OTHER_ID append shifts 0 rows.
        assert_eq!(conn.total_changes() - before_cross, 2);
        assert_eq!(
            children(&conn, OTHER_ID)
                .unwrap()
                .iter()
                .map(|b| (b.id, b.position))
                .collect::<Vec<_>>(),
            [(other, 0), (ids[499], 1)]
        );
    }

    #[test]
    fn move_to_repairs_non_contiguous_positions_on_same_parent_move() {
        let conn = conn();
        let a = add(&conn, BAR_ID, "A", Some("https://a.example/"), None).unwrap();
        let b = add(&conn, BAR_ID, "B", Some("https://b.example/"), None).unwrap();
        let c = add(&conn, BAR_ID, "C", Some("https://c.example/"), None).unwrap();
        conn.execute_batch(&format!(
            "UPDATE bookmarks SET position = 10 WHERE id = {a};
             UPDATE bookmarks SET position = 10 WHERE id = {b};
             UPDATE bookmarks SET position = 99 WHERE id = {c};"
        ))
        .unwrap();
        // Even with target == from, non-contiguous positions are normalized to 0..3.
        move_to(&conn, b, BAR_ID, Some(1)).unwrap();
        let listed = children(&conn, BAR_ID).unwrap();
        assert_eq!(
            listed
                .iter()
                .map(|row| (row.id, row.position))
                .collect::<Vec<_>>(),
            [(a, 0), (b, 1), (c, 2)]
        );
    }

    #[test]
    fn move_to_rejects_corrupt_cycle_on_cross_parent_move() {
        let conn = conn();
        let a = add(&conn, BAR_ID, "A", None, None).unwrap();
        let b = add(&conn, a, "B", None, None).unwrap();
        let c = add(&conn, OTHER_ID, "C", None, None).unwrap();
        // Inject a corrupt parent cycle between a and b, then attempt moving c under b.
        conn.execute("UPDATE bookmarks SET parent_id = ?2 WHERE id = ?1", [a, b])
            .unwrap();
        assert!(matches!(
            move_to(&conn, c, b, None),
            Err(BookmarkError::Cycle)
        ));
    }

    #[test]
    fn remove_with_snapshot_and_restore_preserves_nested_subtree_and_order() {
        let conn = conn();
        let first = add(&conn, BAR_ID, "First", Some("https://first.example"), None).unwrap();
        let folder = add(&conn, BAR_ID, "Folder", None, None).unwrap();
        let child = add(&conn, folder, "Child", Some("https://child.example"), None).unwrap();
        let sub = add(&conn, folder, "Sub", None, None).unwrap();
        let leaf = add(&conn, sub, "Leaf", Some("https://leaf.example"), None).unwrap();
        let last = add(&conn, BAR_ID, "Last", Some("https://last.example"), None).unwrap();
        assert!(child > 0 && leaf > 0);

        let snap = remove_with_snapshot(&conn, folder).unwrap();
        assert_eq!(snap.parent_id, BAR_ID);
        assert_eq!(snap.position, 1);
        assert_eq!(snap.entries.len(), 4);
        assert_eq!(children(&conn, BAR_ID).unwrap().len(), 2);

        let restored = restore_snapshot(&conn, &snap).unwrap();
        let bar = children(&conn, BAR_ID).unwrap();
        assert_eq!(
            bar.iter().map(|b| b.id).collect::<Vec<_>>(),
            vec![first, restored, last]
        );
        let restored_children = children(&conn, restored).unwrap();
        assert_eq!(restored_children.len(), 2);
        assert_eq!(restored_children[0].title, "Child");
        assert_eq!(restored_children[1].title, "Sub");
        let sub_children = children(&conn, restored_children[1].id).unwrap();
        assert_eq!(sub_children.len(), 1);
        assert_eq!(sub_children[0].title, "Leaf");
        assert_eq!(sub_children[0].url.as_deref(), Some("https://leaf.example"));
    }

    #[test]
    fn is_allowed_url_rejects_control_chars_and_append_guards_title_and_errors() {
        for bad in [
            "https://a.example/\0x",
            "https://a.example/\r\nX: 1",
            "https://a.example/\tpath",
            "https://a.example/\x7f",
        ] {
            assert!(!is_allowed_url(bad), "{bad:?}");
        }
        let conn = conn();
        let multibyte_title = "Ж".repeat(600);
        let id = add(
            &conn,
            BAR_ID,
            &multibyte_title,
            Some("https://safe.example/"),
            None,
        )
        .unwrap();
        assert_eq!(get(&conn, id).unwrap().title.chars().count(), 512);
        assert!(matches!(
            update(
                &conn,
                id,
                Some("Renamed"),
                Some("https://bad.example/\nbad")
            ),
            Err(BookmarkError::UrlNotAllowed)
        ));
        assert_eq!(get(&conn, id).unwrap().title.chars().count(), 512);
        assert_eq!(
            get(&conn, id).unwrap().url.as_deref(),
            Some("https://safe.example/")
        );
    }

    #[test]
    fn sort_folder_keeps_folders_first_and_handles_orders() {
        let conn = conn();
        let a = add(&conn, BAR_ID, "Zeta", Some("https://a.example"), None).unwrap();
        let b = add(&conn, BAR_ID, "Alpha", Some("https://z.example"), None).unwrap();
        let f = add(&conn, BAR_ID, "Work", None, None).unwrap();
        let changed = sort_folder(&conn, BAR_ID, SortOrder::NameAsc).unwrap();
        assert!(changed > 0);
        assert_eq!(
            children(&conn, BAR_ID)
                .unwrap()
                .iter()
                .map(|x| x.id)
                .collect::<Vec<_>>(),
            vec![f, b, a]
        );
        sort_folder(&conn, BAR_ID, SortOrder::NameDesc).unwrap();
        assert_eq!(
            children(&conn, BAR_ID)
                .unwrap()
                .iter()
                .map(|x| x.id)
                .collect::<Vec<_>>(),
            vec![f, a, b]
        );
        sort_folder(&conn, BAR_ID, SortOrder::Url).unwrap();
        assert_eq!(
            children(&conn, BAR_ID)
                .unwrap()
                .iter()
                .map(|x| x.id)
                .collect::<Vec<_>>(),
            vec![f, a, b]
        );
    }

    #[test]
    fn find_duplicates_and_remove_many_respect_roots_and_keep_bar() {
        let conn = conn();
        let f = add(&conn, OTHER_ID, "Archive", None, None).unwrap();
        let old = add(&conn, f, "Old", Some("https://Example.COM/"), None).unwrap();
        let bar = add(&conn, BAR_ID, "Bar", Some("https://example.com"), None).unwrap();
        let _unique = add(&conn, BAR_ID, "Unique", Some("https://other.example"), None).unwrap();

        let groups_oldest = find_duplicates(&conn, false).unwrap();
        assert_eq!(groups_oldest.len(), 1);
        assert_eq!(groups_oldest[0].keep_id, old);
        assert_eq!(groups_oldest[0].items.len(), 2);

        let groups_bar = find_duplicates(&conn, true).unwrap();
        assert_eq!(groups_bar[0].keep_id, bar);

        // Root IDs and missing IDs must be safely ignored.
        let removed = remove_many(&conn, &[BAR_ID, OTHER_ID, 999_999, old, old]).unwrap();
        assert_eq!(removed, 1);
        assert!(find_duplicates(&conn, false).unwrap().is_empty());
        assert!(get(&conn, bar).is_ok());
        assert!(get(&conn, BAR_ID).is_ok());
    }
}
