//! Browsing history: recording visits, searching, address-bar suggestions and
//! deletion.
//!
//! Two tables: `history_urls` (one row per distinct URL with aggregate
//! counters) and `history_visits` (one row per visit). Nothing is recorded
//! for private windows or internal pages - callers gate on [`should_record`].

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::storage::Result;

/// How a visit came about. Typed visits weigh more in suggestions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i64)]
pub enum Transition {
    Link = 0,
    Typed = 1,
    Reload = 2,
    Restore = 3,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct HistoryUrl {
    pub id: i64,
    pub url: String,
    pub title: String,
    pub host: String,
    pub visit_count: i64,
    pub typed_count: i64,
    pub last_visit: i64,
}

#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Visit {
    pub visit_id: i64,
    pub url_id: i64,
    pub url: String,
    pub title: String,
    pub host: String,
    pub visit_time: i64,
}

/// An address-bar suggestion drawn from history.
#[derive(Serialize, Clone, Debug, PartialEq)]
pub struct Suggestion {
    pub url: String,
    pub title: String,
    pub score: f64,
    /// True when the typed text is a prefix of the URL's host (after an
    /// optional scheme and `www.`), which makes it a candidate for inline
    /// completion.
    pub host_prefix_match: bool,
}

/// Only regular web pages are recorded.
pub fn should_record(url: &str) -> bool {
    use crate::navigation::internal::{classify_origin, OriginKind, UrlFlavor};
    (url.starts_with("http://") || url.starts_with("https://"))
        && url.len() <= 2048
        // The browser's own pages are https://<protocol>.localhost on Windows.
        && classify_origin(UrlFlavor::HttpsLocalhost, url) == OriginKind::Web
}

fn search_text(url: &str, title: &str) -> String {
    let mut text = String::with_capacity(url.len() + title.len() + 1);
    text.push_str(&url.to_lowercase());
    text.push(' ');
    text.push_str(&title.to_lowercase());
    text
}

/// Escapes `%`, `_` and `\` for use inside a LIKE pattern with `ESCAPE '\'`.
pub fn escape_like(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 4);
    for c in text.chars() {
        if matches!(c, '%' | '_' | '\\') {
            out.push('\\');
        }
        out.push(c);
    }
    out
}

/// Records a visit and returns the URL row id.
pub fn record_visit(
    conn: &Connection,
    url: &str,
    title: &str,
    time_ms: i64,
    transition: Transition,
) -> Result<i64> {
    let host = crate::navigation::host_of(url);
    let typed = i64::from(transition == Transition::Typed);
    // Reloads refresh the timestamp but do not inflate the visit count.
    let counted = i64::from(transition != Transition::Reload);
    let url_id: i64 = conn
        .prepare_cached(
            "INSERT INTO history_urls (url, title, host, search_text, visit_count, typed_count, last_visit)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT(url) DO UPDATE SET
                 title = CASE WHEN excluded.title != '' THEN excluded.title ELSE title END,
                 search_text = CASE WHEN excluded.title != '' THEN excluded.search_text ELSE search_text END,
                 visit_count = visit_count + excluded.visit_count,
                 typed_count = typed_count + excluded.typed_count,
                 last_visit = MAX(last_visit, excluded.last_visit)
             RETURNING id",
        )?
        .query_row(
            params![url, title, host, search_text(url, title), counted, typed, time_ms],
            |row| row.get(0),
        )?;
    if counted == 1 {
        conn.prepare_cached(
            "INSERT INTO history_visits (url_id, visit_time, transition) VALUES (?1, ?2, ?3)",
        )?
        .execute(params![url_id, time_ms, transition as i64])?;
    }
    Ok(url_id)
}

/// Updates the title of an already recorded URL (titles arrive after the
/// navigation commits).
pub fn update_title(conn: &Connection, url: &str, title: &str) -> Result<()> {
    if title.is_empty() {
        return Ok(());
    }
    conn.prepare_cached("UPDATE history_urls SET title = ?2, search_text = ?3 WHERE url = ?1")?
        .execute(params![url, title, search_text(url, title)])?;
    Ok(())
}

/// Visits for the history page, newest first. `text` filters by URL/title
/// (every whitespace-separated word must match); `before_ms` pages backwards.
pub fn query_visits(
    conn: &Connection,
    text: &str,
    before_ms: Option<i64>,
    limit: u32,
) -> Result<Vec<Visit>> {
    let words: Vec<String> = text
        .split_whitespace()
        .map(|w| format!("%{}%", escape_like(&w.to_lowercase())))
        .take(8)
        .collect();
    let mut sql = String::from(
        "SELECT v.id, u.id, u.url, u.title, u.host, v.visit_time
         FROM history_visits v JOIN history_urls u ON u.id = v.url_id
         WHERE v.visit_time < ?1",
    );
    for i in 0..words.len() {
        sql.push_str(&format!(" AND u.search_text LIKE ?{} ESCAPE '\\'", i + 3));
    }
    sql.push_str(" ORDER BY v.visit_time DESC, v.id DESC LIMIT ?2");
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut values: Vec<rusqlite::types::Value> = vec![
        before_ms.unwrap_or(i64::MAX).into(),
        i64::from(limit.min(1000)).into(),
    ];
    values.extend(words.into_iter().map(rusqlite::types::Value::from));
    let rows = stmt.query_map(rusqlite::params_from_iter(values), |row| {
        Ok(Visit {
            visit_id: row.get(0)?,
            url_id: row.get(1)?,
            url: row.get(2)?,
            title: row.get(3)?,
            host: row.get(4)?,
            visit_time: row.get(5)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Strips the scheme and a leading `www.` for prefix matching.
fn strip_url_prefix(url: &str) -> &str {
    let rest = url
        .strip_prefix("https://")
        .or_else(|| url.strip_prefix("http://"))
        .unwrap_or(url);
    rest.strip_prefix("www.").unwrap_or(rest)
}

fn recency_weight(age_ms: i64) -> f64 {
    const DAY: i64 = 86_400_000;
    match age_ms {
        a if a < 4 * DAY => 1.0,
        a if a < 14 * DAY => 0.7,
        a if a < 31 * DAY => 0.5,
        a if a < 90 * DAY => 0.3,
        _ => 0.1,
    }
}

/// Address-bar suggestions for `text`, best first.
pub fn suggest(
    conn: &Connection,
    text: &str,
    now_ms: i64,
    limit: usize,
) -> Result<Vec<Suggestion>> {
    let needle = text.trim().to_lowercase();
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let words: Vec<&str> = needle.split_whitespace().collect();
    let pattern = format!("%{}%", escape_like(words[0]));
    let mut stmt = conn.prepare_cached(
        "SELECT url, title, search_text, visit_count, typed_count, last_visit
         FROM history_urls
         WHERE search_text LIKE ?1 ESCAPE '\\'
         ORDER BY (visit_count + typed_count * 2) DESC, last_visit DESC
         LIMIT 400",
    )?;
    let rows = stmt.query_map([&pattern], |row| {
        Ok((
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
            row.get::<_, i64>(3)?,
            row.get::<_, i64>(4)?,
            row.get::<_, i64>(5)?,
        ))
    })?;
    let typed_prefix = strip_url_prefix(&needle).to_string();
    let mut suggestions = Vec::new();
    for row in rows {
        let (url, title, haystack, visits, typed, last_visit) = row?;
        if !words[1..].iter().all(|w| haystack.contains(w)) {
            continue;
        }
        let url_lower = url.to_lowercase();
        let stripped = strip_url_prefix(&url_lower);
        let host_prefix_match =
            words.len() == 1 && !typed_prefix.is_empty() && stripped.starts_with(&typed_prefix);
        let frequency = (visits as f64 + 2.0 * typed as f64).max(1.0);
        let mut score = frequency.ln_1p() * 10.0 * recency_weight(now_ms - last_visit);
        if host_prefix_match {
            score += 50.0;
            // Prefer the site root over deep pages for a host prefix.
            let path_len = stripped.find('/').map_or(0, |i| stripped.len() - i);
            score -= (path_len as f64).min(20.0);
        } else if url_lower.contains(&needle) {
            score += 5.0;
        }
        suggestions.push(Suggestion {
            url,
            title,
            score,
            host_prefix_match,
        });
    }
    suggestions.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
    });
    suggestions.truncate(limit);
    Ok(suggestions)
}

/// Most visited sites (one entry per host) for the new tab page. Each entry
/// links to the host's most visited URL and carries the host's totals.
pub fn top_sites(conn: &Connection, limit: u32) -> Result<Vec<HistoryUrl>> {
    let mut stmt = conn.prepare_cached(
        "SELECT u.id, u.url, u.title, u.host, g.visits, g.typed, g.recent
         FROM (SELECT host,
                      SUM(visit_count) AS visits,
                      SUM(typed_count) AS typed,
                      MAX(last_visit) AS recent,
                      SUM(visit_count + typed_count * 2) AS weight
               FROM history_urls
               WHERE host != ''
               GROUP BY host
               ORDER BY weight DESC, recent DESC
               LIMIT ?1) g
         JOIN history_urls u ON u.id = (
               SELECT id FROM history_urls
               WHERE host = g.host
               ORDER BY (visit_count + typed_count * 2) DESC, last_visit DESC
               LIMIT 1)
         ORDER BY g.weight DESC, g.recent DESC",
    )?;
    let rows = stmt.query_map([limit], |row| {
        Ok(HistoryUrl {
            id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            host: row.get(3)?,
            visit_count: row.get(4)?,
            typed_count: row.get(5)?,
            last_visit: row.get(6)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Recomputes the aggregate counters of URLs after visits were deleted and
/// drops URLs that have no visits left.
fn repair_after_visit_deletion(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        "DELETE FROM history_urls
             WHERE NOT EXISTS (SELECT 1 FROM history_visits v WHERE v.url_id = history_urls.id);
         UPDATE history_urls SET
             visit_count = (SELECT COUNT(*) FROM history_visits v WHERE v.url_id = history_urls.id),
             last_visit = (SELECT MAX(visit_time) FROM history_visits v WHERE v.url_id = history_urls.id),
             typed_count = (SELECT COUNT(*) FROM history_visits v
                            WHERE v.url_id = history_urls.id AND v.transition = 1);",
    )?;
    Ok(())
}

/// Deletes one visit.
pub fn delete_visit(conn: &mut Connection, visit_id: i64) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM history_visits WHERE id = ?1", [visit_id])?;
    repair_after_visit_deletion(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Deletes a URL and all of its visits.
pub fn delete_url(conn: &Connection, url_id: i64) -> Result<()> {
    conn.execute("DELETE FROM history_urls WHERE id = ?1", [url_id])?;
    Ok(())
}

/// Deletes all visits with `from_ms <= visit_time < to_ms`. Returns how many
/// visits were removed.
pub fn delete_range(conn: &mut Connection, from_ms: i64, to_ms: i64) -> Result<usize> {
    let tx = conn.transaction()?;
    let removed = tx.execute(
        "DELETE FROM history_visits WHERE visit_time >= ?1 AND visit_time < ?2",
        params![from_ms, to_ms],
    )?;
    repair_after_visit_deletion(&tx)?;
    tx.commit()?;
    Ok(removed)
}

/// Deletes everything - the visits, and what else tells where the user has
/// been: the list of closed tabs, the session of the previous run (kept for
/// "restore previous tabs") and the icons of sites, except those of
/// bookmarked sites, which the bookmarks still show. The session of the
/// current run stays: those tabs are open.
pub fn clear(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    tx.execute("DELETE FROM history_visits", [])?;
    tx.execute("DELETE FROM history_urls", [])?;
    tx.execute("DELETE FROM closed_tabs", [])?;
    tx.execute("DELETE FROM sessions WHERE kind = 'previous'", [])?;
    let kept = bookmarked_hosts(&tx)?;
    let hosts: Vec<String> = {
        let mut stmt = tx.prepare("SELECT host FROM favicons")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for host in hosts.iter().filter(|host| !kept.contains(*host)) {
        tx.execute("DELETE FROM favicons WHERE host = ?1", [host])?;
    }
    tx.commit()?;
    Ok(())
}

/// Hosts of all bookmarked addresses.
pub fn bookmarked_hosts(conn: &Connection) -> Result<std::collections::HashSet<String>> {
    let mut stmt = conn.prepare("SELECT url FROM bookmarks WHERE url IS NOT NULL")?;
    let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
    let mut hosts = std::collections::HashSet::new();
    for url in rows {
        let host = crate::navigation::host_of(&url?);
        if !host.is_empty() {
            hosts.insert(host);
        }
    }
    Ok(hosts)
}

/// Number of distinct URLs and of visits.
pub fn counts(conn: &Connection) -> Result<(i64, i64)> {
    let urls = conn.query_row("SELECT COUNT(*) FROM history_urls", [], |r| r.get(0))?;
    let visits = conn.query_row("SELECT COUNT(*) FROM history_visits", [], |r| r.get(0))?;
    Ok((urls, visits))
}

pub fn find_url(conn: &Connection, url: &str) -> Result<Option<HistoryUrl>> {
    conn.prepare_cached(
        "SELECT id, url, title, host, visit_count, typed_count, last_visit
         FROM history_urls WHERE url = ?1",
    )?
    .query_row([url], |row| {
        Ok(HistoryUrl {
            id: row.get(0)?,
            url: row.get(1)?,
            title: row.get(2)?,
            host: row.get(3)?,
            visit_count: row.get(4)?,
            typed_count: row.get(5)?,
            last_visit: row.get(6)?,
        })
    })
    .optional()
    .map_err(Into::into)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};

    const DAY: i64 = 86_400_000;

    fn conn() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    #[test]
    fn records_only_web_pages() {
        assert!(should_record("https://example.com/"));
        assert!(should_record("http://example.com/"));
        assert!(!should_record("velocity://settings"));
        assert!(!should_record("about:blank"));
        assert!(!should_record("file:///C:/secret.txt"));
        assert!(!should_record(
            "https://velocity-internal.localhost/pages/x.html"
        ));
        assert!(!should_record("https://velocity-ui.localhost/chrome.html"));
        assert!(!should_record(&format!(
            "https://example.com/{}",
            "a".repeat(3000)
        )));
    }

    #[test]
    fn visit_counters() {
        let conn = conn();
        let url = "https://example.com/";
        let id = record_visit(&conn, url, "Example", 1000, Transition::Typed).unwrap();
        assert_eq!(
            record_visit(&conn, url, "", 2000, Transition::Link).unwrap(),
            id
        );
        record_visit(&conn, url, "Example Domain", 3000, Transition::Reload).unwrap();
        let row = find_url(&conn, url).unwrap().unwrap();
        assert_eq!(row.visit_count, 2, "reloads do not count as visits");
        assert_eq!(row.typed_count, 1);
        assert_eq!(row.last_visit, 3000);
        assert_eq!(row.title, "Example Domain");
        assert_eq!(row.host, "example.com");
        assert_eq!(counts(&conn).unwrap(), (1, 2));
    }

    #[test]
    fn empty_title_does_not_erase_existing() {
        let conn = conn();
        record_visit(&conn, "https://a.example/", "Title", 1, Transition::Link).unwrap();
        record_visit(&conn, "https://a.example/", "", 2, Transition::Link).unwrap();
        update_title(&conn, "https://a.example/", "").unwrap();
        assert_eq!(
            find_url(&conn, "https://a.example/")
                .unwrap()
                .unwrap()
                .title,
            "Title"
        );
        update_title(&conn, "https://a.example/", "New").unwrap();
        assert_eq!(
            find_url(&conn, "https://a.example/")
                .unwrap()
                .unwrap()
                .title,
            "New"
        );
    }

    #[test]
    fn query_filters_and_pages() {
        let conn = conn();
        for i in 0..30 {
            record_visit(
                &conn,
                &format!("https://site.example/page{i}"),
                &format!("Page {i}"),
                1000 + i,
                Transition::Link,
            )
            .unwrap();
        }
        record_visit(
            &conn,
            "https://other.example/",
            "Привет МИР",
            5000,
            Transition::Link,
        )
        .unwrap();

        let first = query_visits(&conn, "", None, 10).unwrap();
        assert_eq!(first.len(), 10);
        assert_eq!(first[0].url, "https://other.example/");
        let next = query_visits(&conn, "", Some(first[9].visit_time), 10).unwrap();
        assert_eq!(next[0].url, "https://site.example/page20");

        // Case-insensitive for non-ASCII too.
        assert_eq!(
            query_visits(&conn, "привет мир", None, 10).unwrap().len(),
            1
        );
        assert_eq!(query_visits(&conn, "PAGE 29", None, 10).unwrap().len(), 1);
        // Every word must match, in any order.
        assert_eq!(query_visits(&conn, "7 page", None, 10).unwrap().len(), 3);
        assert_eq!(query_visits(&conn, "nomatch", None, 10).unwrap().len(), 0);
    }

    #[test]
    fn like_wildcards_are_literal() {
        let conn = conn();
        record_visit(
            &conn,
            "https://a.example/100%",
            "100% legit",
            1,
            Transition::Link,
        )
        .unwrap();
        record_visit(&conn, "https://b.example/", "nothing", 2, Transition::Link).unwrap();
        assert_eq!(query_visits(&conn, "%", None, 10).unwrap().len(), 1);
        assert_eq!(query_visits(&conn, "_", None, 10).unwrap().len(), 0);
        assert_eq!(suggest(&conn, "%", 10, 5).unwrap().len(), 1);
    }

    #[test]
    fn sql_injection_attempts_are_inert() {
        let conn = conn();
        record_visit(&conn, "https://a.example/", "x", 1, Transition::Link).unwrap();
        for evil in ["'; DROP TABLE history_urls; --", "\" OR 1=1 --", "\\"] {
            query_visits(&conn, evil, None, 10).unwrap();
            suggest(&conn, evil, 10, 5).unwrap();
        }
        assert_eq!(counts(&conn).unwrap().0, 1);
    }

    #[test]
    fn suggestions_rank_host_prefix_and_frequency() {
        let conn = conn();
        let now = 100 * DAY;
        for _ in 0..20 {
            record_visit(
                &conn,
                "https://github.com/",
                "GitHub",
                now - DAY,
                Transition::Typed,
            )
            .unwrap();
        }
        record_visit(
            &conn,
            "https://github.com/rust-lang/rust",
            "rust-lang/rust",
            now - DAY,
            Transition::Link,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://example.com/about-github",
            "About GitHub",
            now - DAY,
            Transition::Link,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://www.gitlab.com/",
            "GitLab",
            now - 200 * DAY,
            Transition::Link,
        )
        .unwrap();

        let results = suggest(&conn, "git", now, 5).unwrap();
        assert_eq!(results[0].url, "https://github.com/");
        assert!(results[0].host_prefix_match);
        // `www.` and the scheme are ignored for prefix matching.
        assert!(results
            .iter()
            .any(|s| s.url == "https://www.gitlab.com/" && s.host_prefix_match));
        // A substring match elsewhere in the URL is found but ranks lower.
        let about = results
            .iter()
            .position(|s| s.url.contains("about-github"))
            .unwrap();
        assert!(about > 0);
        assert!(!results[about].host_prefix_match);

        let multi = suggest(&conn, "rust lang", now, 5).unwrap();
        assert_eq!(multi.len(), 1);
        assert_eq!(multi[0].url, "https://github.com/rust-lang/rust");
        assert!(suggest(&conn, "   ", now, 5).unwrap().is_empty());
    }

    #[test]
    fn top_sites_group_by_host() {
        let conn = conn();
        for i in 0..5 {
            record_visit(
                &conn,
                "https://a.example/home",
                "A home",
                i,
                Transition::Link,
            )
            .unwrap();
        }
        record_visit(
            &conn,
            "https://a.example/other",
            "A other",
            10,
            Transition::Link,
        )
        .unwrap();
        for i in 0..3 {
            record_visit(&conn, "https://b.example/", "B", 20 + i, Transition::Link).unwrap();
        }
        let top = top_sites(&conn, 8).unwrap();
        assert_eq!(top.len(), 2);
        assert_eq!(top[0].host, "a.example");
        assert_eq!(top[0].url, "https://a.example/home");
        assert_eq!(top[0].visit_count, 6);
        assert_eq!(top[1].host, "b.example");
    }

    #[test]
    fn deleting_ranges_repairs_counters() {
        let mut conn = conn();
        record_visit(&conn, "https://a.example/", "A", 100, Transition::Typed).unwrap();
        record_visit(&conn, "https://a.example/", "A", 200, Transition::Link).unwrap();
        record_visit(&conn, "https://b.example/", "B", 150, Transition::Link).unwrap();
        assert_eq!(delete_range(&mut conn, 0, 160).unwrap(), 2);
        let a = find_url(&conn, "https://a.example/").unwrap().unwrap();
        assert_eq!((a.visit_count, a.typed_count, a.last_visit), (1, 0, 200));
        assert!(find_url(&conn, "https://b.example/").unwrap().is_none());
    }

    #[test]
    fn delete_single_visit_and_url() {
        let mut conn = conn();
        let id = record_visit(&conn, "https://a.example/", "A", 100, Transition::Link).unwrap();
        record_visit(&conn, "https://a.example/", "A", 200, Transition::Link).unwrap();
        let visits = query_visits(&conn, "", None, 10).unwrap();
        delete_visit(&mut conn, visits[0].visit_id).unwrap();
        assert_eq!(
            find_url(&conn, "https://a.example/")
                .unwrap()
                .unwrap()
                .visit_count,
            1
        );
        delete_url(&conn, id).unwrap();
        assert_eq!(
            counts(&conn).unwrap(),
            (0, 0),
            "visits cascade with their URL"
        );
    }

    #[test]
    fn clear_removes_everything() {
        let mut conn = conn();
        record_visit(&conn, "https://a.example/", "A", 100, Transition::Link).unwrap();
        clear(&mut conn).unwrap();
        assert_eq!(counts(&conn).unwrap(), (0, 0));
    }

    #[test]
    fn clear_also_removes_what_else_tells_where_the_user_has_been() {
        let mut conn = conn();
        record_visit(
            &conn,
            "https://visited.example/",
            "V",
            100,
            Transition::Link,
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO closed_tabs (data, closed_at) VALUES ('{\"url\":\"https://closed.example/\"}', 1);
             INSERT INTO sessions (kind, data, updated_at) VALUES ('previous', '{\"tabs\":[\"https://before.example/\"]}', 1);
             INSERT INTO sessions (kind, data, updated_at) VALUES ('current', '{\"tabs\":[\"https://open.example/\"]}', 1);
             INSERT INTO favicons (host, data, updated_at) VALUES ('visited.example', 'data:x', 1);
             INSERT INTO favicons (host, data, updated_at) VALUES ('kept.example', 'data:y', 1);
             INSERT INTO bookmarks (parent_id, position, is_folder, title, url, created_at)
                 VALUES (2, 0, 0, 'Kept', 'https://kept.example/page', 1);",
        )
        .unwrap();
        assert_eq!(
            bookmarked_hosts(&conn).unwrap(),
            std::collections::HashSet::from(["kept.example".to_string()])
        );

        clear(&mut conn).unwrap();

        let count = |sql: &str| -> i64 { conn.query_row(sql, [], |row| row.get(0)).unwrap() };
        assert_eq!(counts(&conn).unwrap(), (0, 0));
        assert_eq!(count("SELECT COUNT(*) FROM closed_tabs"), 0);
        assert_eq!(
            count("SELECT COUNT(*) FROM sessions WHERE kind = 'previous'"),
            0
        );
        // The tabs that are open stay open; their session is not history.
        assert_eq!(
            count("SELECT COUNT(*) FROM sessions WHERE kind = 'current'"),
            1
        );
        // Icons go with the sites - except for bookmarks, which still show theirs.
        let icons: Vec<String> = conn
            .prepare("SELECT host FROM favicons ORDER BY host")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(icons, vec!["kept.example".to_string()]);
        // The bookmark itself is untouched.
        assert_eq!(
            count("SELECT COUNT(*) FROM bookmarks WHERE url IS NOT NULL"),
            1
        );
    }
}
