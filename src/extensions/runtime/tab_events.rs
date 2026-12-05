//! The tab events extensions listen to (`tabs.onCreated`, `onUpdated`,
//! `onActivated`, `onRemoved`), worked out from the browser's tabs before
//! and after a change, and worded for one extension: what it may not see of
//! a tab (its address, title and icon without the `tabs` permission or a
//! host permission for its site) is left out, as in Chrome.

use serde_json::{json, Map, Value};

use super::tabs::{tab_json, TabInfo};

/// One change of the browser's tabs.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    Created(TabInfo),
    /// What changed of an existing tab: the tab as it is now, and the one
    /// it was.
    Updated {
        now: TabInfo,
        was: TabInfo,
    },
    Activated {
        tab: u64,
        window: u64,
    },
    Removed {
        tab: u64,
        window: u64,
        /// Its window closed with it: no tab of the window is left.
        window_closing: bool,
    },
}

/// The changes between `before` and `after`, in the order an extension
/// sees them: removed, created, updated, then activated.
pub fn changes(before: &[TabInfo], after: &[TabInfo]) -> Vec<Change> {
    let find = |list: &[TabInfo], id: u64| list.iter().find(|tab| tab.id == id).cloned();
    let mut out = Vec::new();
    for gone in before.iter().filter(|tab| find(after, tab.id).is_none()) {
        out.push(Change::Removed {
            tab: gone.id,
            window: gone.window_id,
            window_closing: !after.iter().any(|tab| tab.window_id == gone.window_id),
        });
    }
    for tab in after {
        match find(before, tab.id) {
            None => out.push(Change::Created(tab.clone())),
            Some(was) if was != *tab => out.push(Change::Updated {
                now: tab.clone(),
                was,
            }),
            Some(_) => {}
        }
    }
    for tab in after.iter().filter(|tab| tab.active) {
        let was_active = find(before, tab.id).is_some_and(|was| was.active);
        if !was_active {
            out.push(Change::Activated {
                tab: tab.id,
                window: tab.window_id,
            });
        }
    }
    out
}

/// The event (name and arguments) `change` is for an extension that may
/// see the tab's address (`with_url`), if there is one for it: an update
/// of only what it may not see is none.
pub fn event(change: &Change, with_url: bool) -> Option<(&'static str, Value)> {
    match change {
        Change::Created(tab) => Some(("tabs.onCreated", json!([tab_json(tab, with_url)]))),
        Change::Removed {
            tab,
            window,
            window_closing,
        } => Some((
            "tabs.onRemoved",
            json!([tab, {"windowId": window, "isWindowClosing": window_closing}]),
        )),
        Change::Activated { tab, window } => Some((
            "tabs.onActivated",
            json!([{"tabId": tab, "windowId": window}]),
        )),
        Change::Updated { now, was } => {
            let mut info = Map::new();
            if now.loading != was.loading {
                info.insert(
                    "status".into(),
                    json!(if now.loading { "loading" } else { "complete" }),
                );
            }
            if with_url {
                if now.url != was.url {
                    info.insert("url".into(), json!(now.url));
                }
                if now.title != was.title {
                    info.insert("title".into(), json!(now.title));
                }
                if now.favicon_url != was.favicon_url {
                    if let Some(icon) = &now.favicon_url {
                        info.insert("favIconUrl".into(), json!(icon));
                    }
                }
            }
            if now.pinned != was.pinned {
                info.insert("pinned".into(), json!(now.pinned));
            }
            if now.audible != was.audible {
                info.insert("audible".into(), json!(now.audible));
            }
            if now.muted != was.muted {
                info.insert("mutedInfo".into(), json!({"muted": now.muted}));
            }
            if now.discarded != was.discarded {
                info.insert("discarded".into(), json!(now.discarded));
            }
            if info.is_empty() {
                return None;
            }
            Some((
                "tabs.onUpdated",
                json!([now.id, Value::Object(info), tab_json(now, with_url)]),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u64, window: u64, url: &str) -> TabInfo {
        TabInfo {
            id,
            window_id: window,
            url: url.into(),
            title: "Title".into(),
            ..TabInfo::default()
        }
    }

    #[test]
    fn created_removed_and_activated_tabs_are_told_apart() {
        let mut a = tab(1, 1, "https://a.example/");
        a.active = true;
        let before = vec![
            a.clone(),
            tab(2, 1, "https://b.example/"),
            tab(3, 2, "https://c.example/"),
        ];
        let mut now_a = a.clone();
        now_a.active = false;
        let mut new = tab(4, 1, "https://d.example/");
        new.active = true;
        let after = vec![now_a.clone(), tab(2, 1, "https://b.example/"), new.clone()];
        let found = changes(&before, &after);
        assert_eq!(
            found,
            vec![
                Change::Removed {
                    tab: 3,
                    window: 2,
                    window_closing: true
                },
                Change::Updated { now: now_a, was: a },
                Change::Created(new),
                Change::Activated { tab: 4, window: 1 },
            ]
        );
        // Tab 1 only stopped being the active one: no onUpdated for it.
        assert_eq!(event(&found[1], true), None);
        assert_eq!(
            event(&found[0], false).unwrap(),
            (
                "tabs.onRemoved",
                json!([3, {"windowId": 2, "isWindowClosing": true}])
            )
        );
    }

    #[test]
    fn an_update_says_only_what_the_extension_may_see() {
        let was = tab(1, 1, "https://a.example/");
        let mut now = was.clone();
        now.url = "https://a.example/next".into();
        now.title = "Next".into();
        now.loading = true;
        let change = Change::Updated {
            now: now.clone(),
            was: was.clone(),
        };
        let (name, args) = event(&change, true).unwrap();
        assert_eq!(name, "tabs.onUpdated");
        assert_eq!(
            args[1],
            json!({"status": "loading", "url": "https://a.example/next", "title": "Next"})
        );
        assert_eq!(args[2]["url"], "https://a.example/next");
        let (_, args) = event(&change, false).unwrap();
        assert_eq!(args[1], json!({"status": "loading"}));
        assert_eq!(args[2].get("url"), None);
        // Only the address changed: nothing for an extension that may not
        // see it.
        let mut moved = was.clone();
        moved.url = "https://a.example/other".into();
        let change = Change::Updated { now: moved, was };
        assert_eq!(event(&change, false), None);
        assert!(event(&change, true).is_some());
    }

    #[test]
    fn a_window_closing_is_said_only_when_its_last_tab_goes() {
        let before = vec![tab(1, 1, "a"), tab(2, 1, "b")];
        let after = vec![tab(2, 1, "b")];
        assert_eq!(
            changes(&before, &after),
            vec![Change::Removed {
                tab: 1,
                window: 1,
                window_closing: false
            }]
        );
    }
}
