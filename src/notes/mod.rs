//! Notes: text the user kept from pages ("To notes" in the bar of a
//! selection), with the address and title of the page it came from.

use rusqlite::{params, Connection};
use serde::Serialize;

use crate::storage::Result;

/// The longest note kept, in characters (a selection is cut before this).
pub const MAX_TEXT: usize = 10_000;
/// The most notes kept: the oldest go when there are more.
pub const MAX_NOTES: i64 = 1000;
/// The most notes listed at once.
pub const LIST_LIMIT: i64 = 200;

#[derive(Serialize, Debug, Clone, PartialEq)]
pub struct Note {
    pub id: i64,
    pub text: String,
    pub url: String,
    pub title: String,
    pub created_at: i64,
}

/// Keeps a note; returns its id, or `None` when there is no text.
pub fn add(
    conn: &Connection,
    text: &str,
    url: &str,
    title: &str,
    now_ms: i64,
) -> Result<Option<i64>> {
    let text = text.trim();
    if text.is_empty() {
        return Ok(None);
    }
    let text: String = text.chars().take(MAX_TEXT).collect();
    let url: String = url.chars().take(4096).collect();
    let title: String = title.chars().take(500).collect();
    conn.execute_batch("SAVEPOINT note_add")?;
    let outcome = (|| -> Result<i64> {
        conn.prepare_cached(
            "INSERT INTO notes (text, url, title, created_at) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![text, url, title, now_ms])?;
        let id = conn.last_insert_rowid();
        conn.prepare_cached(
            "DELETE FROM notes WHERE id IN (
                SELECT id FROM notes ORDER BY created_at DESC, id DESC LIMIT -1 OFFSET ?1
             )",
        )?
        .execute([MAX_NOTES])?;
        Ok(id)
    })();
    match outcome {
        Ok(id) => {
            if let Err(err) = conn.execute_batch("RELEASE note_add") {
                let _ = conn.execute_batch("ROLLBACK TO note_add; RELEASE note_add");
                return Err(err.into());
            }
            Ok(Some(id))
        }
        Err(err) => {
            let _ = conn.execute_batch("ROLLBACK TO note_add; RELEASE note_add");
            Err(err)
        }
    }
}

/// The newest notes first.
pub fn list(conn: &Connection) -> Result<Vec<Note>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, text, url, title, created_at FROM notes ORDER BY created_at DESC, id DESC LIMIT ?1",
    )?;
    let rows = stmt.query_map([LIST_LIMIT], |row| {
        Ok(Note {
            id: row.get(0)?,
            text: row.get(1)?,
            url: row.get(2)?,
            title: row.get(3)?,
            created_at: row.get(4)?,
        })
    })?;
    Ok(rows.collect::<std::result::Result<Vec<_>, _>>()?)
}

/// Removes a note; whether there was one.
pub fn delete(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached("DELETE FROM notes WHERE id = ?1")?
        .execute([id])?
        > 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn db() -> Connection {
        let mut conn = Connection::open_in_memory().unwrap();
        crate::storage::migrations::migrate(&mut conn, &crate::storage::migrations::PROFILE_SCHEMA)
            .unwrap();
        conn
    }

    #[test]
    fn notes_are_kept_newest_first_and_removed() {
        let conn = db();
        let first = add(&conn, "  first  ", "https://a.example/", "A", 1)
            .unwrap()
            .unwrap();
        let second = add(&conn, "second", "", "", 2).unwrap().unwrap();
        let notes = list(&conn).unwrap();
        assert_eq!(
            notes.iter().map(|n| n.id).collect::<Vec<_>>(),
            vec![second, first]
        );
        assert_eq!(notes[1].text, "first");
        assert_eq!(notes[1].url, "https://a.example/");
        assert!(delete(&conn, first).unwrap());
        assert!(!delete(&conn, first).unwrap());
        assert_eq!(list(&conn).unwrap().len(), 1);
    }

    #[test]
    fn empty_text_is_no_note_and_long_text_is_cut() {
        let conn = db();
        assert_eq!(add(&conn, "   \n ", "u", "t", 1).unwrap(), None);
        let long = "ж".repeat(MAX_TEXT + 50);
        add(&conn, &long, "", "", 1).unwrap().unwrap();
        assert_eq!(list(&conn).unwrap()[0].text.chars().count(), MAX_TEXT);
    }

    #[test]
    fn only_the_newest_notes_are_kept() {
        let conn = db();
        for n in 0..(MAX_NOTES + 5) {
            add(&conn, &format!("n{n}"), "", "", n).unwrap();
        }
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, MAX_NOTES);
        assert_eq!(list(&conn).unwrap()[0].text, format!("n{}", MAX_NOTES + 4));
    }

    #[test]
    fn add_is_atomic_when_retention_delete_fails() {
        let conn = db();
        for n in 0..MAX_NOTES {
            add(&conn, &format!("seed-{n}"), "", "", n).unwrap();
        }
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_note_prune BEFORE DELETE ON notes
             BEGIN SELECT RAISE(ABORT, 'simulated prune failure'); END;",
        )
        .unwrap();
        assert!(add(&conn, "hello", "https://a.example/", "A", MAX_NOTES + 1).is_err());
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, MAX_NOTES);
        assert!(list(&conn).unwrap().iter().all(|n| n.text != "hello"));
    }

    #[test]
    fn add_caps_url_and_title_on_multibyte_boundaries_and_orders_same_ms() {
        let conn = db();
        let long_url = format!("https://example.org/{}", "я".repeat(4200));
        let long_title = "Ж".repeat(600);
        let first = add(&conn, "one", &long_url, &long_title, 100)
            .unwrap()
            .unwrap();
        let second = add(&conn, "two", "https://example.org/", "Two", 100)
            .unwrap()
            .unwrap();
        let notes = list(&conn).unwrap();
        assert_eq!(notes[0].id, second);
        assert_eq!(notes[1].id, first);
        assert_eq!(notes[1].url.chars().count(), 4096);
        assert_eq!(notes[1].title.chars().count(), 500);
    }

    #[test]
    fn list_caps_at_list_limit_and_handles_missing_delete() {
        let conn = db();
        assert!(!delete(&conn, 12345).unwrap());
        assert!(list(&conn).unwrap().is_empty());
        for i in 0..(LIST_LIMIT + 15) {
            add(&conn, &format!("note-{i}"), "", "", 50).unwrap();
        }
        let listed = list(&conn).unwrap();
        assert_eq!(listed.len() as i64, LIST_LIMIT);
        assert!(listed.windows(2).all(|w| w[0].id > w[1].id));
        assert_eq!(listed[0].text, format!("note-{}", LIST_LIMIT + 14));
    }

    #[test]
    fn add_with_full_retention_only_prunes_oldest_same_ms_tie() {
        let conn = db();
        let mut first_id = 0;
        for i in 0..MAX_NOTES {
            let id = add(&conn, &format!("same-{i}"), "", "", 777)
                .unwrap()
                .unwrap();
            if i == 0 {
                first_id = id;
            }
        }
        let newest = add(&conn, "overflow", "", "", 777).unwrap().unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM notes", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, MAX_NOTES);
        let has_first: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM notes WHERE id = ?1",
                [first_id],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(has_first, 0);
        assert_eq!(list(&conn).unwrap()[0].id, newest);
    }
}
