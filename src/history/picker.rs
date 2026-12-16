//! History section of Ctrl+Shift+A. Use the same scoring as the open and
//! closed tabs in ui/js/lib/tab-search.js, before sending titles and icons.
use super::{fold, query_visits, Connection, Result, Visit};
use std::collections::HashSet;

struct Word<'a> {
    text: &'a str,
    abbreviation: Option<Vec<u16>>,
}

impl<'a> Word<'a> {
    fn new(text: &'a str) -> Self {
        // JavaScript measures the gap and length limits in UTF-16 units.
        let len = text.encode_utf16().take(65).count();
        Self {
            text,
            abbreviation: (3..=64)
                .contains(&len)
                .then(|| text.encode_utf16().collect()),
        }
    }

    fn cost(&self, field: &str) -> Option<usize> {
        if let Some(at) = field.find(self.text) {
            return Some(usize::from(at != 0));
        }
        let word = self.abbreviation.as_ref()?;
        let mut best = None;
        let mut units = field.encode_utf16();
        while let Some(unit) = units.next() {
            if unit != word[0] {
                continue;
            }
            let mut rest = units.clone();
            let gaps = word[1..].iter().try_fold(0, |sum, &ch| {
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

fn score(visit: &Visit, words: &[Word<'_>]) -> Option<(bool, usize)> {
    let title = fold(&visit.title);
    let url = fold(&visit.url);
    let mut fuzzy = false;
    let mut total = 0;
    for word in words {
        // Each word must fit a single field, even when other words match
        // the other field. A literal match always beats an abbreviation.
        let cost = [word.cost(&title), word.cost(&url)]
            .into_iter()
            .flatten()
            .min()?;
        fuzzy |= cost > 1;
        total += cost;
    }
    Some((fuzzy, total))
}

/// Literal candidates can come from the entire history. Only inspect the
/// latest hundred visits for abbreviations. Keep input order for equal scores.
pub fn tab_search(conn: &Connection, text: &str, limit: u32) -> Result<Vec<Visit>> {
    let query = fold(text);
    let words: Vec<_> = query.split_whitespace().map(Word::new).collect();
    let mut visits = query_visits(conn, text, None, limit)?;
    if words.iter().any(|word| word.abbreviation.is_some()) {
        visits.extend(query_visits(conn, "", None, 100)?);
    }
    let mut seen = HashSet::new();
    let mut ranked: Vec<_> = visits
        .into_iter()
        .filter(|v| seen.insert(v.url_id))
        .filter_map(|visit| score(&visit, &words).map(|key| (key, visit)))
        .collect();
    ranked.sort_by_key(|(key, _)| *key);
    Ok(ranked.into_iter().map(|(_, visit)| visit).collect())
}

/// Only attach icons for visible rows. Exclude open and recently closed tabs
/// before applying the ten-row limit so repeated URLs don't consume slots.
pub fn picker_rows<'a>(visits: &mut Vec<Visit>, displayed: impl Iterator<Item = &'a str>) {
    if visits.is_empty() {
        return;
    }
    let displayed: HashSet<_> = displayed.collect();
    visits.retain(|v| !displayed.contains(v.url.as_str()));
    visits.truncate(10);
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
}
