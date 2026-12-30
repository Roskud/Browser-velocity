//! In-memory search recall for the current document only. Query text is
//! never written to session state or included in periodic toolbar updates.
use super::BrowserWindow;
use crate::tabs::TabId;
use std::collections::VecDeque;

const PER_TAB: usize = 6;
const PER_WINDOW: usize = 32;

#[derive(Default)]
pub(super) struct Recent(VecDeque<(TabId, String)>);

impl Recent {
    fn record(&mut self, tab: TabId, query: &str, private: bool) {
        if private || query.trim().is_empty() || query.chars().count() > 512 {
            return;
        }
        let mut count = 0;
        self.0.retain(|(id, text)| {
            if *id != tab {
                return true;
            }
            if text == query {
                return false;
            }
            count += 1;
            count < PER_TAB
        });
        self.0.push_front((tab, query.to_owned()));
        self.0.truncate(PER_WINDOW);
    }

    fn queries(&self, tab: TabId) -> impl Iterator<Item = &str> {
        self.0
            .iter()
            .filter_map(move |(id, text)| (*id == tab).then_some(text.as_str()))
    }

    pub(super) fn remove(&mut self, tab: TabId) {
        self.0.retain(|(id, _)| *id != tab);
    }
}

impl BrowserWindow {
    pub(in crate::browser) fn recent_find_queries(&self) -> Vec<&str> {
        self.strip
            .active_id()
            .into_iter()
            .flat_map(|tab| self.recent_find.queries(tab))
            .collect()
    }

    pub(in crate::browser) fn remember_find(&mut self) {
        if let Some(tab) = self.strip.active_id() {
            self.recent_find.record(tab, &self.find.text, self.private);
        }
    }

    pub(in crate::browser) fn clear_recent_find(&mut self) {
        if self.find.open {
            if let Some(tab) = self.strip.active_id() {
                self.recent_find.remove(tab);
            }
            self.find_in_page("", false);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recall_is_document_local_and_skips_private_and_empty_queries() {
        let mut history = Recent::default();
        for (tab, text) in [(1, "one"), (2, "other"), (1, "two"), (1, "one"), (1, "  ")] {
            history.record(tab, text, false);
        }
        history.record(1, "private", true);
        history.record(1, &"ю".repeat(513), false);
        assert_eq!(history.queries(1).collect::<Vec<_>>(), ["one", "two"]);
        history.remove(1);
        assert_eq!(history.queries(1).count(), 0);
        assert_eq!(history.queries(2).next(), Some("other"));
    }

    #[test]
    fn recall_is_bounded_even_across_many_tabs() {
        let mut history = Recent::default();
        for i in 0..50 {
            history.record(1, &i.to_string(), false);
        }
        assert_eq!(history.queries(1).count(), PER_TAB);
        assert_eq!(history.queries(1).next(), Some("49"));
        for id in 2..100 {
            history.record(id, "example", false);
        }
        assert_eq!(history.0.len(), PER_WINDOW);
        assert_eq!(history.queries(1).count(), 0);
    }

    #[test]
    fn rerecording_promotes_query_and_enforces_exact_512_char_boundary() {
        let mut history = Recent::default();
        let exact = "я".repeat(512);
        let over = format!("{exact}!");
        history.record(3, "alpha", false);
        history.record(3, "beta", false);
        history.record(3, "alpha", false);
        assert_eq!(history.queries(3).collect::<Vec<_>>(), ["alpha", "beta"]);

        history.record(3, &exact, false);
        history.record(3, &over, false);
        assert_eq!(history.queries(3).next(), Some(exact.as_str()));
        assert_eq!(history.queries(3).count(), 3);

        history.remove(999);
        assert_eq!(history.queries(3).count(), 3);
    }
}
