//! One window's most recent toolbar projection. Compare only the fields
//! the strip displays. In particular never cache a copy of a favicon.
use crate::tabs::{Tab, TabId, TabState};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;

#[derive(Debug, PartialEq, Serialize)]
struct Flags {
    loading: bool,
    pinned: bool,
    audible: bool,
    capture: u8,
    muted: bool,
    state: TabState,
}

impl From<&Tab> for Flags {
    fn from(tab: &Tab) -> Self {
        Self {
            loading: tab.loading,
            pinned: tab.pinned,
            audible: tab.audible,
            capture: tab.capture,
            muted: tab.muted,
            state: tab.state,
        }
    }
}

#[derive(Debug, Serialize)]
struct Row {
    #[serde(skip)]
    position: usize,
    id: TabId,
    title: String,
    url: String,
    context: String,
    #[serde(flatten)]
    flags: Flags,
}

impl Row {
    fn new(position: usize, tab: &Tab) -> Self {
        Self {
            position,
            id: tab.id,
            title: tab.title.clone(),
            url: tab.url.clone(),
            context: tab.context.clone(),
            flags: tab.into(),
        }
    }
}

#[derive(Default, Debug)]
pub struct ToolbarTabs {
    rows: Option<HashMap<TabId, Row>>,
}

// Group only the images needed for initial or newly inserted rows. A
// hundred restored tabs on one site need just one image on the wire.
#[derive(Default)]
struct Icons<'a>(HashMap<&'a str, Vec<TabId>>);

impl<'a> Icons<'a> {
    fn add(&mut self, tab: &'a Tab) {
        if let Some(data) = tab.favicon.as_deref() {
            self.0.entry(data).or_default().push(tab.id);
        }
    }

    fn write(self, snapshot: &mut Value) {
        if !self.0.is_empty() {
            snapshot["tab_icons"] = Value::Array(
                self.0
                    .into_iter()
                    .map(|(data, ids)| json!({"data":data, "ids":ids}))
                    .collect(),
            );
        }
    }
}

impl ToolbarTabs {
    /// A new document (or one recovering a missed revision) always starts
    /// with a complete array. Later revisions carry edits and, only when
    /// membership or order changed, the definitive sequence of IDs.
    pub fn write(&mut self, tabs: &[Tab], snapshot: &mut Value) {
        let mut icons = Icons::default();
        let Some(rows) = self.rows.as_mut() else {
            let mut rows = HashMap::with_capacity(tabs.len());
            let mut full = Vec::with_capacity(tabs.len());
            for (position, tab) in tabs.iter().enumerate() {
                let row = Row::new(position, tab);
                icons.add(tab);
                full.push(json!(row));
                rows.insert(tab.id, row);
            }
            icons.write(snapshot);
            self.rows = Some(rows);
            snapshot["tabs"] = Value::Array(full);
            return;
        };

        let mut reordered = rows.len() != tabs.len();
        let mut changes = Vec::new();
        let mut partial = false;
        for (position, tab) in tabs.iter().enumerate() {
            if let Some(row) = rows.get_mut(&tab.id) {
                let at = row.position;
                reordered |= at != position;
                row.position = position;
                if row.title == tab.title && row.url == tab.url && row.context == tab.context {
                    let flags = Flags::from(tab);
                    if row.flags != flags {
                        // Index the previous revision, even if this message also reorders tabs.
                        // Keep the text allocations in the cache and off the IPC channel.
                        row.flags = flags;
                        changes.push(json!({"id":tab.id, "at":at, "flags":row.flags}));
                        partial = true;
                    }
                } else {
                    row.title.clone_from(&tab.title);
                    row.url.clone_from(&tab.url);
                    row.context.clone_from(&tab.context);
                    row.flags = Flags::from(tab);
                    changes.push(json!(row));
                }
                continue;
            }
            icons.add(tab);
            reordered = true;
            let row = Row::new(position, tab);
            changes.push(json!(row));
            rows.insert(tab.id, row);
        }
        icons.write(snapshot);
        if reordered {
            rows.retain(|id, row| tabs.get(row.position).is_some_and(|tab| tab.id == *id));
        }
        // If every tab changed (often a single open tab), the original
        // array already carries the order and is smaller than a patch.
        if !partial && changes.len() == tabs.len() && (!tabs.is_empty() || reordered) {
            snapshot["tabs"] = Value::Array(changes);
        } else {
            if reordered {
                snapshot["tab_order"] =
                    Value::Array(tabs.iter().map(|tab| tab.id.into()).collect());
            }
            snapshot["tab_changes"] = Value::Array(changes);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn update(cache: &mut ToolbarTabs, tabs: &[Tab]) -> Value {
        let mut state = json!({});
        cache.write(tabs, &mut state);
        state
    }

    #[test]
    fn cached_icons_follow_new_tabs_once_per_image() {
        let mut cache = ToolbarTabs::default();
        let mut tabs: Vec<_> = (1..=100)
            .map(|id| {
                let mut tab = Tab::new(id, "https://example.com");
                tab.favicon = Some("shared image".into());
                tab
            })
            .collect();
        let first = update(&mut cache, &tabs);
        assert_eq!(
            first["tab_icons"][0]["ids"],
            json!((1..=100).collect::<Vec<_>>())
        );
        assert_eq!(first.to_string().matches("shared image").count(), 1);
        tabs.swap(0, 3);
        tabs[0].loading = true;
        assert!(update(&mut cache, &tabs).get("tab_icons").is_none());
        let mut added = Tab::new(101, "https://example.com");
        added.favicon = Some("shared image".into());
        tabs.push(added);
        assert_eq!(
            update(&mut cache, &tabs)["tab_icons"],
            json!([{"ids":[101], "data":"shared image"}])
        );
    }

    #[test]
    fn only_toolbar_fields_trigger_edits() {
        let mut cache = ToolbarTabs::default();
        let mut tabs = [Tab::new(1, "https://example.com/"), Tab::new(2, "b")];
        tabs[0].favicon = Some("large image".into());
        let first = update(&mut cache, &tabs);
        let mut row = first["tabs"][0].clone();
        assert_eq!(row.as_object().unwrap().len(), 10);
        assert!(row.get("favicon").is_none());
        tabs[0].blocked += 1;
        tabs[0].zoom = 1.5;
        assert_eq!(update(&mut cache, &tabs), json!({"tab_changes":[]}));
        macro_rules! edit {
            ($field:ident, $value:expr) => {{
                tabs[0].$field = $value;
                let delta = update(&mut cache, &tabs);
                let full = update(&mut ToolbarTabs::default(), &tabs);

                if let Some(flags) = delta["tab_changes"][0].get("flags") {
                    assert_eq!(delta, json!({"tab_changes":[{"id":1, "at":0, "flags":Flags::from(&tabs[0])}]}));
                    row.as_object_mut().unwrap().extend(flags.as_object().unwrap().clone());
                } else {
                    assert_eq!(delta, json!({"tab_changes":[full["tabs"][0]]}));
                    row = delta["tab_changes"][0].clone();
                }
                assert_eq!(row, full["tabs"][0]);
            }};
        }
        edit!(title, "Title".into());
        edit!(url, "https://example.org/".into());
        edit!(context, "proxy:1".into());
        edit!(loading, true);
        edit!(pinned, true);
        edit!(audible, true);
        edit!(capture, 3);
        edit!(capture, 2);
        edit!(capture, 0);
        edit!(muted, true);
        edit!(state, TabState::Sleeping);
    }

    #[test]
    fn flag_changes_use_previous_positions_without_resending_text() {
        let mut cache = ToolbarTabs::default();
        let mut tabs = [Tab::new(1, "https://example.com/"), Tab::new(2, "b")];
        tabs[0].title = "x".repeat(4096);
        update(&mut cache, &tabs);
        tabs.swap(0, 1);
        tabs[1].loading = true;
        tabs[0].muted = true;
        let delta = update(&mut cache, &tabs);
        assert_eq!(delta["tab_order"], json!([2, 1]));
        assert_eq!(
            delta["tab_changes"][1],
            json!({"id":1,"at":0,"flags":Flags::from(&tabs[1])})
        );
        assert_eq!(
            delta["tab_changes"][0],
            json!({"id":2,"at":1,"flags":Flags::from(&tabs[0])})
        );
        assert_eq!(update(&mut cache, &tabs), json!({"tab_changes":[]}));
        tabs[1].loading = false;
        assert_eq!(update(&mut cache, &tabs)["tab_changes"][0]["at"], 1);
    }

    #[test]
    fn order_changes_do_not_resend_unchanged_tabs() {
        let mut cache = ToolbarTabs::default();
        let mut tabs = vec![Tab::new(1, "a"), Tab::new(2, "b")];
        update(&mut cache, &tabs);
        tabs.swap(0, 1);
        assert_eq!(
            update(&mut cache, &tabs),
            json!({"tab_order":[2,1],"tab_changes":[]})
        );
        tabs[0] = Tab::new(3, "c");
        let replaced = update(&mut cache, &tabs);
        assert_eq!(replaced["tab_order"], json!([3, 1]));
        assert_eq!(replaced["tab_changes"][0]["id"], 3);
        assert_eq!(cache.rows.as_ref().unwrap().len(), 2);
        tabs.clear();
        assert_eq!(update(&mut cache, &tabs), json!({"tabs":[]}));
        assert!(cache.rows.unwrap().is_empty());
    }

    #[test]
    fn measure_tab_payloads() {
        for count in [1, 10, 20, 50, 100] {
            let mut tabs: Vec<_> = (1..=count)
                .map(|id| {
                    let mut tab = Tab::new(id, format!("https://s{id}.example/"));
                    tab.title = format!("Example {id}");
                    tab
                })
                .collect();
            let mut cache = ToolbarTabs::default();
            let size = |v: Value| serde_json::to_vec(&v).unwrap().len();
            let full = size(update(&mut cache, &tabs));
            let unchanged = size(update(&mut cache, &tabs));
            tabs[0].loading = true;
            let single = size(update(&mut cache, &tabs));
            tabs.pop();
            let close = size(update(&mut cache, &tabs));
            eprintln!("{count}: full={full} unchanged={unchanged} single={single} close={close}");
            assert!(unchanged < full);
            if count > 1 {
                assert!(single < full && close < full);
            }
        }
    }

    #[test]
    fn two_hundred_tab_deltas_handle_simultaneous_replace_and_empty_noop() {
        let mut cache = ToolbarTabs::default();
        let mut tabs: Vec<_> = (1..=200)
            .map(|id| {
                let mut tab = Tab::new(id, format!("https://s{id}.example/"));
                tab.title = format!("Tab {id}");
                tab.favicon = Some("shared-icon".into());
                tab
            })
            .collect();
        let full = update(&mut cache, &tabs);
        assert_eq!(full["tabs"].as_array().unwrap().len(), 200);
        assert_eq!(full["tab_icons"][0]["ids"].as_array().unwrap().len(), 200);

        // Steady-state no-op sends neither icons nor full list.
        assert_eq!(update(&mut cache, &tabs), json!({"tab_changes": []}));

        // Close first tab and append a new one (same length, different membership).
        tabs.remove(0);
        tabs.push(Tab::new(201, "https://s201.example/"));
        let replaced = update(&mut cache, &tabs);
        assert_eq!(replaced["tab_order"].as_array().unwrap().len(), 200);
        assert_eq!(replaced["tab_changes"].as_array().unwrap().len(), 1);
        assert_eq!(replaced["tab_changes"][0]["id"], 201);
        assert_eq!(cache.rows.as_ref().unwrap().len(), 200);
        assert!(!cache.rows.as_ref().unwrap().contains_key(&1));

        // Transition to empty sends `tabs: []`; subsequent empty stays a no-op patch.
        tabs.clear();
        assert_eq!(update(&mut cache, &tabs), json!({"tabs": []}));
        assert_eq!(update(&mut cache, &tabs), json!({"tab_changes": []}));
    }

    #[test]
    fn two_hundred_fifty_six_tab_inplace_text_and_flag_updates_match_full_snapshot() {
        let mut cache = ToolbarTabs::default();
        let mut tabs: Vec<_> = (1..=256)
            .map(|id| {
                let mut tab = Tab::new(id, format!("https://s{id}.example/"));
                tab.title = format!("Tab {id}");
                tab.favicon = Some("shared".into());
                tab
            })
            .collect();
        update(&mut cache, &tabs);

        // Mutate text/url/context in place on 5 tabs, flags on 3 tabs, and swap 2 tabs.
        for i in [0, 50, 100, 150, 255] {
            tabs[i].title = format!("Updated {i}");
            tabs[i].url = format!("https://updated-{i}.example/");
            tabs[i].context = "proxy:3".into();
        }
        tabs[10].loading = true;
        tabs[20].muted = true;
        tabs[30].state = TabState::Sleeping;
        tabs.swap(5, 200);

        let delta = update(&mut cache, &tabs);
        assert_eq!(delta["tab_order"].as_array().unwrap().len(), 256);
        assert_eq!(delta["tab_changes"].as_array().unwrap().len(), 8);
        assert!(delta.get("tab_icons").is_none());

        // Subsequent unchanged update produces an empty patch.
        assert_eq!(update(&mut cache, &tabs), json!({"tab_changes": []}));
        // Cached row count remains exact and updated row matches fresh snapshot.
        let full = update(&mut ToolbarTabs::default(), &tabs);
        let updated_row = delta["tab_changes"]
            .as_array()
            .unwrap()
            .iter()
            .find(|r| r["id"] == 1)
            .unwrap();
        assert_eq!(updated_row, &full["tabs"][0]);
    }
}
