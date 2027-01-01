//! Compact tab data for the Performance page. Borrow strings until the IPC
//! reply is built and never serialize icons, routing or recently closed tabs.
use crate::tabs::{Tab, TabId, TabState};
use serde::Serialize;

#[derive(Serialize)]
pub struct TabReport<'a> {
    live: usize,
    asleep: usize,
    unloaded: usize,
    crashed: usize,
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
            crashed: 0,
            rows: Vec::with_capacity(tabs.len()),
        };
        for tab in tabs {
            match tab.state {
                TabState::Live => report.live += 1,
                TabState::Sleeping => report.asleep += 1,
                TabState::Unloaded => report.unloaded += 1,
                TabState::Crashed => report.crashed += 1,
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
            tab.favicon = Some("large".repeat(4096).into());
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
                tab.favicon = Some(format!("data:image/png;base64,{}", "A".repeat(2048)).into());
            }
            let (icons, with_icons) = measure(&tabs);
            assert_eq!(with_icons, compact);
            assert!(compact < plain && plain < icons);
            eprintln!("{n} tabs: old {plain} bytes ({icons} with icons), new {compact}");
        }
    }

    #[test]
    fn two_hundred_tab_report_keeps_exact_counts_and_omits_icons() {
        let tabs: Vec<Tab> = (0..200)
            .map(|i| {
                let mut tab = Tab::new(i + 1, format!("https://site-{i}.example/"));
                tab.title = format!("Site {i}");
                tab.state = match i % 4 {
                    0 => TabState::Live,
                    1 => TabState::Sleeping,
                    2 => TabState::Unloaded,
                    _ => TabState::Crashed,
                };
                tab.pinned = i < 10;
                tab.favicon = Some(format!("data:image/png;base64,{}", "B".repeat(1024)).into());
                tab
            })
            .collect();
        let report = json!(TabReport::collect(&tabs, |tab| !tab.pinned));
        assert_eq!(report["live"], 50);
        assert_eq!(report["asleep"], 50);
        assert_eq!(report["unloaded"], 50);
        assert_eq!(report["crashed"], 50);
        let rows = report["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 200);
        assert!(rows.iter().all(|row| row.get("favicon").is_none()));
        assert_eq!(
            rows.iter()
                .filter(|row| row["can_unload"].as_bool() == Some(true))
                .count(),
            // Unloaded tabs (50) cannot unload; pinned tabs 0..10 have 7 non-unloaded (0,1,3,4,5,7,8,9 = 8).
            150 - 8
        );
    }
}
