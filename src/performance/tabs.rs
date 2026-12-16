//! Compact tab data for the Performance page. Borrow strings until the IPC
//! reply is built and never serialize icons, routing or recently closed tabs.
use crate::tabs::{Tab, TabId, TabState};
use serde::Serialize;

#[derive(Serialize)]
pub struct TabReport<'a> {
    live: usize,
    asleep: usize,
    unloaded: usize,
    rows: Vec<Row<'a>>,
}

#[derive(Serialize)]
struct Row<'a> {
    id: TabId,
    title: &'a str,
    url: &'a str,
    state: TabState,
    can_unload: bool,
}

impl<'a> TabReport<'a> {
    pub fn collect(tabs: &'a [Tab], can_discard: impl Fn(&Tab) -> bool) -> Self {
        let mut report = Self {
            live: 0,
            asleep: 0,
            unloaded: 0,
            rows: Vec::with_capacity(tabs.len()),
        };
        for tab in tabs {
            match tab.state {
                TabState::Live => report.live += 1,
                TabState::Sleeping => report.asleep += 1,
                TabState::Unloaded => report.unloaded += 1,
                TabState::Crashed => {}
            }
            report.rows.push(Row {
                id: tab.id,
                title: &tab.title,
                url: &tab.url,
                state: tab.state,
                can_unload: tab.state != TabState::Unloaded && can_discard(tab),
            });
        }
        report
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn report_preserves_order_counts_and_actions_without_private_fields() {
        let mut tabs = Vec::new();
        for (id, state) in [
            (7, TabState::Sleeping),
            (2, TabState::Live),
            (9, TabState::Crashed),
            (3, TabState::Unloaded),
        ] {
            let mut tab = Tab::new(id, "https://пример.рф/");
            tab.title = "Пример".into();
            tab.state = state;
            tab.context = "proxy:123".into();
            tab.favicon = Some("large".repeat(4096));
            tabs.push(tab);
        }
        let report = json!(TabReport::collect(&tabs, |tab| tab.id != 2 && tab.id != 9));
        assert_eq!(report["live"], 1);
        assert_eq!(report["asleep"], 1);
        assert_eq!(report["unloaded"], 1);
        let rows = report["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 4);
        for (row, tab) in rows.iter().zip(&tabs) {
            assert_eq!(
                row,
                &json!({
                    "id": tab.id, "title": "Пример", "url": "https://пример.рф/",
                    "state": tab.state, "can_unload": tab.id == 7
                })
            );
        }
        assert_eq!(json!(TabReport::collect(&[], |_| true))["rows"], json!([]));
    }

    #[test]
    fn measure_performance_tab_payloads() {
        // Compare JSON bodies only. No icons, then 2 KiB of base64 per tab.
        for n in [1, 10, 20, 50, 100] {
            let mut tabs: Vec<_> = (1..=n)
                .map(|id| {
                    let mut tab = Tab::new(id, format!("https://example.org/{id}"));
                    tab.title = format!("Page {id}");
                    tab.state = TabState::Live;
                    tab
                })
                .collect();
            let measure = |tabs: &[Tab]| {
                let old = json!({"private":false,"tabs":tabs,"active":1,"closed_count":0,"closed":[],"views":n,"windows":[]});
                let new = json!({"tab_report":TabReport::collect(tabs, |tab| tab.id != 1)});
                (old.to_string().len(), new.to_string().len())
            };
            let (plain, compact) = measure(&tabs);
            for tab in &mut tabs {
                tab.favicon = Some(format!("data:image/png;base64,{}", "A".repeat(2048)));
            }
            let (icons, with_icons) = measure(&tabs);
            assert_eq!(with_icons, compact);
            assert!(compact < plain && plain < icons);
            eprintln!("{n} tabs: old {plain} bytes ({icons} with icons), new {compact}");
        }
    }
}
