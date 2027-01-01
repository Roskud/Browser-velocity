//! History section of Ctrl+Shift+A. Use the same scoring as the open and
//! closed tabs in ui/js/lib/tab-search.js, before sending titles and icons.
use super::{fold, query_visits, Connection, Result, Visit};
use std::collections::HashSet;

struct Word<'a> {
    text: &'a str,
    abbreviation: bool,
}

impl<'a> Word<'a> {
    fn new(text: &'a str) -> Self {
        // JavaScript measures the gap and length limits in UTF-16 units.
        let len = text.encode_utf16().take(65).count();
        Self {
            text,
            abbreviation: (3..=64).contains(&len),
        }
    }

    fn cost(&self, field: &str) -> Option<usize> {
        if let Some(at) = field.find(self.text) {
            return Some(usize::from(at != 0));
        }
        if !self.abbreviation {
            return None;
        }
        if field.is_ascii() && self.text.is_ascii() {
            let haystack = field.as_bytes();
            let needle = self.text.as_bytes();
            let mut best = None;
            let mut i = 0;
            while i < haystack.len() {
                if haystack[i] != needle[0] {
                    i += 1;
                    continue;
                }
                let mut pos = i + 1;
                let mut gaps = Some(0usize);
                for &ch in &needle[1..] {
                    let window_end = (pos + 4).min(haystack.len());
                    match haystack[pos..window_end].iter().position(|&b| b == ch) {
                        Some(gap) => {
                            gaps = gaps.map(|sum| sum + gap);
                            pos += gap + 1;
                        }
                        None => {
                            gaps = None;
                            break;
                        }
                    }
                }
                if let Some(total) = gaps {
                    best = Some(best.map_or(2 + total, |old: usize| old.min(2 + total)));
                }
                i += 1;
            }
            return best;
        }
        let mut best = None;
        let mut word = self.text.encode_utf16();
        let first = word.next()?;
        let mut units = field.encode_utf16();
        while let Some(unit) = units.next() {
            if unit != first {
                continue;
            }
            let mut rest = units.clone();
            let gaps = word.clone().try_fold(0, |sum, ch| {
                rest.by_ref()
                    .take(4)
                    .position(|next| next == ch)
                    .map(|gap| sum + gap)
            });
            if let Some(gaps) = gaps {
                best = Some(best.map_or(2 + gaps, |old: usize| old.min(2 + gaps)));
            }
        }
        best
    }
}

fn score(title: &str, url: &str, words: &[Word<'_>]) -> Option<(bool, usize)> {
    score_folded(&super::folded(title), &super::folded(url), words)
}

fn score_folded(title: &str, url: &str, words: &[Word<'_>]) -> Option<(bool, usize)> {
    let mut fuzzy = false;
    let mut total = 0;
    for word in words {
        // Each word must fit a single field, even when other words match
        // the other field. A literal match always beats an abbreviation.
        let cost = [word.cost(title), word.cost(url)]
            .into_iter()
            .flatten()
            .min()?;
        fuzzy |= cost > 1;
        total += cost;
    }
    Some((fuzzy, total))
}

/// A popup owns an immutable snapshot. Fold each field only once and
/// sort IDs rather than copying titles and URLs into every response.
pub struct TabSearchIndex {
    open: Vec<IndexedTab>,
    closed: Vec<IndexedTab>,
}

struct IndexedTab {
    id: u64,
    title: String,
    url: String,
}

impl IndexedTab {
    fn new(id: u64, title: &str, url: &str) -> Self {
        Self {
            id,
            title: fold(title),
            url: fold(url),
        }
    }
}

impl TabSearchIndex {
    pub fn new(strip: &crate::tabs::TabStrip, private: bool) -> Self {
        Self {
            open: strip
                .tabs()
                .iter()
                .map(|t| IndexedTab::new(t.id, &t.title, &t.url))
                .collect(),
            closed: strip
                .closed_entries()
                .take(if private {
                    0
                } else {
                    crate::tabs::CLOSED_TABS_LIMIT
                })
                .map(|(id, t)| IndexedTab::new(id, &t.title, &t.url))
                .collect(),
        }
    }

    pub fn ranked(&self, query: &str) -> serde_json::Value {
        let folded = super::folded(query);
        // Keep repeated words as weights, as in the original local picker.
        let words: Vec<_> = folded.split_whitespace().map(Word::new).collect();
        let rank = |entries: &[IndexedTab]| {
            if words.is_empty() {
                return serde_json::Value::Array(entries.iter().map(|row| row.id.into()).collect());
            }
            // Position is the final tie breaker so an in-place unstable sort
            // produces exactly the same order as the original stable sort.
            let mut hits = Vec::with_capacity(entries.len());
            for (position, row) in entries.iter().enumerate() {
                if let Some(key) = score_folded(&row.title, &row.url, &words) {
                    hits.push((key, position));
                }
            }
            hits.sort_unstable();
            serde_json::Value::Array(
                hits.into_iter()
                    .map(|(_, i)| entries[i].id.into())
                    .collect(),
            )
        };
        let mut out = serde_json::Map::with_capacity(2);
        out.insert("open".into(), rank(&self.open));
        out.insert("closed".into(), rank(&self.closed));
        serde_json::Value::Object(out)
    }
}

/// Deduplicates and bounds query words to match `visit_search_patterns` (max 8).
fn picker_words(query: &str) -> Vec<Word<'_>> {
    if query.is_empty() {
        return Vec::new();
    }
    let mut seen: Vec<Word<'_>> = Vec::with_capacity(8);
    for word in query.split_whitespace() {
        if !seen.iter().any(|w| w.text == word) {
            seen.push(Word::new(word));
            if seen.len() >= 8 {
                break;
            }
        }
    }
    seen
}

/// Compile once per worker request. The stored search_text is already folded.
pub(crate) fn matches_folded(query: &str) -> impl Fn(&str) -> bool + '_ {
    let words = picker_words(query);
    move |field| words.iter().all(|word| word.cost(field).is_some())
}

/// Literal candidates can come from the entire history. Only inspect the
/// latest hundred visits for abbreviations. Keep input order for equal scores.
pub fn tab_search(conn: &Connection, text: &str, limit: u32) -> Result<Vec<Visit>> {
    let query = super::folded(text);
    let words = picker_words(&query);
    let mut visits = addresses(conn, text, limit)?;
    if words.iter().any(|word| word.abbreviation) {
        visits.extend(query_visits(conn, "", None, 100)?);
    }
    let mut seen = HashSet::with_capacity(visits.len());
    let mut ranked: Vec<_> = visits
        .into_iter()
        .filter(|v| seen.insert(v.url_id))
        .filter_map(|visit| score(&visit.title, &visit.url, &words).map(|key| (key, visit)))
        .collect();
    ranked.sort_by_key(|(key, _)| *key);
    Ok(ranked.into_iter().map(|(_, visit)| visit).collect())
}

/// Limit distinct addresses, not visits. A site visited a hundred times
/// must not crowd every other literal result out of the candidate set.
fn addresses(conn: &Connection, text: &str, limit: u32) -> Result<Vec<Visit>> {
    let (filter, args) = search_filter(text, limit);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT v.id, u.id, u.url, u.title, u.host, v.visit_time
         FROM (SELECT id, url, title, host FROM history_urls
               WHERE visit_count > 0 {filter}
               ORDER BY last_visit DESC, id DESC LIMIT ?1) u
         JOIN history_visits v ON v.id = (
            SELECT id FROM history_visits WHERE url_id = u.id
            ORDER BY visit_time DESC, id DESC LIMIT 1)
         ORDER BY v.visit_time DESC, v.id DESC"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| {
        Ok(Visit {
            visit_id: r.get(0)?,
            url_id: r.get(1)?,
            url: r.get(2)?,
            title: r.get(3)?,
            host: r.get(4)?,
            visit_time: r.get(5)?,
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

fn search_filter(text: &str, limit: u32) -> (String, Vec<rusqlite::types::Value>) {
    use std::fmt::Write as _;

    let mut filter = String::new();
    let mut args = vec![i64::from(limit.min(1000)).into()];
    for pattern in super::visit_search_patterns(text) {
        let _ = write!(
            filter,
            " AND search_text LIKE ?{} ESCAPE '\\'",
            args.len() + 1
        );
        args.push(pattern.into());
    }
    (filter, args)
}

#[derive(Default, Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Scope {
    #[default]
    All,
    Bookmarks,
    History,
}

#[derive(serde::Serialize, Debug)]
pub struct Match {
    pub title: String,
    pub url: String,
    pub host: String,
    pub bookmark: bool,
}

fn bookmarks(conn: &Connection, text: &str) -> Result<Vec<Match>> {
    let (filter, args) = search_filter(text, 60);
    let mut stmt = conn.prepare_cached(&format!(
        "SELECT title, url FROM bookmarks WHERE is_folder = 0 AND url IS NOT NULL {filter}
         ORDER BY created_at DESC, id DESC LIMIT ?1"
    ))?;
    let rows = stmt.query_map(rusqlite::params_from_iter(args), |r| {
        Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))
    })?;
    let query = super::folded(text);
    let words = picker_words(&query);
    let mut ranked = Vec::new();
    for row in rows {
        let (title, url) = row?;
        if !crate::bookmarks::is_allowed_url(&url) {
            continue;
        }
        if let Some(key) = score(&title, &url, &words) {
            ranked.push((
                key,
                Match {
                    title,
                    host: crate::navigation::host_of(&url),
                    url,
                    bookmark: true,
                },
            ));
        }
    }
    ranked.sort_by_key(|(key, _)| *key);
    Ok(ranked.into_iter().map(|(_, m)| m).collect())
}

/// One database job for the popup. Source-specific requests skip the other
/// table and also allow browsing recent entries without typing a query.
pub fn saved_matches(conn: &Connection, text: &str, scope: Scope) -> Result<Vec<Match>> {
    if scope == Scope::All && text.trim().is_empty() {
        return Ok(Vec::new());
    }
    let mut items = if scope == Scope::History {
        Vec::new()
    } else {
        bookmarks(conn, text)?
    };
    if scope != Scope::Bookmarks {
        items.extend(tab_search(conn, text, 30)?.into_iter().map(|v| Match {
            url: v.url,
            host: v.host,
            title: v.title,
            bookmark: false,
        }));
    }
    Ok(items)
}

/// In the combined list prefer a saved bookmark to a duplicate history
/// entry. Explicit scopes remain useful even if the page is already open.
pub fn visible_matches<'a>(
    items: Vec<Match>,
    scope: Scope,
    displayed: impl Iterator<Item = &'a str>,
) -> Vec<Match> {
    let occupied: HashSet<_> = if scope == Scope::All {
        displayed.collect()
    } else {
        HashSet::new()
    };
    let mut bookmarks = 0;
    let mut visits = 0;
    let mut visible = Vec::<Match>::with_capacity(items.len().min(20));
    for item in items {
        let count = if item.bookmark {
            &mut bookmarks
        } else {
            &mut visits
        };
        let limit = match scope {
            Scope::All if item.bookmark => 5,
            Scope::All => 10,
            _ => 20,
        };
        if *count < limit
            && !occupied.contains(item.url.as_str())
            && !visible.iter().any(|m| m.url == item.url)
        {
            *count += 1;
            visible.push(item);
            if scope == Scope::All && bookmarks == 5 && visits == 10 {
                break;
            }
        }
    }
    visible
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounded_gaps_and_utf16_lengths_match_the_picker() {
        assert_eq!(Word::new("abc").cost("a---b---c"), Some(8));
        assert_eq!(Word::new("abc").cost("a----bc"), None);
        assert_eq!(Word::new("abc").cost("a--b-c a-bc"), Some(3));
        assert_eq!(Word::new("xy").cost("x-y"), None);
        assert_eq!(Word::new("a🌙").cost("a---🌙"), Some(5));
        assert_eq!(Word::new("abc").cost("a🌙🌙bc"), None);
        let long = "x".repeat(65);
        assert_eq!(Word::new(&long).cost(&long), Some(0));
        assert_eq!(Word::new(&long).cost(&format!("x-{}", &long[1..])), None);
    }

    #[test]
    fn picker_words_deduplicates_and_caps_at_eight() {
        let query = "alpha beta alpha gamma delta epsilon zeta eta theta iota";
        let words = picker_words(query);
        let texts: Vec<&str> = words.iter().map(|w| w.text).collect();
        assert_eq!(
            texts,
            vec!["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "eta", "theta"]
        );
    }

    #[test]
    fn visible_matches_respects_caps_and_deduplicates_urls() {
        let mk = |url: &str, bookmark: bool| Match {
            title: url.into(),
            url: url.into(),
            host: "example.org".into(),
            bookmark,
        };
        let items = vec![
            mk("https://example.org/open", true),
            mk("https://example.org/bm1", true),
            mk("https://example.org/bm1", false),
            mk("https://example.org/h1", false),
            mk("https://example.org/h1", false),
        ];
        let out = visible_matches(items, Scope::All, ["https://example.org/open"].into_iter());
        let urls: Vec<&str> = out.iter().map(|m| m.url.as_str()).collect();
        assert_eq!(
            urls,
            vec!["https://example.org/bm1", "https://example.org/h1"]
        );
    }

    #[test]
    fn word_cost_ascii_fast_path_matches_utf16_path() {
        for (needle, haystack, expected) in [
            ("gthb", "github", Some(4)),
            ("abc", "a---b---c", Some(8)),
            ("abc", "a----bc", None),
            ("abc", "a--b-c a-bc", Some(3)),
            ("abc", "xxabc", Some(1)),
            ("abc", "abc", Some(0)),
            ("abc", "def", None),
        ] {
            assert_eq!(
                Word::new(needle).cost(haystack),
                expected,
                "{needle:?} in {haystack:?}"
            );
        }
    }

    #[test]
    fn saved_matches_all_scope_empty_query_skips_and_literal_beats_abbreviation() {
        let conn = crate::storage::open_memory_connection(&crate::storage::PROFILE_SCHEMA).unwrap();
        crate::history::record_visit(
            &conn,
            "https://github.com/rust",
            "gthb notes",
            100,
            crate::history::Transition::Link,
        )
        .unwrap();
        crate::history::record_visit(
            &conn,
            "https://example.org/repo",
            "GitHub Repo",
            200,
            crate::history::Transition::Link,
        )
        .unwrap();
        crate::bookmarks::add(
            &conn,
            crate::bookmarks::BAR_ID,
            "Bookmark GH",
            Some("https://github.com/rust"),
            None,
        )
        .unwrap();
        assert!(saved_matches(&conn, "   ", Scope::All).unwrap().is_empty());
        assert_eq!(saved_matches(&conn, "", Scope::Bookmarks).unwrap().len(), 1);
        assert_eq!(saved_matches(&conn, "", Scope::History).unwrap().len(), 2);

        let hits = tab_search(&conn, "gthb", 30).unwrap();
        assert_eq!(hits.len(), 2);
        // Literal title match ("gthb notes") ranks ahead of abbreviation ("GitHub Repo").
        assert_eq!(hits[0].url, "https://github.com/rust");
        assert_eq!(hits[1].url, "https://example.org/repo");

        // Combined visible_matches prefers the bookmark over the duplicate history entry.
        let combined = saved_matches(&conn, "github", Scope::All).unwrap();
        let visible = visible_matches(combined, Scope::All, std::iter::empty());
        assert_eq!(visible[0].url, "https://github.com/rust");
        assert!(visible[0].bookmark);
        assert_eq!(
            visible
                .iter()
                .filter(|m| m.url == "https://github.com/rust")
                .count(),
            1
        );
    }

    #[test]
    fn tab_search_index_ranked_handles_empty_ties_private_and_unicode() {
        use crate::tabs::{InsertAt, Tab, TabStrip};
        let mut strip = TabStrip::new();
        let add = |strip: &mut TabStrip, url: &str, title: &str| {
            let id = strip.allocate_id();
            let mut tab = Tab::new(id, url);
            tab.title = title.into();
            strip.insert(tab, InsertAt::End, false);
            id
        };
        let id1 = add(&mut strip, "https://one.example/", "GitHub Docs");
        let id2 = add(&mut strip, "https://two.example/", "gthb notes");
        let id3 = add(&mut strip, "https://three.example/", "Ёжик в тумане");
        let closed_id = add(&mut strip, "https://closed.example/", "GitHub Closed");
        strip.close(closed_id, 100);

        let public = TabSearchIndex::new(&strip, false);
        assert_eq!(
            public.ranked("")["open"],
            serde_json::json!([id1, id2, id3])
        );
        assert_eq!(public.ranked("")["closed"].as_array().unwrap().len(), 1);
        // Literal match beats abbreviation; Cyrillic folds case & ё.
        assert_eq!(public.ranked("gthb")["open"], serde_json::json!([id2, id1]));
        assert_eq!(public.ranked("ЕЖИК")["open"], serde_json::json!([id3]));

        let private = TabSearchIndex::new(&strip, true);
        assert!(private.ranked("github")["closed"]
            .as_array()
            .unwrap()
            .is_empty());

        // Explicit scope ignores `displayed` and caps at 20 unique URLs.
        let many: Vec<Match> = (0..25)
            .map(|i| Match {
                title: format!("B{i}"),
                url: format!("https://b.example/{i}"),
                host: "b.example".into(),
                bookmark: true,
            })
            .collect();
        let scoped = visible_matches(many, Scope::Bookmarks, ["https://b.example/0"].into_iter());
        assert_eq!(scoped.len(), 20);
        assert_eq!(scoped[0].url, "https://b.example/0");
    }
}
