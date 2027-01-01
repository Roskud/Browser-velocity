//! Browsing history: recording visits, searching, address-bar suggestions and
//! deletion.
//!
//! Two tables: `history_urls` (one row per distinct URL with aggregate
//! counters) and `history_visits` (one row per visit). Nothing is recorded
//! for private windows or internal pages - callers gate on [`should_record`].

use rusqlite::{params, Connection, OptionalExtension};
use serde::Serialize;

use crate::storage::Result;

mod picker;
pub mod view;
pub(crate) use picker::matches_folded;
pub use picker::{saved_matches, tab_search, visible_matches, Scope, TabSearchIndex};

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

/// A manually added shortcut shown on `velocity://newtab`.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct NewTabSite {
    pub id: i64,
    pub title: String,
    pub url: String,
    pub host: String,
    pub position: i64,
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
        && !url.bytes().any(|b| b < 0x20 || b == 0x7f)
        // The browser's own pages used to be https://<protocol>.localhost
        // on Windows. Nothing is served there any more, and nothing that
        // claims to be is a page worth remembering.
        && classify_origin(UrlFlavor::HttpsLocalhost, url) == OriginKind::Web
}

fn search_text(url: &str, title: &str) -> String {
    let mut text = String::with_capacity(url.len() + title.len() + 1);
    text.push_str(&fold(url));
    text.push(' ');
    text.push_str(&fold(title));
    text
}

/// Text as it is searched: lower case in every alphabet, and "ё" read as
/// "е" - Russian is mostly written without the dots, and "ежик" has to find
/// "Ёжик" (and the other way round).
pub(super) fn folded(text: &str) -> std::borrow::Cow<'_, str> {
    if text.is_ascii() && !text.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Borrowed(text)
    } else {
        std::borrow::Cow::Owned(fold(text))
    }
}

pub fn fold(text: &str) -> String {
    if text.is_ascii() {
        return text.to_ascii_lowercase();
    }
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        if c == 'ё' || c == 'Ё' {
            out.push('е');
        } else {
            for lower in c.to_lowercase() {
                out.push(lower);
            }
        }
    }
    out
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
    let run = || -> Result<i64> {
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
    };
    if counted == 0 {
        return run();
    }
    // Keep the URL counter update and its visit row in one WAL commit.
    conn.execute_batch("SAVEPOINT history_visit")?;
    let outcome = run().and_then(|url_id| {
        conn.execute_batch("RELEASE history_visit")?;
        Ok(url_id)
    });
    if outcome.is_err() {
        let _ = conn.execute_batch("ROLLBACK TO history_visit; RELEASE history_visit");
    }
    outcome
}

/// A page taken over from another browser's history: one entry per address,
/// with the totals that browser kept for it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedPage {
    pub url: String,
    pub title: String,
    pub visit_count: i64,
    pub typed_count: i64,
    /// Unix time in milliseconds.
    pub last_visit: i64,
}

/// What [`merge_imported`] did with the pages it was given.
#[derive(Serialize, Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MergeStats {
    /// Addresses the history did not have before.
    pub added: usize,
    /// Addresses the history had already.
    pub merged: usize,
    /// Entries that are not web pages (see [`should_record`]) or have no
    /// usable time of visit.
    pub skipped: usize,
}

/// The largest visit count accepted for one imported address. The counts
/// are summed per site for the new tab page; a count from a damaged file
/// must not be able to overflow that sum.
const MAX_IMPORTED_VISITS: i64 = 1_000_000;
/// Longest title kept for an imported address, in characters.
const MAX_IMPORTED_TITLE: usize = 512;

/// Merges pages from another browser into the history.
///
/// An address the history does not have is added with the visit count and
/// time of last visit it comes with, and one visit at that time, so that it
/// shows on the history page. For an address the history already has, the
/// larger of the two counts and the later of the two times are kept, a
/// title is only filled in where there was none, and a visit is added only
/// if the other browser saw the page later than Velocity did. Merging the
/// same pages a second time therefore changes nothing.
///
/// Everything happens in one transaction - its own, or the caller's if one
/// is open: either all of the pages are merged or none.
pub fn merge_imported(conn: &Connection, pages: &[ImportedPage]) -> Result<MergeStats> {
    // A savepoint is a transaction when none is open and a part of the
    // open one otherwise.
    conn.execute_batch("SAVEPOINT history_merge")?;
    let outcome = merge_pages(conn, pages).and_then(|stats| {
        conn.execute_batch("RELEASE history_merge")?;
        Ok(stats)
    });
    if outcome.is_err() {
        let _ = conn.execute_batch("ROLLBACK TO history_merge; RELEASE history_merge");
    }
    outcome
}

fn merge_pages(conn: &Connection, pages: &[ImportedPage]) -> Result<MergeStats> {
    let mut stats = MergeStats::default();
    let mut find = conn.prepare_cached(
        "SELECT id, title, visit_count, typed_count, last_visit FROM history_urls WHERE url = ?1",
    )?;
    let mut insert = conn.prepare_cached(
        "INSERT INTO history_urls (url, title, host, search_text, visit_count, typed_count, last_visit)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
    )?;
    let mut update = conn.prepare_cached(
        "UPDATE history_urls SET title = ?2, search_text = ?3, visit_count = ?4,
             typed_count = ?5, last_visit = ?6
         WHERE id = ?1",
    )?;
    let mut add_visit = conn.prepare_cached(
        "INSERT INTO history_visits (url_id, visit_time, transition) VALUES (?1, ?2, ?3)",
    )?;
    // Rows this call has dealt with: the same address a second time in
    // `pages` is merged into its row without being counted again.
    let mut counted = std::collections::HashSet::with_capacity(pages.len());
    for page in pages {
        if !should_record(&page.url) || page.last_visit <= 0 {
            stats.skipped += 1;
            continue;
        }
        let visits = page.visit_count.clamp(1, MAX_IMPORTED_VISITS);
        let typed = page.typed_count.clamp(0, visits);
        let title: String = page.title.chars().take(MAX_IMPORTED_TITLE).collect();
        let own = find
            .query_row([&page.url], |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, i64>(2)?,
                    row.get::<_, i64>(3)?,
                    row.get::<_, i64>(4)?,
                ))
            })
            .optional()?;
        match own {
            None => {
                insert.execute(params![
                    page.url,
                    title,
                    crate::navigation::host_of(&page.url),
                    search_text(&page.url, &title),
                    visits,
                    typed,
                    page.last_visit
                ])?;
                let id = conn.last_insert_rowid();
                add_visit.execute(params![id, page.last_visit, Transition::Link as i64])?;
                counted.insert(id);
                stats.added += 1;
            }
            Some((id, own_title, own_visits, own_typed, own_last)) => {
                let merged_title = if own_title.is_empty() {
                    &title
                } else {
                    &own_title
                };
                let merged_visits = own_visits.max(visits);
                let merged_typed = own_typed.max(typed);
                let merged_last = own_last.max(page.last_visit);
                // Avoid rewriting untouched rows when re-importing the same history.
                if merged_title != &own_title
                    || merged_visits != own_visits
                    || merged_typed != own_typed
                    || merged_last != own_last
                {
                    update.execute(params![
                        id,
                        merged_title,
                        search_text(&page.url, merged_title),
                        merged_visits,
                        merged_typed,
                        merged_last
                    ])?;
                }
                if page.last_visit > own_last {
                    add_visit.execute(params![id, page.last_visit, Transition::Link as i64])?;
                }
                if counted.insert(id) {
                    stats.merged += 1;
                }
            }
        }
    }
    Ok(stats)
}

/// Updates the title of an already recorded URL (titles arrive after the
/// navigation commits).
pub fn update_title(conn: &Connection, url: &str, title: &str) -> Result<()> {
    if title.is_empty() {
        return Ok(());
    }
    // Tabs track their titles separately, so a title change in one tab
    // can report the same value already stored by another tab for this URL.
    // Still repair stale search text even when the visible title matches.
    conn.prepare_cached(
        "UPDATE history_urls SET title = ?2, search_text = ?3
         WHERE url = ?1 AND (title != ?2 OR search_text != ?3)",
    )?
    .execute(params![url, title, search_text(url, title)])?;
    Ok(())
}

/// Keep the same eight-word search budget. Repeated folded words do not
/// need another LIKE predicate when walking visits.
fn visit_search_patterns(text: &str) -> Vec<String> {
    let mut patterns = Vec::new();
    for word in text.split_whitespace().take(8) {
        let pattern = format!("%{}%", escape_like(&fold(word)));
        if !patterns.contains(&pattern) {
            patterns.push(pattern);
        }
    }
    patterns
}

/// Visits for the history page, newest first: by time, and visits of the
/// same millisecond by id. `text` filters by URL/title (every
/// whitespace-separated word must match).
///
/// `before` pages backwards from the last visit already shown, by its
/// `(visit_time, visit_id)`: visits that share a millisecond - a chain of
/// redirects, imported pages given the same time - are neither skipped nor
/// repeated where one page ends and the next begins. (An id of `i64::MIN`
/// continues below the millisecond itself.)
pub fn query_visits(
    conn: &Connection,
    text: &str,
    before: Option<(i64, i64)>,
    limit: u32,
) -> Result<Vec<Visit>> {
    let words = visit_search_patterns(text);
    // `visit_time <= ?1` on its own lets the time index start the walk at
    // the right place; the rest picks up where the last page left off.
    let mut sql = String::from(
        "SELECT v.id, u.id, u.url, u.title, u.host, v.visit_time
         FROM history_visits v JOIN history_urls u ON u.id = v.url_id
         WHERE v.visit_time <= ?1 AND (v.visit_time < ?1 OR v.id < ?3)",
    );
    for i in 0..words.len() {
        sql.push_str(&format!(" AND u.search_text LIKE ?{} ESCAPE '\\'", i + 4));
    }
    sql.push_str(" ORDER BY v.visit_time DESC, v.id DESC LIMIT ?2");
    let mut stmt = conn.prepare_cached(&sql)?;
    let (before_time, before_id) = before.unwrap_or((i64::MAX, i64::MAX));
    let mut values: Vec<rusqlite::types::Value> = vec![
        before_time.into(),
        i64::from(limit.min(1000)).into(),
        before_id.into(),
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

/// Modes are explicit. Regular history retains every visit and the indexed
/// keyset walk. Partition before applying the cursor so a repeated URL or
/// host cannot reappear on a later page. Return real visit IDs for deletion.
pub fn visit_window(
    conn: &Connection,
    text: &str,
    before: Option<(i64, i64)>,
    limit: u32,
    mode: &str,
) -> Result<Vec<Visit>> {
    let partition = match mode {
        "host" => "CASE WHEN u.host='' THEN u.url ELSE u.host END",
        "url" => "v.url_id",
        "fuzzy" if !text.trim().is_empty() => "",
        _ => return query_visits(conn, text, before, limit),
    };
    let (time, id) = before.unwrap_or((i64::MAX, i64::MAX));
    let limit = limit.min(500) as usize;
    if limit == 0 {
        return Ok(Vec::new());
    }
    let mut args: Vec<rusqlite::types::Value> = vec![time.into(), id.into()];
    let sql = if partition.is_empty() {
        "SELECT v.id,u.id,u.url,u.title,u.host,v.visit_time,u.search_text FROM history_visits v JOIN history_urls u ON u.id=v.url_id
         WHERE (v.visit_time,v.id)<(?1,?2) ORDER BY v.visit_time DESC,v.id DESC".to_owned()
    } else {
        use std::fmt::Write as _;

        let mut filter = String::new();
        for word in visit_search_patterns(text) {
            args.push(word.into());
            let _ = write!(
                filter,
                " AND u.search_text LIKE ?{} ESCAPE '\\'",
                args.len()
            );
        }
        args.push((limit as i64).into());
        let limit_param = args.len();
        format!("WITH ranked AS (
            SELECT v.id, v.visit_time, v.url_id, row_number() OVER (PARTITION BY {partition} ORDER BY v.visit_time DESC,v.id DESC) AS rn
            FROM history_visits v JOIN history_urls u ON u.id=v.url_id WHERE 1=1 {filter})
            SELECT r.id,u.id,u.url,u.title,u.host,r.visit_time FROM ranked r JOIN history_urls u ON u.id=r.url_id
            WHERE rn=1 AND (r.visit_time,r.id)<(?1,?2) ORDER BY r.visit_time DESC,r.id DESC LIMIT ?{limit_param}")
    };
    let mut stmt = conn.prepare_cached(&sql)?;
    let mut rows = stmt.query(rusqlite::params_from_iter(args))?;
    let query = partition.is_empty().then(|| folded(text.trim()));
    let matches = query.as_deref().map(matches_folded);
    let mut visits = Vec::with_capacity(limit);
    while visits.len() < limit {
        let Some(row) = rows.next()? else {
            break;
        };
        if let Some(ref matches) = matches {
            if !matches(row.get_ref(6)?.as_str().unwrap_or_default()) {
                continue;
            }
        }
        visits.push(Visit {
            visit_id: row.get(0)?,
            url_id: row.get(1)?,
            url: row.get(2)?,
            title: row.get(3)?,
            host: row.get(4)?,
            visit_time: row.get(5)?,
        });
    }
    Ok(visits)
}

/// Boundaries in a sorted result page. Compute local calendar dates on
/// the DB worker, including DST changes. Never use a fixed UTC offset.
pub fn day_boundaries(
    conn: &Connection,
    times: impl Iterator<Item = i64>,
) -> Result<Vec<(usize, String)>> {
    let times: Vec<i64> = times.collect();
    if times.is_empty() {
        return Ok(Vec::new());
    }
    let times =
        serde_json::to_string(&times).map_err(|e| crate::storage::Error::Invalid(e.to_string()))?;
    let mut stmt=conn.prepare_cached("SELECT key,coalesce(date(value / 1000.0, 'unixepoch','localtime'),'') FROM json_each(?1) ORDER BY key")?;
    let mut starts: Vec<(usize, String)> = Vec::new();
    let mut rows = stmt.query([times])?;
    while let Some(row) = rows.next()? {
        let date = row.get_ref(1)?.as_str().unwrap_or_default();
        if starts.last().is_none_or(|(_, last)| last != date) {
            let index: i64 = row.get(0)?;
            let index = usize::try_from(index)
                .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?;
            starts.push((index, date.to_owned()));
        }
    }
    Ok(starts)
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

/// How many of the address bar's candidates are weighed at most: the most
/// visited pages matching all words typed.
const SUGGEST_CANDIDATES: usize = 400;

/// How far down the most visited pages the quick look for candidates goes
/// before the whole history is searched.
const SUGGEST_QUICK_SCAN: i64 = 4000;

type Candidate = (String, String, i64, i64, i64);

/// The most visited pages matching the first word and every remaining word,
/// most visited first, at most [`SUGGEST_CANDIDATES`] of them.
///
/// Asked for on every key typed in the address bar. Search the rank index's
/// first pages before falling back to the full history. Apply all word
/// filters before the candidate limit in either path: otherwise a common
/// first word could fill the entire sample and hide a less-visited match.
/// Use literal substring matching for the remaining folded words, as the
/// former Rust-side filter did. One binding carries them all.
fn suggestion_candidates(
    conn: &Connection,
    pattern: &str,
    remaining_words: &[&str],
) -> Result<Vec<Candidate>> {
    fn read(row: &rusqlite::Row<'_>) -> rusqlite::Result<Candidate> {
        Ok((
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
            row.get(4)?,
        ))
    }
    let remaining = if remaining_words.is_empty() {
        None
    } else {
        Some(
            serde_json::to_string(remaining_words)
                .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?,
        )
    };
    let quick: Vec<Candidate> = conn
        .prepare_cached(
            "SELECT url, title, visit_count, typed_count, last_visit
             FROM (SELECT url, title, search_text, visit_count, typed_count, last_visit
                   FROM history_urls INDEXED BY history_urls_rank
                   ORDER BY (visit_count + typed_count * 2) DESC, last_visit DESC
                   LIMIT ?2)
             WHERE search_text LIKE ?1 ESCAPE '\\'
               AND (?4 IS NULL OR NOT EXISTS (
                 SELECT 1 FROM json_each(?4) AS word WHERE instr(search_text, word.value) = 0
               ))
             ORDER BY (visit_count + typed_count * 2) DESC, last_visit DESC
             LIMIT ?3",
        )?
        .query_map(
            params![
                pattern,
                SUGGEST_QUICK_SCAN,
                SUGGEST_CANDIDATES as i64,
                remaining
            ],
            read,
        )?
        .collect::<rusqlite::Result<_>>()?;
    if quick.len() >= SUGGEST_CANDIDATES {
        return Ok(quick);
    }
    // A rare query: few pages match, and a plain scan with little to sort
    // is the quickest way to them (walking the rank index would look every
    // page up one at a time).
    let all = conn
        .prepare_cached(
            "SELECT url, title, visit_count, typed_count, last_visit
             FROM history_urls NOT INDEXED
             WHERE search_text LIKE ?1 ESCAPE '\\'
               AND (?3 IS NULL OR NOT EXISTS (
                 SELECT 1 FROM json_each(?3) AS word WHERE instr(search_text, word.value) = 0
               ))
             ORDER BY (visit_count + typed_count * 2) DESC, last_visit DESC
             LIMIT ?2",
        )?
        .query_map(params![pattern, SUGGEST_CANDIDATES as i64, remaining], read)?
        .collect::<rusqlite::Result<_>>()?;
    Ok(all)
}

// Keep the incoming order on equal scores, including at the cutoff.
fn best_suggestions(mut rows: Vec<Suggestion>, limit: usize) -> Vec<Suggestion> {
    if limit == 0 {
        return Vec::new();
    }
    let descending = |a: &f64, b: &f64| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal);
    // Small lists use the original sort. For a long list, find the cutoff
    // using only scores, then stably keep just enough ties to fill the page.
    if rows.len() >= 64 && limit.saturating_mul(4) < rows.len() {
        let mut scores: Vec<_> = rows.iter().map(|row| row.score).collect();
        let (above, cutoff, _) = scores.select_nth_unstable_by(limit - 1, descending);
        let cutoff = *cutoff;
        let mut ties = limit - above.iter().filter(|score| **score > cutoff).count();
        rows.retain(|row| {
            row.score > cutoff
                || (row.score == cutoff && ties > 0 && {
                    ties -= 1;
                    true
                })
        });
    }
    rows.sort_by(|a, b| descending(&a.score, &b.score));
    rows.truncate(limit);
    rows
}

/// Deduplicates and bounds extra omnibox query terms so pasting a long
/// paragraph cannot trigger unbounded `json_each` * `instr` work per keystroke.
fn suggest_remaining_words<'a>(first: &str, rest: impl Iterator<Item = &'a str>) -> Vec<&'a str> {
    const MAX_EXTRA_WORDS: usize = 16;
    let mut out = Vec::new();
    for word in rest {
        if word == first || out.contains(&word) {
            continue;
        }
        out.push(word);
        if out.len() >= MAX_EXTRA_WORDS {
            break;
        }
    }
    out
}

/// Address-bar suggestions for `text`, best first.
pub fn suggest(
    conn: &Connection,
    text: &str,
    now_ms: i64,
    limit: usize,
) -> Result<Vec<Suggestion>> {
    if limit == 0 {
        return Ok(Vec::new());
    }
    let needle = folded(text.trim());
    if needle.is_empty() {
        return Ok(Vec::new());
    }
    let mut split = needle.split_whitespace();
    let Some(first_word) = split.next() else {
        return Ok(Vec::new());
    };
    let remaining_words = suggest_remaining_words(first_word, split);
    let word_count = 1 + remaining_words.len();
    let pattern = format!("%{}%", escape_like(first_word));
    let rows = suggestion_candidates(conn, &pattern, &remaining_words)?;
    let typed_prefix = strip_url_prefix(&needle);
    let mut suggestions = Vec::with_capacity(rows.len());
    for (url, title, visits, typed, last_visit) in rows {
        let url_lower = folded(&url);
        let stripped = strip_url_prefix(&url_lower);
        let host_prefix_match =
            word_count == 1 && !typed_prefix.is_empty() && stripped.starts_with(typed_prefix);
        let frequency = (visits as f64 + 2.0 * typed as f64).max(1.0);
        let mut score =
            frequency.ln_1p() * 10.0 * recency_weight(now_ms.saturating_sub(last_visit));
        if host_prefix_match {
            score += 50.0;
            // Prefer the site root over deep pages for a host prefix.
            let path_len = stripped.find('/').map_or(0, |i| stripped.len() - i);
            score -= (path_len as f64).min(20.0);
        } else if url_lower.contains(needle.as_ref()) {
            score += 5.0;
        }
        suggestions.push(Suggestion {
            url,
            title,
            score,
            host_prefix_match,
        });
    }
    Ok(best_suggestions(suggestions, limit))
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
                 AND NOT EXISTS (SELECT 1 FROM newtab_hidden_sites h WHERE h.host = history_urls.host)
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

/// Hides a site from the New Tab page's top sites without deleting its
/// browsing history.
pub fn hide_top_site(conn: &Connection, host: &str) -> Result<()> {
    if host.is_empty() {
        return Ok(());
    }
    conn.prepare_cached("INSERT OR IGNORE INTO newtab_hidden_sites (host) VALUES (?1)")?
        .execute([host])?;
    Ok(())
}

/// Deletes the visits that `removed` selects (a condition on
/// `history_visits AS v`) and returns how many there were.
///
/// The counters of the addresses that lose visits are recomputed from the
/// visits they keep, and addresses left without any visit are dropped. The
/// counters of all other addresses are left alone: an address taken over
/// from another browser carries a visit count that its single visit row
/// does not add up to, and deleting something else must not reset it.
fn delete_visits(
    conn: &Connection,
    removed: &str,
    params: &[&dyn rusqlite::ToSql],
) -> Result<usize> {
    let mut affected: Vec<i64> = {
        let mut del = conn.prepare_cached(&format!(
            "DELETE FROM history_visits AS v WHERE {removed} RETURNING url_id"
        ))?;
        let rows = del.query_map(params, |row| row.get::<_, i64>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let deleted = affected.len();
    if deleted == 0 {
        return Ok(0);
    }
    affected.sort_unstable();
    affected.dedup();
    let affected_json = selection_json(&affected)?;
    // 1. Remove affected addresses left with no visits (1 SQL statement).
    conn.prepare_cached(
        "DELETE FROM history_urls
         WHERE id IN (SELECT value FROM json_each(?1))
           AND NOT EXISTS (SELECT 1 FROM history_visits v WHERE v.url_id = history_urls.id)",
    )?
    .execute([&affected_json])?;
    // 2. Recompute counters for affected addresses that still have visits
    //    (1 SQL statement, avoiding N+1 round-trips on large range deletes).
    conn.prepare_cached(
        "UPDATE history_urls
         SET visit_count = s.visits,
             typed_count = s.typed,
             last_visit = s.last_visit
         FROM (
             SELECT v.url_id AS url_id,
                    COUNT(*) AS visits,
                    COALESCE(SUM(CASE WHEN v.transition = 1 THEN 1 ELSE 0 END), 0) AS typed,
                    COALESCE(MAX(v.visit_time), 0) AS last_visit
             FROM history_visits v
             WHERE v.url_id IN (SELECT value FROM json_each(?1))
             GROUP BY v.url_id
         ) AS s
         WHERE history_urls.id = s.url_id",
    )?
    .execute([&affected_json])?;
    // Also clean up any zero-visit reload-only URLs using `history_urls_rank`
    // in O(log N) without scanning visited rows.
    conn.prepare_cached(
        "DELETE FROM history_urls
         WHERE (visit_count + typed_count * 2) = 0
           AND NOT EXISTS (SELECT 1 FROM history_visits v WHERE v.url_id = history_urls.id)",
    )?
    .execute([])?;
    Ok(deleted)
}

/// Deletes one visit.
pub fn delete_visit(conn: &mut Connection, visit_id: i64) -> Result<()> {
    let tx = conn.transaction()?;
    delete_visits(&tx, "v.id = ?1", &[&visit_id])?;
    tx.commit()?;
    Ok(())
}

fn selection_json(ids: &[i64]) -> Result<String> {
    serde_json::to_string(ids).map_err(|err| crate::storage::Error::Invalid(err.to_string()))
}

fn remove_selected(conn: &Connection, selection: &str) -> Result<usize> {
    delete_visits(
        conn,
        "v.id IN (SELECT value FROM json_each(?1))",
        &[&selection],
    )
}

#[cfg(test)]
fn delete_selected(conn: &mut Connection, ids: &[i64]) -> Result<usize> {
    if ids.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let removed = remove_selected(&tx, &selection_json(ids)?)?;
    tx.commit()?;
    Ok(removed)
}

/// SQLite may reuse a deleted rowid. This short-lived comparison key lets
/// the history page detect a replacement without sending thousands of URLs
/// back over IPC. It is not persisted or used for authorization.
fn visit_stamp(url: &str, time: i64) -> String {
    use std::hash::{DefaultHasher, Hash, Hasher};
    let mut hasher = DefaultHasher::new();
    (url, time).hash(&mut hasher);
    format!("{:016x}", hasher.finish())
}

impl Visit {
    pub fn stamp(&self) -> String {
        visit_stamp(&self.url, self.visit_time)
    }
}

/// Check the entire selection before deleting any row, in the same transaction.
/// A stale dialog must never delete a different page in another window.
pub fn delete_displayed(conn: &mut Connection, ids: &[i64], stamps: &[String]) -> Result<bool> {
    if ids.len() != stamps.len() || ids.is_empty() {
        return Ok(false);
    }
    let selection = selection_json(ids)?;
    let tx = conn.transaction()?;
    {
        // Bind once even for selections spanning many pages. json_each.key
        // is the original array index regardless of SQLite's join order.
        let mut query = tx.prepare_cached(
            "SELECT j.key, u.url, v.visit_time FROM json_each(?1) j
             JOIN history_visits v ON v.id = j.value
             JOIN history_urls u ON u.id = v.url_id",
        )?;
        let mut rows = query.query([&selection])?;
        let mut matched = 0;
        while let Some(row) = rows.next()? {
            let index = row.get::<_, u32>(0)? as usize;
            let stamp = visit_stamp(&row.get::<_, String>(1)?, row.get(2)?);
            if stamps.get(index) != Some(&stamp) {
                return Ok(false);
            }
            matched += 1;
        }
        if matched != ids.len() {
            return Ok(false);
        }
    }
    remove_selected(&tx, &selection)?;
    tx.commit()?;
    Ok(true)
}

pub fn delete_displayed_url(conn: &Connection, id: i64, url: &str) -> Result<bool> {
    Ok(conn
        .prepare_cached("DELETE FROM history_urls WHERE id = ?1 AND url = ?2")?
        .execute(params![id, url])?
        == 1)
}

/// Deletes a URL and all of its visits.
pub fn delete_url(conn: &Connection, url_id: i64) -> Result<()> {
    conn.prepare_cached("DELETE FROM history_urls WHERE id = ?1")?
        .execute([url_id])?;
    Ok(())
}

/// Deletes all visits and URL entries belonging to `host` (case-insensitive).
/// Returns the number of visits removed.
pub fn delete_host(conn: &mut Connection, host: &str) -> Result<usize> {
    let target = host.trim().to_ascii_lowercase();
    if target.is_empty() {
        return Ok(0);
    }
    let tx = conn.transaction()?;
    let removed = delete_visits(&tx, "LOWER(u.host) = ?1", &[&target])?;
    // Remove any URL rows for the host that had zero visits left.
    tx.prepare_cached("DELETE FROM history_urls WHERE LOWER(host) = ?1")?
        .execute([&target])?;
    tx.commit()?;
    Ok(removed)
}

/// Deletes all visits with `from_ms <= visit_time < to_ms`. Returns how many
/// visits were removed.
pub fn delete_range(conn: &mut Connection, from_ms: i64, to_ms: i64) -> Result<usize> {
    let tx = conn.transaction()?;
    let removed = delete_visits(
        &tx,
        "v.visit_time >= ?1 AND v.visit_time < ?2",
        &[&from_ms, &to_ms],
    )?;
    tx.commit()?;
    Ok(removed)
}

/// A snapshot may already be queued behind a manual clear, even during
/// shutdown. Compare against the last clear acknowledged on the UI thread
/// so that a late snapshot cannot bring back the old closed-tab list.
#[derive(Clone, Default)]
pub struct ClearEpoch {
    committed: std::sync::Arc<std::sync::atomic::AtomicU64>,
    acknowledged: u64,
}

impl ClearEpoch {
    pub fn acknowledge(&mut self, serial: u64) {
        self.acknowledged = serial;
    }

    pub fn stale(&self) -> bool {
        self.committed.load(std::sync::atomic::Ordering::Acquire) != self.acknowledged
    }

    /// The two lists belong to the same SQLite transaction. Only the DB
    /// worker advances the epoch, and only after a successful history clear.
    pub fn clear_records(
        &self,
        conn: &mut Connection,
        history: bool,
        downloads: bool,
        private: bool,
    ) -> Result<Option<u64>> {
        let tx = conn.transaction()?;
        let history = history && !private;
        if history {
            clear_history(&tx)?;
        }
        if downloads {
            crate::downloads::clear_finished_for_mode(&tx, private)?;
        }
        tx.commit()?;
        Ok(history.then(|| {
            self.committed
                .fetch_add(1, std::sync::atomic::Ordering::Release)
                .wrapping_add(1)
        }))
    }
}

/// Deletes everything - the visits, and what else tells where the user has
/// been: the list of closed tabs, the session of the previous run (kept for
/// "restore previous tabs") and the icons of sites, except those of
/// bookmarked sites, which the bookmarks still show. The session of the
/// current run stays: those tabs are open.
pub fn clear(conn: &mut Connection) -> Result<()> {
    let tx = conn.transaction()?;
    clear_history(&tx)?;
    tx.commit()?;
    Ok(())
}

/// Only used between runs and after the last window has stopped. Even
/// paused transfers will be interrupted at this point. Delete records,
/// never files, and preserve the open session for explicit restore.
pub fn clear_on_exit(conn: &mut Connection, clear: &crate::settings::ClearOnExit) -> Result<()> {
    if !clear.history && !clear.downloads {
        return Ok(());
    }
    let tx = conn.transaction()?;
    if clear.history {
        clear_history(&tx)?;
    }
    if clear.downloads {
        tx.execute("DELETE FROM downloads", [])?;
    }
    tx.commit()?;
    Ok(())
}

fn clear_history(tx: &Connection) -> Result<()> {
    tx.execute(
        "DELETE FROM site_settings WHERE key IN (?1,?2,?3)",
        [
            crate::browser::SITE_ZOOM_KEY,
            crate::browser::volume::SITE_VOLUME_KEY,
            crate::browser::SITE_MUTE_KEY,
        ],
    )?;
    tx.execute("DELETE FROM history_visits", [])?;
    tx.execute("DELETE FROM history_urls", [])?;
    tx.execute("DELETE FROM newtab_hidden_sites", [])?;
    tx.execute("DELETE FROM closed_tabs", [])?;
    tx.execute("DELETE FROM sessions WHERE kind = 'previous'", [])?;
    let mut kept = bookmarked_hosts(tx)?;
    {
        let mut stmt = tx.prepare("SELECT host FROM newtab_sites WHERE host != ''")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        for host in rows {
            kept.insert(host?);
        }
    }
    if kept.is_empty() {
        tx.execute("DELETE FROM favicons", [])?;
    } else {
        let kept_hosts: Vec<&str> = kept.iter().map(String::as_str).collect();
        let kept_json = serde_json::to_string(&kept_hosts)
            .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?;
        tx.prepare_cached(
            "DELETE FROM favicons WHERE host NOT IN (SELECT value FROM json_each(?1))",
        )?
        .execute([&kept_json])?;
    }
    Ok(())
}

/// Normalizes a user-typed shortcut URL (`example.com` -> `https://example.com/`)
/// and checks that it is safe to open from the New Tab page.
pub fn normalize_newtab_url(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.len() > 2048 || trimmed.chars().any(char::is_control) {
        return None;
    }
    let candidate = if trimmed.contains("://") {
        trimmed.to_string()
    } else {
        format!("https://{trimmed}")
    };
    if !crate::bookmarks::is_allowed_url(&candidate) {
        return None;
    }
    let parsed = url::Url::parse(&candidate).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_none_or(str::is_empty) {
        return None;
    }
    Some(parsed.to_string())
}

fn clean_newtab_title(raw: &str, url: &str, host: &str) -> String {
    let clean: String = raw
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(120)
        .collect();
    if !clean.is_empty() {
        clean
    } else if !host.is_empty() {
        host.strip_prefix("www.").unwrap_or(host).to_string()
    } else {
        url.to_string()
    }
}

/// Lists all manually pinned shortcuts on the New Tab page in display order.
pub fn list_newtab_sites(conn: &Connection) -> Result<Vec<NewTabSite>> {
    let mut stmt = conn.prepare_cached(
        "SELECT id, title, url, host, position FROM newtab_sites ORDER BY position, id",
    )?;
    let rows = stmt.query_map([], |row| {
        Ok(NewTabSite {
            id: row.get(0)?,
            title: row.get(1)?,
            url: row.get(2)?,
            host: row.get(3)?,
            position: row.get(4)?,
        })
    })?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(Into::into)
}

/// Adds a manually created shortcut to `newtab_sites`. Returns `None` if URL is invalid.
pub fn add_newtab_site(
    conn: &Connection,
    title: &str,
    raw_url: &str,
    now_ms: i64,
) -> Result<Option<NewTabSite>> {
    let Some(url) = normalize_newtab_url(raw_url) else {
        return Ok(None);
    };
    let host = crate::navigation::host_of(&url);
    let title = clean_newtab_title(title, &url, &host);
    let (id, position): (i64, i64) = conn
        .prepare_cached(
            "INSERT INTO newtab_sites (title, url, host, position, created_at)
             VALUES (?1, ?2, ?3, COALESCE((SELECT MAX(position) FROM newtab_sites), 0) + 1, ?4)
             RETURNING id, position",
        )?
        .query_row(params![title, url, host, now_ms], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?;
    Ok(Some(NewTabSite {
        id,
        title,
        url,
        host,
        position,
    }))
}

/// Updates an existing shortcut in `newtab_sites`.
pub fn update_newtab_site(
    conn: &Connection,
    id: i64,
    title: &str,
    raw_url: &str,
) -> Result<std::result::Result<bool, &'static str>> {
    let Some(url) = normalize_newtab_url(raw_url) else {
        return Ok(Err("url_not_allowed"));
    };
    let host = crate::navigation::host_of(&url);
    let title = clean_newtab_title(title, &url, &host);
    let changed = conn
        .prepare_cached("UPDATE newtab_sites SET title = ?2, url = ?3, host = ?4 WHERE id = ?1")?
        .execute(params![id, title, url, host])?;
    Ok(Ok(changed > 0))
}

/// Removes a manually pinned shortcut from `newtab_sites`.
pub fn delete_newtab_site(conn: &Connection, id: i64) -> Result<bool> {
    Ok(conn
        .prepare_cached("DELETE FROM newtab_sites WHERE id = ?1")?
        .execute([id])?
        > 0)
}

/// Moves a shortcut to `index` in the order of the New Tab page (dragged
/// there, or put back where it was by "Undo"). Returns whether it exists.
pub fn move_newtab_site(conn: &mut Connection, id: i64, index: usize) -> Result<bool> {
    let tx = conn.transaction()?;
    let mut rows: Vec<(i64, i64)> = tx
        .prepare_cached("SELECT id, position FROM newtab_sites ORDER BY position, id")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let Some(from) = rows.iter().position(|(candidate, _)| *candidate == id) else {
        return Ok(false);
    };
    let target = index.min(rows.len() - 1);
    if target == from {
        return Ok(true);
    }
    let moved = rows.remove(from);
    rows.insert(target, moved);
    {
        let mut update =
            tx.prepare_cached("UPDATE newtab_sites SET position = ?2 WHERE id = ?1")?;
        for (idx, (row_id, current_pos)) in rows.iter().enumerate() {
            let expected = idx as i64 + 1;
            if *current_pos != expected {
                update.execute(params![row_id, expected])?;
            }
        }
    }
    tx.commit()?;
    Ok(true)
}

/// Alternate host toggling a leading `www.` prefix (`example.com` <->
/// `www.example.com`), so bookmarks and New Tab shortcuts match icons cached
/// under either variant without conflating distinct subdomains like
/// `mail.google.com` and `gemini.google.com`.
pub fn favicon_host_alternate(host: &str) -> Option<String> {
    if host.is_empty() {
        return None;
    }
    if let Some(bare) = host.strip_prefix("www.") {
        (!bare.is_empty()).then(|| bare.to_string())
    } else {
        Some(format!("www.{host}"))
    }
}

/// Whether two hosts refer to the same site for favicon lookup (identical or
/// differing only by a leading `www.`).
pub fn favicon_hosts_match(a: &str, b: &str) -> bool {
    if a.is_empty() || b.is_empty() {
        return false;
    }
    a == b || a.strip_prefix("www.").unwrap_or(a) == b.strip_prefix("www.").unwrap_or(b)
}

// Keep damaged cache records from aborting startup or a whole page.
// This budget includes the encoded data URL, not just decoded image bytes.
fn cached_icon(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<(String, String)>> {
    let (Ok(host), Ok(data)) = (row.get_ref(0)?.as_str(), row.get_ref(1)?.as_str()) else {
        return Ok(None);
    };
    Ok(
        (host.len() <= 8192 && data.len() <= 512 * 1024)
            .then(|| (host.to_owned(), data.to_owned())),
    )
}

/// Select the most recent keys before fetching any image data. Keeping
/// blobs out of the top-N sort matters when the profile has thousands of
/// icons. Order the final rows explicitly for least-recent-first insertion.
pub fn startup_favicons(conn: &Connection) -> Result<Vec<(String, String)>> {
    let mut stmt = conn.prepare_cached(
        "WITH recent AS MATERIALIZED (
            SELECT host, updated_at FROM favicons ORDER BY updated_at DESC, host LIMIT 400
         )
         SELECT r.host, f.data FROM recent r JOIN favicons f ON r.host = f.host
         ORDER BY r.updated_at DESC, r.host",
    )?;
    let mut rows = stmt.query([])?;
    let mut icons = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(icon) = cached_icon(row)? {
            icons.push(icon);
        }
    }
    Ok(icons)
}

/// The stored icons of these hosts. The New Tab and Bookmarks pages ask for
/// their sites' icons here: the browser keeps only the most recent ones in
/// memory, and a bookmark or shortcut to a site last visited long ago must
/// still show its own (including `www.` / bare-host equivalents).
pub fn favicons_of(
    conn: &Connection,
    hosts: &[String],
) -> Result<std::collections::HashMap<String, String>> {
    use std::collections::{HashMap, HashSet};
    // A single statement per batch, even for misses. SQLite evaluates
    // COALESCE lazily, so the www alternate is only looked up on a miss.
    // Only the placeholder count is dynamic. Hosts are always bound.
    const BATCH: usize = 128;
    let mut seen = HashSet::with_capacity(hosts.len());
    let unique: Vec<_> = hosts
        .iter()
        .map(String::as_str)
        .filter(|host| !host.is_empty() && seen.insert(*host))
        .collect();
    let mut out = HashMap::with_capacity(unique.len());
    let mut stmt = conn.prepare_cached(
        "SELECT j.value, COALESCE(
            (SELECT data FROM favicons WHERE host = j.value),
            (SELECT data FROM favicons WHERE host = CASE
                WHEN j.value = 'www.' THEN NULL
                WHEN substr(j.value, 1, 4) = 'www.' THEN substr(j.value, 5)
                ELSE 'www.' || j.value END))
         FROM json_each(?1) j",
    )?;
    for chunk in unique.chunks(BATCH) {
        let json_hosts = serde_json::to_string(chunk)
            .map_err(|err| crate::storage::Error::Invalid(err.to_string()))?;
        let mut rows = stmt.query([json_hosts])?;
        while let Some(row) = rows.next()? {
            if let Some((host, data)) = cached_icon(row)? {
                out.insert(host, data);
            }
        }
    }
    Ok(out)
}

/// Hosts of all bookmarked addresses.
pub fn bookmarked_hosts(conn: &Connection) -> Result<std::collections::HashSet<String>> {
    let mut stmt = conn.prepare_cached("SELECT url FROM bookmarks WHERE url IS NOT NULL")?;
    let mut rows = stmt.query([])?;
    let mut hosts = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        let Ok(url) = row.get_ref(0)?.as_str() else {
            continue;
        };
        let host = crate::navigation::host_of(url);
        if !host.is_empty() {
            hosts.insert(host);
        }
    }
    Ok(hosts)
}

/// Number of distinct URLs and of visits.
pub fn counts(conn: &Connection) -> Result<(i64, i64)> {
    let urls = conn
        .prepare_cached("SELECT COUNT(*) FROM history_urls")?
        .query_row([], |r| r.get(0))?;
    let visits = conn
        .prepare_cached("SELECT COUNT(*) FROM history_visits")?
        .query_row([], |r| r.get(0))?;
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

    #[test]
    fn history_window_projects_counts_only_on_first_compact_page() {
        let db = conn();
        let first = view::window(&db, "", None, 150, "all", true).unwrap();
        assert_eq!(first.stats.unwrap()["visits"], 0);
        assert!(view::window(&db, "", Some((1, 1)), 150, "all", true)
            .unwrap()
            .stats
            .is_none());
        assert!(view::window(&db, "", None, 150, "all", false)
            .unwrap()
            .stats
            .is_none());
    }

    fn conn() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    #[test]
    fn address_bar_top_results_match_the_stable_full_sort_including_ties() {
        let input: Vec<_> = (0..400)
            .map(|index| Suggestion {
                url: format!("https://example.com/{index}"),
                title: index.to_string(),
                score: ((index * 17) % 31) as f64,
                host_prefix_match: index % 2 == 0,
            })
            .collect();
        for limit in [0, 1, 6, 48, 399, 400, 800] {
            let mut reference = input.clone();
            reference.sort_by(|a, b| b.score.partial_cmp(&a.score).unwrap());
            reference.truncate(limit);
            assert_eq!(best_suggestions(input.clone(), limit), reference,);
        }
    }

    #[test]
    fn history_words_fold_and_deduplicate_without_changing_the_search_budget() {
        assert_eq!(
            visit_search_patterns("Ёлка елка ЁЛКА rust RuSt rust RUST Rust excluded"),
            ["%елка%", "%rust%"],
        );
        assert_eq!(visit_search_patterns("% _ %"), [r"%\%%", r"%\_%"]);
    }

    #[test]
    fn picker_filters_sources_and_prioritizes_unique_bookmarks() {
        let conn = conn();
        use crate::bookmarks::{add, BAR_ID};
        for id in 0..15 {
            let url = format!("https://example.org/{id}");
            add(&conn, BAR_ID, "Ёлка 100%", Some(&url), None).unwrap();
            record_visit(&conn, &url, "Ёлка 100%", id, Transition::Link).unwrap();
        }
        let url = "https://example.org/14";
        add(&conn, BAR_ID, "Ёлка 100%", Some(url), None).unwrap();
        add(&conn, BAR_ID, "Ёлка 100%", None, None).unwrap();
        assert!(saved_matches(&conn, "", Scope::All).unwrap().is_empty());
        for scope in [Scope::All, Scope::Bookmarks, Scope::History] {
            let rows = visible_matches(
                saved_matches(&conn, "example елка %", scope).unwrap(),
                scope,
                [url].into_iter(),
            );
            assert_eq!(rows.len(), if scope == Scope::All { 14 } else { 15 });
            assert_eq!(
                rows.iter().filter(|r| r.bookmark).count(),
                match scope {
                    Scope::All => 5,
                    Scope::Bookmarks => 15,
                    Scope::History => 0,
                }
            );
            assert_eq!(rows.iter().any(|r| r.url == url), scope != Scope::All);
            assert!(rows.iter().all(|r| r.host == "example.org"));
        }
        assert!(saved_matches(&conn, "_", Scope::Bookmarks)
            .unwrap()
            .is_empty());
        assert_eq!(saved_matches(&conn, "", Scope::History).unwrap().len(), 15);
        assert_eq!(
            saved_matches(&conn, "", Scope::Bookmarks).unwrap().len(),
            16
        );
    }

    #[test]
    fn frequent_repeats_do_not_hide_other_picker_matches() {
        let conn = conn();
        for i in 0..15 {
            record_visit(
                &conn,
                &format!("https://example.org/{i}"),
                "Docs",
                i,
                Transition::Link,
            )
            .unwrap();
        }
        for i in 15..175 {
            record_visit(&conn, "https://example.org/1", "Docs", i, Transition::Link).unwrap();
        }
        let hits = tab_search(&conn, "docs", 30).unwrap();
        assert_eq!(hits.len(), 15);
        assert_eq!(hits[0].visit_time, 174);
        assert_eq!(hits[1].visit_time, 14);
    }

    #[test]
    fn picker_fills_all_ten_rows_after_excluding_other_sections() {
        let conn = conn();
        for i in 0..15 {
            record_visit(
                &conn,
                &format!("https://s{i}.example/"),
                "Ёлка",
                i,
                Transition::Link,
            )
            .unwrap();
        }
        let hits = visible_matches(
            saved_matches(&conn, "елка example", Scope::All).unwrap(),
            Scope::All,
            ["https://s14.example/", "https://s12.example/"].into_iter(),
        );
        assert_eq!(hits.len(), 10);
        assert_eq!(hits[0].host, "s13.example");
        assert_eq!(hits[1].host, "s11.example");
        assert_eq!(hits[9].host, "s3.example");
        assert_eq!(query_visits(&conn, "елка", None, 30).unwrap().len(), 15);
    }

    #[test]
    fn picker_matches_the_local_tab_ranking() {
        #[derive(serde::Deserialize)]
        struct Entry {
            title: String,
            url: String,
        }
        #[derive(serde::Deserialize)]
        #[serde(rename_all = "camelCase")]
        struct Cases {
            newest_first: Vec<Entry>,
            queries: Vec<(String, Vec<usize>)>,
        }
        let cases: Cases =
            serde_json::from_str(include_str!("../../ui-tests/tab-search-cases.json")).unwrap();
        let conn = conn();
        for (i, row) in cases.newest_first.iter().rev().enumerate() {
            record_visit(&conn, &row.url, &row.title, i as i64, Transition::Link).unwrap();
        }
        let mut strip = crate::tabs::TabStrip::new();
        for (i, row) in cases.newest_first.iter().enumerate() {
            let mut tab = crate::tabs::Tab::new(i as u64 + 1, row.url.clone());
            tab.title.clone_from(&row.title);
            strip.insert(tab, crate::tabs::InsertAt::End, false);
        }
        let index = TabSearchIndex::new(&strip, false);
        for (query, expected) in cases.queries {
            let ids: Vec<_> = expected.iter().map(|n| n + 1).collect();
            assert_eq!(
                index.ranked(&query)["open"],
                serde_json::json!(ids),
                "{query}"
            );
            let hits = tab_search(&conn, &query, 30).unwrap();
            let urls: Vec<_> = hits.iter().map(|v| &v.url).collect();
            let want: Vec<_> = expected
                .iter()
                .map(|&i| &cases.newest_first[i].url)
                .collect();
            assert_eq!(urls, want, "{query}");
        }
    }

    #[test]
    fn picker_avoids_transferring_unusable_matches() {
        let conn = conn();
        for i in 0..100 {
            let title = if i < 10 {
                "Документы"
            } else {
                "Длинное описание книги"
            };
            record_visit(
                &conn,
                &format!("https://s{i}.example/"),
                title,
                i,
                Transition::Link,
            )
            .unwrap();
        }
        let hits = tab_search(&conn, "док", 30).unwrap();
        eprintln!(
            "picker rows={}, bytes without icons={}",
            hits.len(),
            serde_json::to_vec(&hits).unwrap().len()
        );
        assert_eq!(hits.len(), 10);
    }

    #[test]
    fn tab_search_adds_recent_abbreviations_without_repeating_urls() {
        let conn = conn();
        let url = "https://example.org/";
        for time in 1..=2 {
            record_visit(&conn, url, "Гитхаб", time, Transition::Link).unwrap();
        }
        assert!(query_visits(&conn, "гтхб", None, 30).unwrap().is_empty());
        assert_eq!(tab_search(&conn, "ГТХБ", 30).unwrap().len(), 1);
        assert_eq!(tab_search(&conn, "гит", 30).unwrap().len(), 1);
        assert!(tab_search(&conn, "гх", 30).unwrap().is_empty());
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
    fn duplicate_title_updates_do_not_rewrite_a_current_history_row() {
        let conn = conn();
        let url = "https://a.example/";
        let title = "Ёлка";
        record_visit(&conn, url, title, 1, Transition::Link).unwrap();

        let before = conn.total_changes();
        update_title(&conn, url, title).unwrap();
        assert_eq!(conn.total_changes(), before);

        // A title that matches must not prevent a stale search row from
        // being repaired. Search still uses the same Unicode folding.
        conn.execute(
            "UPDATE history_urls SET search_text = '' WHERE url = ?1",
            [url],
        )
        .unwrap();
        let before = conn.total_changes();
        update_title(&conn, url, title).unwrap();
        assert_eq!(conn.total_changes(), before + 1);
        assert_eq!(query_visits(&conn, "елка", None, 10).unwrap().len(), 1);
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
        let next = query_visits(
            &conn,
            "",
            Some((first[9].visit_time, first[9].visit_id)),
            10,
        )
        .unwrap();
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
    fn paging_keeps_visits_of_the_same_millisecond() {
        let conn = conn();
        // Two visits in one millisecond (a redirect, or pages imported with
        // the same time), between two others.
        record_visit(&conn, "https://old.example/", "Old", 4000, Transition::Link).unwrap();
        record_visit(&conn, "https://a.example/", "A", 5000, Transition::Link).unwrap();
        record_visit(&conn, "https://b.example/", "B", 5000, Transition::Link).unwrap();
        record_visit(&conn, "https://new.example/", "New", 6000, Transition::Link).unwrap();

        // Page by page, one visit at a time, as "show earlier" goes on.
        let mut seen = Vec::new();
        let mut before = None;
        loop {
            let page = query_visits(&conn, "", before, 1).unwrap();
            let Some(last) = page.last() else { break };
            before = Some((last.visit_time, last.visit_id));
            seen.extend(page.iter().map(|visit| visit.title.clone()));
            assert!(seen.len() <= 4, "a visit came twice: {seen:?}");
        }
        assert_eq!(seen, ["New", "B", "A", "Old"]);

        // By the time alone the next page would begin below the millisecond
        // of "B", and "A" would never be listed.
        let b = query_visits(&conn, "", None, 2).unwrap()[1].clone();
        assert_eq!(b.title, "B");
        let by_time = query_visits(&conn, "", Some((b.visit_time, i64::MIN)), 10).unwrap();
        assert_eq!(
            by_time.iter().map(|v| v.title.as_str()).collect::<Vec<_>>(),
            ["Old"]
        );
        // With the search words too.
        let found = query_visits(&conn, "example", Some((b.visit_time, b.visit_id)), 10).unwrap();
        assert_eq!(
            found.iter().map(|v| v.title.as_str()).collect::<Vec<_>>(),
            ["A", "Old"]
        );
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
    fn yo_and_ye_are_one_letter_to_search() {
        let conn = conn();
        let now = 100 * DAY;
        record_visit(
            &conn,
            "https://kino.example/",
            "Ёжик в тумане",
            now,
            Transition::Link,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://shop.example/",
            "Елки и игрушки",
            now,
            Transition::Link,
        )
        .unwrap();
        for typed in ["ежик", "ЁЖИК", "ёжик"] {
            let found = suggest(&conn, typed, now, 6).unwrap();
            assert_eq!(found.len(), 1, "{typed}");
            assert_eq!(found[0].url, "https://kino.example/");
        }
        assert_eq!(
            suggest(&conn, "ёлки", now, 6).unwrap()[0].url,
            "https://shop.example/"
        );
        assert_eq!(fold("Ёлка ЕЛКА"), "елка елка");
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
    fn hide_top_site_hides_tile_without_deleting_history() {
        let mut conn = conn();
        record_visit(&conn, "https://a.example/page", "A", 100, Transition::Typed).unwrap();
        record_visit(&conn, "https://b.example/", "B", 200, Transition::Link).unwrap();
        hide_top_site(&conn, "a.example").unwrap();

        let top = top_sites(&conn, 8).unwrap();
        assert_eq!(top.len(), 1);
        assert_eq!(top[0].host, "b.example");
        // All visits and autocomplete data for the hidden site stay in history.
        let kept = find_url(&conn, "https://a.example/page").unwrap();
        assert!(kept.is_some());
        assert_eq!(counts(&conn).unwrap(), (2, 2));

        // Clearing all history forgets the hidden list too so revisiting can surface it again.
        clear(&mut conn).unwrap();
        record_visit(&conn, "https://a.example/page", "A", 300, Transition::Link).unwrap();
        let top_after_clear = top_sites(&conn, 8).unwrap();
        assert_eq!(top_after_clear.len(), 1);
        assert_eq!(top_after_clear[0].host, "a.example");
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
    fn stale_history_selection_never_deletes_reused_row_ids() {
        let mut conn = conn();
        for url in ["https://keep.example/", "https://old.example/"] {
            record_visit(&conn, url, "Page", 42, Transition::Link).unwrap();
        }
        let old = query_visits(&conn, "", None, 10).unwrap();
        delete_url(&conn, old[0].url_id).unwrap();
        record_visit(&conn, "https://new.example/", "Page", 42, Transition::Link).unwrap();
        let now = query_visits(&conn, "", None, 10).unwrap();
        assert_eq!(old[0].url_id, now[0].url_id);
        assert_eq!(old[0].visit_id, now[0].visit_id);
        let ids: Vec<_> = old.iter().map(|v| v.visit_id).collect();
        let stamps: Vec<_> = old.iter().map(Visit::stamp).collect();
        assert!(!delete_displayed(&mut conn, &ids, &stamps).unwrap());
        assert!(!delete_displayed(&mut conn, &ids[..1], &stamps[..1]).unwrap());
        assert!(!delete_displayed_url(&conn, old[0].url_id, &old[0].url).unwrap());
        assert_eq!(query_visits(&conn, "", None, 10).unwrap(), now);
        assert!(delete_displayed(&mut conn, &ids[1..], &stamps[1..]).unwrap());
        assert!(delete_displayed_url(&conn, now[0].url_id, &now[0].url).unwrap());
        assert_eq!(counts(&conn).unwrap(), (0, 0));
    }

    #[test]
    fn privacy_clear_is_scoped_and_rolls_back_both_lists() {
        use crate::downloads::{self, DownloadState};
        let mut conn = conn();
        record_visit(
            &conn,
            "https://example.org/",
            "Normal",
            123,
            Transition::Link,
        )
        .unwrap();
        let create = |private, state| {
            let id =
                downloads::insert(&conn, "https://example.org/f", "file", "", 1, private).unwrap();
            if state == DownloadState::Completed {
                downloads::finish(&conn, id, state, None, None).unwrap();
            }
            id
        };
        let normal = create(false, DownloadState::Completed);
        let private = create(true, DownloadState::Completed);
        let live = create(true, DownloadState::InProgress);
        let mut epoch = ClearEpoch::default();
        let queued_snapshot = epoch.clone();
        assert_eq!(
            epoch.clear_records(&mut conn, true, true, true).unwrap(),
            None
        );
        assert!(
            downloads::get(&conn, normal).unwrap().is_some(),
            "private clear lost normal transfer"
        );
        assert!(downloads::get(&conn, private).unwrap().is_none());
        assert!(downloads::get(&conn, live).unwrap().is_some());
        assert_eq!(counts(&conn).unwrap(), (1, 1));
        conn.execute_batch("CREATE TEMP TRIGGER fail_clear BEFORE DELETE ON downloads BEGIN SELECT RAISE(ABORT, 'fixture error'); END;").unwrap();
        assert!(epoch.clear_records(&mut conn, true, true, false).is_err());
        assert_eq!(counts(&conn).unwrap(), (1, 1));
        assert!(downloads::get(&conn, normal).unwrap().is_some());
        assert!(!queued_snapshot.stale());
        conn.execute_batch("DROP TRIGGER fail_clear").unwrap();
        let serial = epoch
            .clear_records(&mut conn, true, true, false)
            .unwrap()
            .unwrap();
        assert_eq!(counts(&conn).unwrap(), (0, 0));
        assert!(downloads::get(&conn, normal).unwrap().is_none());
        assert!(downloads::get(&conn, live).unwrap().is_some());
        assert!(epoch.stale());
        epoch.acknowledge(serial);
        assert!(!epoch.stale());
        assert!(queued_snapshot.stale());
    }
    #[test]
    fn exit_history_and_download_cleanup_is_atomic_and_keeps_unrelated_settings() {
        let mut db = conn();
        let clear = crate::settings::ClearOnExit {
            history: true,
            downloads: true,
            ..Default::default()
        };
        record_visit(&db, "https://a.example/", "A", 100, Transition::Link).unwrap();
        let id =
            crate::downloads::insert(&db, "https://a.example/file", "path", "", 1, false).unwrap();
        for key in [
            crate::browser::SITE_ZOOM_KEY,
            crate::browser::volume::SITE_VOLUME_KEY,
            crate::browser::SITE_MUTE_KEY,
            "unrelated",
        ] {
            db.execute(
                "INSERT INTO site_settings (host,key,value) VALUES ('a.example',?1,'1')",
                [key],
            )
            .unwrap();
        }
        let count = |db: &Connection| {
            db.query_row("SELECT COUNT(*) FROM site_settings", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap()
        };
        db.execute_batch("CREATE TEMP TRIGGER fail_delete BEFORE DELETE ON downloads BEGIN SELECT RAISE(ABORT, 'fixture error'); END;").unwrap();
        assert!(clear_on_exit(&mut db, &clear).is_err());
        assert_eq!(count(&db), 4);
        assert_eq!(counts(&db).unwrap(), (1, 1));
        db.execute_batch("DROP TRIGGER fail_delete").unwrap();
        clear_on_exit(&mut db, &clear).unwrap();
        assert_eq!(count(&db), 1);
        assert_eq!(counts(&db).unwrap(), (0, 0));
        assert!(crate::downloads::get(&db, id).unwrap().is_none());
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

    fn imported(url: &str, title: &str, visits: i64, typed: i64, last: i64) -> ImportedPage {
        ImportedPage {
            url: url.into(),
            title: title.into(),
            visit_count: visits,
            typed_count: typed,
            last_visit: last,
        }
    }

    fn row(conn: &Connection, url: &str) -> (String, i64, i64, i64) {
        let found = find_url(conn, url).unwrap().expect(url);
        (
            found.title,
            found.visit_count,
            found.typed_count,
            found.last_visit,
        )
    }

    #[test]
    fn imported_pages_arrive_with_their_counts_and_show_as_one_visit() {
        let conn = conn();
        let stats = merge_imported(
            &conn,
            &[
                imported("https://a.example/", "A", 41, 7, 5_000),
                imported("https://b.example/x", "", 1, 0, 3_000),
            ],
        )
        .unwrap();
        assert_eq!(
            stats,
            MergeStats {
                added: 2,
                merged: 0,
                skipped: 0
            }
        );
        assert_eq!(row(&conn, "https://a.example/"), ("A".into(), 41, 7, 5_000));
        assert_eq!(
            find_url(&conn, "https://a.example/").unwrap().unwrap().host,
            "a.example"
        );
        // One visit each, at the time of the last visit: that is what the
        // history page lists.
        assert_eq!(counts(&conn).unwrap(), (2, 2));
        let visits = query_visits(&conn, "", None, 10).unwrap();
        assert_eq!(
            visits
                .iter()
                .map(|v| (v.url.as_str(), v.visit_time))
                .collect::<Vec<_>>(),
            [
                ("https://a.example/", 5_000),
                ("https://b.example/x", 3_000)
            ]
        );
        // Found by the address bar and by the search of the history page.
        assert_eq!(suggest(&conn, "a.exam", 6_000, 5).unwrap().len(), 1);
        assert_eq!(query_visits(&conn, "b.example", None, 10).unwrap().len(), 1);
    }

    #[test]
    fn merging_keeps_the_larger_count_and_the_later_visit() {
        let conn = conn();
        // Velocity's own record: three visits, the last one at 300.
        for (time, transition) in [
            (100, Transition::Typed),
            (200, Transition::Link),
            (300, Transition::Link),
        ] {
            record_visit(&conn, "https://own.example/", "Own title", time, transition).unwrap();
        }
        record_visit(
            &conn,
            "https://untitled.example/",
            "",
            900,
            Transition::Link,
        )
        .unwrap();

        let stats = merge_imported(
            &conn,
            &[
                // Seen more often and later by the other browser.
                imported("https://own.example/", "Their title", 10, 4, 700),
                // Seen less often and earlier.
                imported("https://untitled.example/", "A title at last", 1, 0, 400),
                imported("https://new.example/", "New", 2, 0, 50),
            ],
        )
        .unwrap();
        assert_eq!(
            stats,
            MergeStats {
                added: 1,
                merged: 2,
                skipped: 0
            }
        );
        // The larger count, the later time; Velocity's own title stays.
        assert_eq!(
            row(&conn, "https://own.example/"),
            ("Own title".into(), 10, 4, 700)
        );
        // Velocity's count and time were the larger and later ones; only
        // the missing title was filled in.
        assert_eq!(
            row(&conn, "https://untitled.example/"),
            ("A title at last".into(), 1, 0, 900)
        );
        assert_eq!(
            query_visits(&conn, "title at last", None, 10)
                .unwrap()
                .len(),
            1
        );
        // The later visit of the other browser is listed, the earlier one
        // is not: 3 + 1 visits of the first address, still 1 of the second.
        let times = |url: &str| -> Vec<i64> {
            let mut times: Vec<i64> = query_visits(&conn, "", None, 50)
                .unwrap()
                .into_iter()
                .filter(|visit| visit.url == url)
                .map(|visit| visit.visit_time)
                .collect();
            times.sort_unstable();
            times
        };
        assert_eq!(times("https://own.example/"), [100, 200, 300, 700]);
        assert_eq!(times("https://untitled.example/"), [900]);
        assert_eq!(counts(&conn).unwrap(), (3, 6));
    }

    #[test]
    fn merging_the_same_pages_again_changes_nothing() {
        let conn = conn();
        record_visit(&conn, "https://own.example/", "Own", 100, Transition::Link).unwrap();
        let pages = [
            imported("https://own.example/", "Their", 9, 2, 800),
            imported("https://a.example/", "A", 5, 1, 600),
            imported("https://b.example/", "B", 3, 0, 500),
        ];
        let first = merge_imported(&conn, &pages).unwrap();
        assert_eq!((first.added, first.merged), (2, 1));
        let snapshot = |conn: &Connection| -> Vec<(String, i64, i64, i64)> {
            pages.iter().map(|page| row(conn, &page.url)).collect()
        };
        let (rows, totals) = (snapshot(&conn), counts(&conn).unwrap());
        assert_eq!(totals, (3, 4));

        let second = merge_imported(&conn, &pages).unwrap();
        assert_eq!((second.added, second.merged), (0, 3));
        assert_eq!(snapshot(&conn), rows);
        assert_eq!(counts(&conn).unwrap(), totals, "no row and no visit twice");
    }

    #[test]
    fn an_address_given_twice_is_one_address() {
        let conn = conn();
        let stats = merge_imported(
            &conn,
            &[
                imported("https://a.example/", "A", 5, 0, 600),
                imported("https://a.example/", "A again", 8, 0, 400),
            ],
        )
        .unwrap();
        assert_eq!((stats.added, stats.merged), (1, 0));
        assert_eq!(row(&conn, "https://a.example/"), ("A".into(), 8, 0, 600));
        assert_eq!(counts(&conn).unwrap(), (1, 1));
    }

    #[test]
    fn what_is_not_a_web_page_is_not_merged_and_counts_are_kept_sane() {
        let conn = conn();
        let long = format!("https://example.com/{}", "a".repeat(3000));
        let stats = merge_imported(
            &conn,
            &[
                imported("chrome://settings/", "Settings", 3, 0, 100),
                imported("file:///C:/Users/me/secret.txt", "secret", 1, 0, 100),
                imported("javascript:alert(1)", "", 1, 0, 100),
                imported(
                    "https://velocity-internal.localhost/pages/settings.html",
                    "x",
                    1,
                    0,
                    100,
                ),
                imported(&long, "too long", 1, 0, 100),
                imported("https://no-time.example/", "never visited", 4, 0, 0),
                imported("https://huge.example/", "huge", i64::MAX, i64::MAX, 100),
                imported("https://negative.example/", "negative", -5, -5, 100),
            ],
        )
        .unwrap();
        assert_eq!(
            stats,
            MergeStats {
                added: 2,
                merged: 0,
                skipped: 6
            }
        );
        assert_eq!(counts(&conn).unwrap(), (2, 2));
        assert_eq!(
            row(&conn, "https://huge.example/"),
            ("huge".into(), 1_000_000, 1_000_000, 100)
        );
        assert_eq!(
            row(&conn, "https://negative.example/"),
            ("negative".into(), 1, 0, 100)
        );
        // The sums of the new tab page still work.
        assert_eq!(top_sites(&conn, 8).unwrap().len(), 2);
    }

    #[test]
    fn a_merge_that_fails_leaves_nothing_behind() {
        let conn = conn();
        conn.execute_batch(
            "CREATE TEMP TRIGGER refuse_one BEFORE INSERT ON history_urls
             WHEN NEW.url = 'https://refused.example/'
             BEGIN SELECT RAISE(ABORT, 'refused'); END;",
        )
        .unwrap();
        let result = merge_imported(
            &conn,
            &[
                imported("https://a.example/", "A", 1, 0, 100),
                imported("https://refused.example/", "R", 1, 0, 100),
                imported("https://b.example/", "B", 1, 0, 100),
            ],
        );
        assert!(result.is_err());
        assert_eq!(counts(&conn).unwrap(), (0, 0));
        // No transaction is left open behind the failure.
        assert!(conn.is_autocommit());
        merge_imported(&conn, &[imported("https://a.example/", "A", 1, 0, 100)]).unwrap();
        assert_eq!(counts(&conn).unwrap(), (1, 1));
    }

    #[test]
    fn a_merge_inside_a_transaction_goes_with_that_transaction() {
        let mut conn = conn();
        let tx = conn.transaction().unwrap();
        merge_imported(&tx, &[imported("https://a.example/", "A", 1, 0, 100)]).unwrap();
        assert!(
            !tx.is_autocommit(),
            "the caller's transaction is still open"
        );
        tx.rollback().unwrap();
        assert_eq!(counts(&conn).unwrap(), (0, 0));

        let tx = conn.transaction().unwrap();
        merge_imported(&tx, &[imported("https://a.example/", "A", 1, 0, 100)]).unwrap();
        tx.commit().unwrap();
        assert_eq!(counts(&conn).unwrap(), (1, 1));
    }

    #[test]
    fn deleting_visits_leaves_the_counters_of_other_addresses_alone() {
        let mut conn = conn();
        merge_imported(
            &conn,
            &[
                imported("https://often.example/", "Often", 50, 20, 1_000),
                imported("https://also.example/", "Also", 30, 0, 2_000),
            ],
        )
        .unwrap();
        record_visit(
            &conn,
            "https://own.example/",
            "Own",
            3_000,
            Transition::Link,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://own.example/",
            "Own",
            4_000,
            Transition::Typed,
        )
        .unwrap();
        // A page that was only ever reloaded has no visit of its own.
        record_visit(
            &conn,
            "https://reloaded.example/",
            "R",
            5_000,
            Transition::Reload,
        )
        .unwrap();

        // One visit of an address of Velocity's own is deleted...
        let visit = query_visits(&conn, "own.example", None, 10).unwrap()[1].visit_id;
        delete_visit(&mut conn, visit).unwrap();
        assert_eq!(
            row(&conn, "https://own.example/"),
            ("Own".into(), 1, 1, 4_000)
        );
        // ...and what came from the other browser still has its counts.
        assert_eq!(
            row(&conn, "https://often.example/"),
            ("Often".into(), 50, 20, 1_000)
        );
        assert_eq!(
            row(&conn, "https://also.example/"),
            ("Also".into(), 30, 0, 2_000)
        );
        // An address without any visit goes, as before.
        assert!(find_url(&conn, "https://reloaded.example/")
            .unwrap()
            .is_none());

        // The same holds for a range. The address that loses its only
        // visit goes; the other imported one is untouched.
        assert_eq!(delete_range(&mut conn, 1_500, 2_500).unwrap(), 1);
        assert!(find_url(&conn, "https://also.example/").unwrap().is_none());
        assert_eq!(
            row(&conn, "https://often.example/"),
            ("Often".into(), 50, 20, 1_000)
        );
        assert_eq!(counts(&conn).unwrap(), (2, 2));
        // An address whose visits are deleted in part is counted anew from
        // what it keeps.
        record_visit(
            &conn,
            "https://often.example/",
            "Often",
            6_000,
            Transition::Link,
        )
        .unwrap();
        assert_eq!(row(&conn, "https://often.example/").1, 51);
        assert_eq!(delete_range(&mut conn, 5_500, 6_500).unwrap(), 1);
        assert_eq!(
            row(&conn, "https://often.example/"),
            ("Often".into(), 1, 0, 1_000)
        );
    }

    #[test]
    fn address_bar_matches_all_words_before_the_candidate_cutoff() {
        let conn = conn();
        let tx = conn.unchecked_transaction().unwrap();
        for index in 0..SUGGEST_CANDIDATES {
            record_visit(
                &tx,
                &format!("https://popular.example/{index}"),
                "Ёлка % separated _",
                2,
                Transition::Typed,
            )
            .unwrap();
        }
        let target = "https://rare.example/";
        record_visit(&tx, target, r"Ёлка %_\", 1, Transition::Link).unwrap();
        tx.commit().unwrap();

        // All popular rows match the first word and outrank the rare row
        // by visit count. Punctuation in later words is a literal substring.
        let found = suggest(&conn, r"ЕЛКА %_\", 10, 6).unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].url, target);
    }

    #[test]
    fn quick_suggestion_candidates_are_those_of_the_whole_history() {
        let conn = conn();
        let tx = conn.unchecked_transaction().unwrap();
        for i in 0..6_000i64 {
            let url = format!("https://site{}.example/{i}", i % 97);
            let title = if i % 2 == 0 {
                "Alpha page"
            } else {
                "Beta page"
            };
            // Visit counts that tie often, so the order of ties is tested too.
            for _ in 0..(i % 5) {
                record_visit(&tx, &url, title, 1_000 + i % 13, Transition::Link).unwrap();
            }
            record_visit(&tx, &url, title, 1_000 + i % 13, Transition::Typed).unwrap();
        }
        tx.commit().unwrap();
        for word in ["a", "alpha", "beta", "site1", "site96", "/599", "nothing"] {
            let pattern = format!("%{}%", escape_like(word));
            let plain: Vec<Candidate> = conn
                .prepare(
                    "SELECT url, title, visit_count, typed_count, last_visit
                     FROM history_urls NOT INDEXED
                     WHERE search_text LIKE ?1 ESCAPE '\\'
                     ORDER BY (visit_count + typed_count * 2) DESC, last_visit DESC",
                )
                .unwrap()
                .query_map([&pattern], |row| {
                    Ok((
                        row.get(0)?,
                        row.get(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get(4)?,
                    ))
                })
                .unwrap()
                .collect::<rusqlite::Result<_>>()
                .unwrap();
            let found = suggestion_candidates(&conn, &pattern, &[]).unwrap();
            assert_eq!(found.len(), plain.len().min(SUGGEST_CANDIDATES), "{word}");
            // The same ranks in the same order; pages of equal rank may come
            // in either order, so the ranks are compared, and then the pages
            // of the ranks both lists hold in full.
            let rank = |c: &Candidate| (c.2 + 2 * c.3, c.4);
            assert_eq!(
                found.iter().map(rank).collect::<Vec<_>>(),
                plain.iter().take(found.len()).map(rank).collect::<Vec<_>>(),
                "{word}"
            );
            if let Some(last) = found.last().map(rank) {
                let mut a: Vec<&str> = found
                    .iter()
                    .filter(|c| rank(c) != last)
                    .map(|c| c.0.as_str())
                    .collect();
                let mut b: Vec<&str> = plain
                    .iter()
                    .filter(|c| rank(c) > last)
                    .map(|c| c.0.as_str())
                    .collect();
                a.sort_unstable();
                b.sort_unstable();
                assert_eq!(a, b, "{word}");
            }
        }
    }

    /// Timing of the address-bar and history-page queries on a large
    /// history. `cargo test --release --lib history_query_timing -- --ignored --nocapture`
    #[test]
    #[ignore]
    fn history_query_timing() {
        let conn = conn();
        let tx = conn.unchecked_transaction().unwrap();
        for i in 0..100_000i64 {
            let host = format!("site{}.example", i % 3000);
            let url = format!("https://{host}/path/{i}?q=article");
            let title = format!("Article number {i} on {host} about things");
            record_visit(&tx, &url, &title, 1_000_000 + i * 1000, Transition::Link).unwrap();
            if i % 3 == 0 {
                record_visit(&tx, &url, &title, 2_000_000 + i * 1000, Transition::Link).unwrap();
            }
        }
        tx.commit().unwrap();
        let now = 1_000_000 + 100_000 * 1000;
        for round in 0..2 {
            if round == 1 {
                conn.execute_batch(std::env::var("BENCH_SQL").unwrap_or_default().as_str())
                    .unwrap();
                eprintln!("-- after BENCH_SQL");
            }
            for text in ["a", "si", "site12", "article 4", "zzzz", "github"] {
                let started = std::time::Instant::now();
                let runs = 10;
                for _ in 0..runs {
                    suggest(&conn, text, now, 6).unwrap();
                }
                eprintln!(
                    "suggest {text:>10}: {:7.2} ms",
                    started.elapsed().as_secs_f64() * 1000.0 / runs as f64
                );
            }
            let started = std::time::Instant::now();
            top_sites(&conn, 8).unwrap();
            eprintln!(
                "top_sites:          {:7.2} ms",
                started.elapsed().as_secs_f64() * 1000.0
            );
            for text in ["", "site12", "zzzz"] {
                let started = std::time::Instant::now();
                query_visits(&conn, text, None, 100).unwrap();
                eprintln!(
                    "visits  {text:>10}: {:7.2} ms",
                    started.elapsed().as_secs_f64() * 1000.0
                );
            }
        }
    }

    #[test]
    fn newtab_sites_are_manual_unlimited_and_survive_history_clear() {
        let mut conn = conn();
        // Recording history does not add anything to newtab_sites.
        record_visit(
            &conn,
            "https://visited.example/",
            "Visited",
            1_000,
            Transition::Typed,
        )
        .unwrap();
        assert!(list_newtab_sites(&conn).unwrap().is_empty());

        // Disallowed URL schemes are rejected.
        assert!(add_newtab_site(&conn, "Bad", "javascript:alert(1)", 10)
            .unwrap()
            .is_none());

        // Unlimited count: more than 8 shortcuts can be added cleanly.
        let mut ids = Vec::new();
        for idx in 0..12 {
            let site = add_newtab_site(
                &conn,
                &format!("Site {idx}"),
                &format!("s{idx}.example"),
                10 + idx,
            )
            .unwrap()
            .unwrap();
            assert_eq!(site.url, format!("https://s{idx}.example/"));
            ids.push(site.id);
        }
        assert_eq!(list_newtab_sites(&conn).unwrap().len(), 12);

        // Edit and delete work, and clearing browsing history preserves shortcuts.
        assert_eq!(
            update_newtab_site(&conn, ids[0], "Updated", "https://updated.example/home").unwrap(),
            Ok(true)
        );
        assert!(delete_newtab_site(&conn, ids[1]).unwrap());
        clear(&mut conn).unwrap();

        let remaining = list_newtab_sites(&conn).unwrap();
        assert_eq!(remaining.len(), 11);
        assert_eq!(remaining[0].title, "Updated");
        assert_eq!(remaining[0].url, "https://updated.example/home");
        assert!(remaining.iter().all(|s| s.id != ids[1]));
        // Clearing history keeps nothing of it on the page either: no site
        // appears there by itself, and a deleted one never comes back.
        record_visit(&conn, "https://s1.example/", "S1", 2_000, Transition::Typed).unwrap();
        assert!(list_newtab_sites(&conn)
            .unwrap()
            .iter()
            .all(|s| s.id != ids[1]));
    }

    #[test]
    fn newtab_sites_can_be_reordered_and_put_back() {
        let mut conn = conn();
        let ids: Vec<i64> = ["a", "b", "c", "d"]
            .iter()
            .map(|name| {
                add_newtab_site(&conn, name, &format!("{name}.example"), 1)
                    .unwrap()
                    .unwrap()
                    .id
            })
            .collect();
        let order = |conn: &Connection| -> Vec<String> {
            list_newtab_sites(conn)
                .unwrap()
                .into_iter()
                .map(|s| s.title)
                .collect()
        };
        assert!(move_newtab_site(&mut conn, ids[3], 0).unwrap());
        assert_eq!(order(&conn), ["d", "a", "b", "c"]);
        assert!(move_newtab_site(&mut conn, ids[3], 99).unwrap());
        assert_eq!(order(&conn), ["a", "b", "c", "d"]);
        assert!(move_newtab_site(&mut conn, ids[0], 2).unwrap());
        assert_eq!(order(&conn), ["b", "c", "a", "d"]);
        // Undo of a delete: added again at the end, then moved back.
        assert!(delete_newtab_site(&conn, ids[2]).unwrap());
        assert_eq!(order(&conn), ["b", "a", "d"]);
        let again = add_newtab_site(&conn, "c", "c.example", 2)
            .unwrap()
            .unwrap();
        assert!(move_newtab_site(&mut conn, again.id, 1).unwrap());
        assert_eq!(order(&conn), ["b", "c", "a", "d"]);
        assert!(!move_newtab_site(&mut conn, 9_999, 0).unwrap());
    }

    #[test]
    fn startup_cache_is_bounded_and_stable_across_tied_timestamps() {
        let conn = conn();
        assert!(startup_favicons(&conn).unwrap().is_empty());
        for i in (0..503).rev() {
            conn.execute(
                "INSERT INTO favicons VALUES(?1,?2,?3)",
                params![format!("s{i:04}.test"), format!("icon-{i}"), (i * 43) % 70],
            )
            .unwrap();
        }
        let mut stmt = conn
            .prepare("SELECT host, data FROM favicons ORDER BY updated_at DESC, host LIMIT 400")
            .unwrap();
        let expected = stmt
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<(String, String)>>>()
            .unwrap();
        assert_eq!(expected.len(), 400);
        assert_eq!(startup_favicons(&conn).unwrap(), expected);
    }

    #[test]
    fn icon_batches_preserve_exact_matches_across_boundaries_and_www_aliases() {
        let conn = conn();
        let mut hosts = Vec::new();
        for n in 0..1030 {
            let host = format!("s{n}.example");
            hosts.extend([host.clone(), host.clone()]);
            if n % 3 != 0 {
                conn.execute(
                    "INSERT INTO favicons VALUES(?1, ?2, 1)",
                    params![format!("www.{host}"), format!("alternate-{n}")],
                )
                .unwrap();
            }
            if n % 3 == 2 {
                conn.execute(
                    "INSERT INTO favicons VALUES(?1, ?2, 2)",
                    params![host, format!("exact-{n}")],
                )
                .unwrap();
            }
        }
        hosts.extend([
            "www.s2.example".into(),
            String::new(),
            "a' OR 1=1 --".into(),
        ]);
        let icons = favicons_of(&conn, &hosts).unwrap();
        assert_eq!(icons["www.s2.example"], "alternate-2");
        assert!(!icons.contains_key(""));
        assert!(!icons.contains_key("a' OR 1=1 --"));
        for n in 0..1030 {
            let value = icons.get(&format!("s{n}.example")).cloned();
            let expected = match n % 3 {
                0 => None,
                1 => Some(format!("alternate-{n}")),
                _ => Some(format!("exact-{n}")),
            };
            assert_eq!(value, expected);
        }
    }

    #[test]
    fn a_shortcut_finds_its_stored_icon() {
        let conn = conn();
        conn.execute(
            "INSERT INTO favicons (host, data, updated_at) VALUES ('old.example', 'data:image/png;base64,AA==', 1)",
            [],
        )
        .unwrap();
        let icons = favicons_of(
            &conn,
            &[
                "old.example".to_string(),
                "none.example".to_string(),
                "none.example".to_string(),
                String::new(),
            ],
        )
        .unwrap();
        assert_eq!(icons.len(), 1);
        assert_eq!(icons["old.example"], "data:image/png;base64,AA==");
        conn.execute(
            "INSERT INTO favicons (host, data, updated_at) VALUES ('none.example', 'data:image/png;base64,AA==', 2)",
            [],
        )
        .unwrap();
        let now_present = favicons_of(&conn, &["none.example".to_string()]).unwrap();
        assert_eq!(now_present["none.example"], "data:image/png;base64,AA==");
        // Matching toggles `www.` so `www.old.example` finds `old.example`.
        let www = favicons_of(&conn, &["www.old.example".to_string()]).unwrap();
        assert_eq!(www["www.old.example"], "data:image/png;base64,AA==");
        assert!(favicon_hosts_match("youtube.com", "www.youtube.com"));
        assert!(!favicon_hosts_match("mail.google.com", "gemini.google.com"));
    }

    #[test]
    fn selected_visits_are_atomic_and_recount_each_url_once() {
        let mut conn = conn();
        let url = "https://one.example/";
        for i in 1..=4 {
            record_visit(&conn, url, "Page", i, Transition::Typed).unwrap();
        }
        let visits = query_visits(&conn, "", None, 10).unwrap();
        let ids = [
            visits[0].visit_id,
            visits[2].visit_id,
            visits[0].visit_id,
            -1,
        ];
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_update BEFORE UPDATE ON history_urls
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(delete_selected(&mut conn, &ids).is_err());
        assert_eq!(query_visits(&conn, "", None, 10).unwrap().len(), 4);
        conn.execute_batch("DROP TRIGGER fail_update").unwrap();
        let before = conn.total_changes();
        assert_eq!(delete_selected(&mut conn, &ids).unwrap(), 2);
        assert_eq!(conn.total_changes() - before, 3);
        let page = find_url(&conn, url).unwrap().unwrap();
        assert_eq!(
            (page.visit_count, page.typed_count, page.last_visit),
            (2, 2, 3)
        );
        assert_eq!(delete_selected(&mut conn, &ids).unwrap(), 0);
        assert_eq!(delete_selected(&mut conn, &[]).unwrap(), 0);
    }

    #[test]
    #[ignore = "manual timing of individual and bulk history deletion"]
    fn history_delete_timing() {
        for mode in ["individual", "batch", "validated batch"] {
            let mut conn = conn();
            for i in 1..=500 {
                record_visit(
                    &conn,
                    &format!("https://site{}.example/", i % 50),
                    "Page",
                    i,
                    Transition::Link,
                )
                .unwrap();
            }
            let visits = query_visits(&conn, "", None, 500).unwrap();
            let ids: Vec<_> = visits.iter().map(|v| v.visit_id).collect();
            let stamps: Vec<_> = visits.iter().map(Visit::stamp).collect();
            assert_eq!(ids.len(), 500);
            let start = std::time::Instant::now();
            match mode {
                "individual" => {
                    for id in ids {
                        delete_visit(&mut conn, id).unwrap();
                    }
                }
                "batch" => assert_eq!(delete_selected(&mut conn, &ids).unwrap(), ids.len()),
                _ => assert!(delete_displayed(&mut conn, &ids, &stamps).unwrap()),
            }
            eprintln!("{mode}: {:?}", start.elapsed());
            assert!(query_visits(&conn, "", None, 1).unwrap().is_empty());
        }
    }

    #[test]
    fn delete_visit_and_range_only_touch_affected_urls() {
        let mut conn = conn();
        for i in 0..500 {
            record_visit(
                &conn,
                &format!("https://site{i}.example/"),
                "Page",
                1_000 + i * 10,
                if i % 2 == 0 {
                    Transition::Typed
                } else {
                    Transition::Link
                },
            )
            .unwrap();
        }
        // Add a second visit to site0 so deleting one updates counters instead of deleting the URL.
        record_visit(
            &conn,
            "https://site0.example/",
            "Page",
            9_000,
            Transition::Typed,
        )
        .unwrap();

        let visits = query_visits(&conn, "site0.example", None, 10).unwrap();
        assert_eq!(visits.len(), 2);
        let before = conn.total_changes();
        delete_visit(&mut conn, visits[0].visit_id).unwrap();
        // Only the visit row and its single history_urls row were modified.
        assert_eq!(conn.total_changes() - before, 2);
        let u0 = find_url(&conn, "https://site0.example/").unwrap().unwrap();
        assert_eq!(
            (u0.visit_count, u0.typed_count, u0.last_visit),
            (1, 1, 1_000)
        );

        // Deleting an empty range touches 0 rows.
        let before_empty = conn.total_changes();
        assert_eq!(delete_range(&mut conn, 50_000, 60_000).unwrap(), 0);
        assert_eq!(conn.total_changes(), before_empty);

        // Deleting a small range removes only those URLs and leaves the rest intact.
        let removed = delete_range(&mut conn, 1_000, 1_050).unwrap();
        assert_eq!(removed, 5);
        assert!(find_url(&conn, "https://site0.example/").unwrap().is_none());
        assert!(find_url(&conn, "https://site5.example/").unwrap().is_some());
        assert_eq!(counts(&conn).unwrap(), (495, 495));
    }

    #[test]
    fn batch_delete_visits_and_clear_history_favicons_preserve_unmatched_rows() {
        let mut conn = conn();
        // Imported URL with inflated count that must not be touched by deleting other rows.
        merge_imported(
            &conn,
            &[ImportedPage {
                url: "https://imported.example/".into(),
                title: "Imported".into(),
                visit_count: 500,
                typed_count: 50,
                last_visit: 90_000,
            }],
        )
        .unwrap();
        // Two URLs: one emptied by range delete, one partially retained.
        record_visit(
            &conn,
            "https://drop.example/",
            "Drop",
            1_000,
            Transition::Link,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://keep.example/",
            "Keep",
            1_000,
            Transition::Link,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://keep.example/",
            "Keep",
            5_000,
            Transition::Typed,
        )
        .unwrap();

        assert_eq!(delete_range(&mut conn, 500, 2_000).unwrap(), 2);
        assert!(find_url(&conn, "https://drop.example/").unwrap().is_none());
        let kept = find_url(&conn, "https://keep.example/").unwrap().unwrap();
        assert_eq!(
            (kept.visit_count, kept.typed_count, kept.last_visit),
            (1, 1, 5_000)
        );
        let imported = find_url(&conn, "https://imported.example/")
            .unwrap()
            .unwrap();
        assert_eq!((imported.visit_count, imported.typed_count), (500, 50));

        // Favicons: keep only bookmarked and newtab-site hosts on clear().
        crate::bookmarks::add(
            &conn,
            crate::bookmarks::BAR_ID,
            "BM",
            Some("https://bm.example/"),
            None,
        )
        .unwrap();
        add_newtab_site(&conn, "NT", "https://nt.example/", 1).unwrap();
        for host in ["bm.example", "nt.example", "gone1.example", "gone2.example"] {
            conn.execute(
                "INSERT INTO favicons (host, data, updated_at) VALUES (?1, 'icon', 1)",
                [host],
            )
            .unwrap();
        }
        clear(&mut conn).unwrap();
        let mut remaining: Vec<String> = conn
            .prepare("SELECT host FROM favicons ORDER BY host")
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        remaining.sort();
        assert_eq!(remaining, vec!["bm.example", "nt.example"]);

        // Clearing with no bookmarks/newtab sites wipes all remaining favicons.
        conn.execute("DELETE FROM bookmarks WHERE id > 2", [])
            .unwrap();
        conn.execute("DELETE FROM newtab_sites", []).unwrap();
        clear(&mut conn).unwrap();
        let left: i64 = conn
            .query_row("SELECT COUNT(*) FROM favicons", [], |r| r.get(0))
            .unwrap();
        assert_eq!(left, 0);
    }

    #[test]
    fn fold_handles_ascii_cyrillic_and_yo() {
        assert_eq!(fold("GitHub.COM/Rust"), "github.com/rust");
        assert_eq!(fold("Ёжик и ёлка"), "ежик и елка");
        assert_eq!(fold("ПРИВЕТ, Мир!"), "привет, мир!");
        assert_eq!(fold(""), "");
    }

    #[test]
    fn suggest_deduplicates_and_bounds_long_multi_word_queries() {
        let extra = suggest_remaining_words(
            "rust",
            [
                "rust", "book", "book", "w01", "w02", "w03", "w04", "w05", "w06", "w07", "w08",
                "w09", "w10", "w11", "w12", "w13", "w14", "w15", "w16", "w17",
            ]
            .into_iter(),
        );
        assert_eq!(extra.len(), 16);
        assert_eq!(extra[0], "book");
        assert!(!extra.contains(&"rust"));
        assert!(!extra.contains(&"w16"));

        let conn = conn();
        record_visit(
            &conn,
            "https://doc.rust-lang.org/",
            "The Rust Book",
            1000,
            Transition::Typed,
        )
        .unwrap();
        let hits = suggest(&conn, "rust rust book book", 1500, 5).unwrap();
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].url, "https://doc.rust-lang.org/");
    }

    #[test]
    fn merge_imported_skips_redundant_updates_and_rolls_back_on_error() {
        let conn = conn();
        let pages = vec![ImportedPage {
            url: "https://example.org/a".into(),
            title: "Alpha".into(),
            visit_count: 5,
            typed_count: 2,
            last_visit: 1000,
        }];
        let first = merge_imported(&conn, &pages).unwrap();
        assert_eq!(
            first,
            MergeStats {
                added: 1,
                merged: 0,
                skipped: 0
            }
        );
        let before = conn.total_changes();
        let second = merge_imported(&conn, &pages).unwrap();
        assert_eq!(
            second,
            MergeStats {
                added: 0,
                merged: 1,
                skipped: 0
            }
        );
        assert_eq!(conn.total_changes(), before);

        // Trigger fails mid-batch: no partial rows should remain.
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_merge_second BEFORE INSERT ON history_urls
             WHEN NEW.url = 'https://example.org/boom'
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        let batch = vec![
            ImportedPage {
                url: "https://example.org/ok".into(),
                title: "OK".into(),
                visit_count: 1,
                typed_count: 0,
                last_visit: 2000,
            },
            ImportedPage {
                url: "https://example.org/boom".into(),
                title: "Boom".into(),
                visit_count: 1,
                typed_count: 0,
                last_visit: 2000,
            },
        ];
        assert!(merge_imported(&conn, &batch).is_err());
        assert!(find_url(&conn, "https://example.org/ok").unwrap().is_none());
    }

    #[test]
    fn clear_epoch_private_mode_never_clears_history_and_is_atomic() {
        let mut conn = conn();
        record_visit(
            &conn,
            "https://keep.example/",
            "Keep",
            100,
            Transition::Link,
        )
        .unwrap();
        let dl_id =
            crate::downloads::insert(&conn, "https://keep.example/f.zip", "f.zip", "", 10, false)
                .unwrap();
        crate::downloads::finish(
            &conn,
            dl_id,
            crate::downloads::DownloadState::Completed,
            None,
            None,
        )
        .unwrap();

        let epoch = ClearEpoch::default();
        // Private clear must never touch browsing history or bump epoch.
        assert_eq!(
            epoch.clear_records(&mut conn, true, false, true).unwrap(),
            None
        );
        assert_eq!(counts(&conn).unwrap(), (1, 1));
        assert!(!epoch.stale());

        // Trigger failure on downloads DELETE rolls back the history clear in the same tx.
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_dl_clear BEFORE DELETE ON downloads
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(epoch.clear_records(&mut conn, true, true, false).is_err());
        assert_eq!(counts(&conn).unwrap(), (1, 1));
        assert!(!epoch.stale());

        conn.execute_batch("DROP TRIGGER fail_dl_clear").unwrap();
        let serial = epoch
            .clear_records(&mut conn, true, true, false)
            .unwrap()
            .expect("normal history clear advances epoch");
        assert_eq!(serial, 1);
        assert!(epoch.stale());
        assert_eq!(counts(&conn).unwrap(), (0, 0));
    }

    #[test]
    fn move_newtab_site_skips_noop_writes_and_handles_clamping() {
        let mut conn = conn();
        let s1 = add_newtab_site(&conn, "One", "one.example", 1)
            .unwrap()
            .unwrap();
        let s2 = add_newtab_site(&conn, "Two", "two.example", 2)
            .unwrap()
            .unwrap();
        let s3 = add_newtab_site(&conn, "Three", "three.example", 3)
            .unwrap()
            .unwrap();
        assert_eq!((s1.position, s2.position, s3.position), (1, 2, 3));

        let before = conn.total_changes();
        assert!(move_newtab_site(&mut conn, s2.id, 1).unwrap());
        assert_eq!(conn.total_changes(), before);
        assert!(!move_newtab_site(&mut conn, 9999, 0).unwrap());

        assert!(move_newtab_site(&mut conn, s3.id, 99).unwrap());
        assert_eq!(conn.total_changes(), before);

        assert!(move_newtab_site(&mut conn, s3.id, 0).unwrap());
        let order: Vec<i64> = list_newtab_sites(&conn)
            .unwrap()
            .into_iter()
            .map(|s| s.id)
            .collect();
        assert_eq!(order, vec![s3.id, s1.id, s2.id]);
    }

    #[test]
    fn delete_displayed_rejects_stale_missing_and_mismatched_selections() {
        let mut conn = conn();
        record_visit(&conn, "https://a.example/", "A", 100, Transition::Link).unwrap();
        record_visit(&conn, "https://b.example/", "B", 200, Transition::Link).unwrap();
        let visits = query_visits(&conn, "", None, 10).unwrap();
        assert!(!delete_displayed(&mut conn, &[], &[]).unwrap());
        assert!(!delete_displayed(&mut conn, &[visits[0].visit_id], &[]).unwrap());
        assert!(
            !delete_displayed(&mut conn, &[visits[0].visit_id], &["wrongstamp".into()]).unwrap()
        );
        assert!(!delete_displayed(&mut conn, &[99999], &[visits[0].stamp()]).unwrap());
        assert_eq!(counts(&conn).unwrap().1, 2);
        assert!(delete_displayed(&mut conn, &[visits[0].visit_id], &[visits[0].stamp()]).unwrap());
        assert_eq!(counts(&conn).unwrap().1, 1);
    }

    #[test]
    fn add_newtab_site_rejects_unsafe_or_control_char_urls() {
        let conn = conn();
        for bad in [
            "",
            "   ",
            "javascript:alert(1)",
            "data:text/html,hi",
            "https://a.example/\nbad",
            "https://a.example/\0bad",
        ] {
            assert!(
                add_newtab_site(&conn, "Bad", bad, 1).unwrap().is_none(),
                "{bad:?}"
            );
        }
        assert!(add_newtab_site(
            &conn,
            "Long",
            &format!("https://a.example/{}", "x".repeat(2100)),
            1
        )
        .unwrap()
        .is_none());
    }

    #[test]
    fn delete_range_and_counts_on_large_history_stay_consistent() {
        let mut conn = conn();
        {
            let tx = conn.unchecked_transaction().unwrap();
            for i in 0..1_500i64 {
                let url = format!("https://s{}.example/p{i}", i % 100);
                record_visit(&tx, &url, &format!("Page {i}"), i * 10, Transition::Link).unwrap();
                if i % 3 == 0 {
                    record_visit(
                        &tx,
                        &url,
                        &format!("Page {i}"),
                        i * 10 + 100_000,
                        Transition::Typed,
                    )
                    .unwrap();
                }
            }
            // One reload-only URL with 0 visits.
            record_visit(
                &tx,
                "https://reload-only.example/",
                "R",
                500_000,
                Transition::Reload,
            )
            .unwrap();
            tx.commit().unwrap();
        }
        assert_eq!(counts(&conn).unwrap(), (1_501, 2_000));
        // Delete the first 500 Link visits (timestamps 0..5_000).
        let removed = delete_range(&mut conn, 0, 5_000).unwrap();
        assert_eq!(removed, 500);
        // Reload-only URL is dropped too; among i in 0..500, multiples of 3 (167) retain their Typed visit.
        assert_eq!(counts(&conn).unwrap(), (1_167, 1_500));
        let kept = find_url(&conn, "https://s0.example/p0").unwrap().unwrap();
        assert_eq!(
            (kept.visit_count, kept.typed_count, kept.last_visit),
            (1, 1, 100_000)
        );
        assert!(find_url(&conn, "https://s1.example/p1").unwrap().is_none());
        assert!(find_url(&conn, "https://reload-only.example/")
            .unwrap()
            .is_none());
    }

    #[test]
    fn delete_visits_rolls_back_cleanly_on_partial_failure() {
        let mut conn = conn();
        record_visit(&conn, "https://a.example/", "A", 10, Transition::Link).unwrap();
        record_visit(&conn, "https://b.example/", "B", 20, Transition::Link).unwrap();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_url_cleanup BEFORE DELETE ON history_urls
             BEGIN SELECT RAISE(ABORT, 'simulated cleanup failure'); END;",
        )
        .unwrap();
        assert!(delete_range(&mut conn, 0, 100).is_err());
        assert_eq!(counts(&conn).unwrap(), (2, 2));
        assert!(conn.is_autocommit());
    }

    #[test]
    fn favicons_of_and_startup_favicons_handle_large_cache_and_www_fallback() {
        let conn = conn();
        {
            let tx = conn.unchecked_transaction().unwrap();
            for i in 0..600i64 {
                tx.execute(
                    "INSERT INTO favicons (host, data, updated_at) VALUES (?1, ?2, ?3)",
                    params![
                        format!("www.s{i:04}.example"),
                        format!("icon-{i}"),
                        (i % 50) * 10
                    ],
                )
                .unwrap();
            }
            tx.commit().unwrap();
        }
        let startup = startup_favicons(&conn).unwrap();
        assert_eq!(startup.len(), 400);
        // Verify exact DESC updated_at, ASC host tie-breaking.
        assert_eq!(startup[0].0, "www.s0049.example");
        assert_eq!(startup[1].0, "www.s0099.example");

        let wanted = vec![
            "s0049.example".to_string(),
            "www.s0099.example".to_string(),
            "missing.example".to_string(),
            String::new(),
        ];
        let found = favicons_of(&conn, &wanted).unwrap();
        assert_eq!(found.len(), 2);
        assert_eq!(found["s0049.example"], "icon-49");
        assert_eq!(found["www.s0099.example"], "icon-99");
    }

    #[test]
    fn should_record_rejects_control_characters_and_record_visit_is_atomic() {
        for bad in [
            "https://example.com/\0nul",
            "https://example.com/\r\nheader",
            "https://example.com/\ttab",
            "https://example.com/\x7fdel",
        ] {
            assert!(!should_record(bad), "{bad:?}");
        }
        let mut conn = conn();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_visit_insert BEFORE INSERT ON history_visits
             BEGIN SELECT RAISE(ABORT, 'simulated visit insert failure'); END;",
        )
        .unwrap();
        assert!(record_visit(
            &conn,
            "https://atomic.example/",
            "Atomic",
            10,
            Transition::Typed
        )
        .is_err());
        assert_eq!(counts(&conn).unwrap(), (0, 0));
        assert!(conn.is_autocommit());
        conn.execute_batch("DROP TRIGGER fail_visit_insert")
            .unwrap();

        // Inverted range and extreme query boundaries stay safe and inert.
        assert_eq!(delete_range(&mut conn, i64::MAX, i64::MIN).unwrap(), 0);
        assert!(
            query_visits(&conn, "%_\\'\"", Some((i64::MIN, i64::MIN)), u32::MAX)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn day_boundaries_and_visit_window_modes_work_accurately() {
        let conn = conn();
        assert!(day_boundaries(&conn, std::iter::empty())
            .unwrap()
            .is_empty());

        // Space visits far enough apart (> 48h) so local calendar days are guaranteed distinct
        // regardless of timezone or DST transitions.
        let day1 = 1_700_000_000_000_i64;
        let day2 = day1 - 3 * 86_400_000;
        let day3 = day2 - 3 * 86_400_000;
        let bounds = day_boundaries(
            &conn,
            [day1, day1 + 1_000, day2, day3, day3 - 1_000].into_iter(),
        )
        .unwrap();
        assert_eq!(bounds.len(), 3);
        assert_eq!(
            bounds.iter().map(|(i, _)| *i).collect::<Vec<_>>(),
            vec![0, 2, 3]
        );
        assert!(bounds.iter().all(|(_, d)| d.len() == 10));

        record_visit(
            &conn,
            "https://alpha.example/one",
            "Alpha One",
            day3,
            Transition::Typed,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://alpha.example/one",
            "Alpha One",
            day2,
            Transition::Typed,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://alpha.example/two",
            "Alpha Two",
            day1,
            Transition::Typed,
        )
        .unwrap();
        record_visit(
            &conn,
            "https://beta.example/guide",
            "Beta Rust Guide",
            day1 + 500,
            Transition::Typed,
        )
        .unwrap();

        assert!(visit_window(&conn, "", None, 0, "url").unwrap().is_empty());

        let by_url = visit_window(&conn, "", None, 10, "url").unwrap();
        assert_eq!(by_url.len(), 3);
        assert_eq!(by_url[0].url, "https://beta.example/guide");
        assert_eq!(by_url[1].url, "https://alpha.example/two");
        assert_eq!(by_url[2].url, "https://alpha.example/one");
        assert_eq!(by_url[2].visit_time, day2);

        let paged = visit_window(
            &conn,
            "",
            Some((by_url[1].visit_time, by_url[1].visit_id)),
            1,
            "url",
        )
        .unwrap();
        assert_eq!(paged.len(), 1);
        assert_eq!(paged[0].url, "https://alpha.example/one");

        let by_host = visit_window(&conn, "", None, 10, "host").unwrap();
        assert_eq!(by_host.len(), 2);
        assert_eq!(by_host[0].host, "beta.example");
        assert_eq!(by_host[1].host, "alpha.example");
        assert_eq!(by_host[1].url, "https://alpha.example/two");

        let fuzzy = visit_window(&conn, "  BTR  ", None, 10, "fuzzy").unwrap();
        assert_eq!(fuzzy.len(), 1);
        assert_eq!(fuzzy[0].url, "https://beta.example/guide");

        let fuzzy_empty = visit_window(&conn, "   ", None, 10, "fuzzy").unwrap();
        assert_eq!(fuzzy_empty.len(), 4);
    }

    #[test]
    fn cached_icon_skips_non_text_and_oversized_entries() {
        let conn = conn();
        let oversized = format!("data:image/png;base64,{}", "A".repeat(512 * 1024));
        conn.execute(
            "INSERT INTO favicons (host, data, updated_at) VALUES (?1, ?2, 10)",
            ["good.example", "data:image/png;base64,OK"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO favicons (host, data, updated_at) VALUES (?1, X'FFFE', 11)",
            ["blob.example"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO favicons (host, data, updated_at) VALUES (?1, ?2, 12)",
            ["huge.example", oversized.as_str()],
        )
        .unwrap();
        conn.execute_batch(
            "INSERT INTO bookmarks (parent_id, position, is_folder, title, url, created_at)
             VALUES (1, 0, 0, 'Bad', X'FFFE', 1),
                    (1, 1, 0, 'Good', 'https://bm.example/page', 2);",
        )
        .unwrap();

        let startup = startup_favicons(&conn).unwrap();
        assert_eq!(
            startup,
            vec![(
                "good.example".to_string(),
                "data:image/png;base64,OK".to_string()
            )]
        );
        let found = favicons_of(
            &conn,
            &[
                "good.example".into(),
                "blob.example".into(),
                "huge.example".into(),
            ],
        )
        .unwrap();
        assert_eq!(found.len(), 1);
        assert!(found.contains_key("good.example"));

        let hosts = bookmarked_hosts(&conn).unwrap();
        assert_eq!(hosts.len(), 1);
        assert!(hosts.contains("bm.example"));
    }
}
