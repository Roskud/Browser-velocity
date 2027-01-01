//! Compact snapshots for the tab context menu and Ctrl+Shift+A.
//! The menu travels with overlay.show and needs no follow-up requests.
use crate::tabs::{TabId, TabStrip, DEFAULT_CONTEXT};
use serde_json::{json, Value};

const MAX_MENU_WINDOWS: usize = 5;
const MAX_MENU_PROXIES: usize = 12;

pub fn menu<'a>(
    strip: &TabStrip,
    id: TabId,
    windows: impl Iterator<Item = (u64, &'a str)>,
    proxies: impl Iterator<Item = (i64, &'a str)>,
) -> Value {
    let Some(index) = strip.index_of(id) else {
        return Value::Null;
    };
    let tab = &strip.tabs()[index];
    let selected = tab.proxy_id();
    let mut windows_list = Vec::with_capacity(windows.size_hint().0.min(MAX_MENU_WINDOWS));
    let mut windows_more = 0usize;
    for (win_id, title) in windows {
        if windows_list.len() < MAX_MENU_WINDOWS {
            windows_list.push(json!({ "id": win_id, "title": title }));
        } else {
            windows_more += 1;
        }
    }
    let mut proxies_list = Vec::with_capacity(proxies.size_hint().0.min(MAX_MENU_PROXIES));
    let mut proxies_more = 0usize;
    for (proxy_id, name) in proxies {
        if proxies_list.len() < MAX_MENU_PROXIES {
            proxies_list.push(json!({
                "id": proxy_id, "name": name, "checked": selected == Some(proxy_id)
            }));
        } else {
            proxies_more += 1;
        }
    }
    let mut out = json!({
        "id": tab.id,
        "pinned": tab.pinned,
        "muted": tab.muted,
        "volume": tab.volume,
        "web_page": crate::navigation::is_web_url(&tab.url),
        "default_proxy": tab.context == DEFAULT_CONTEXT,
        "can_move": strip.len() > 1,
        "can_reopen": strip.closed().next().is_some(),
        "can_close_others": strip.other_ids(tab).next().is_some(),
        "can_close_right": strip.right_ids(index).next().is_some(),
        "duplicates": strip.duplicate_ids(tab).count(),
    });
    out["windows"] = Value::Array(windows_list);
    out["proxies"] = Value::Array(proxies_list);
    if windows_more > 0 {
        out["windows_more"] = json!(windows_more);
    }
    if proxies_more > 0 {
        out["proxies_more"] = json!(proxies_more);
    }
    out
}

/// Keep fuzzy scoring off the browser and database threads. One lazy
/// worker is shared across windows. Never block the event pump on a full queue.
#[cfg(any(shell, test))]
pub(crate) fn queue_search(job: impl FnOnce() + Send + 'static) -> bool {
    use std::sync::{mpsc, OnceLock};
    type Job = Box<dyn FnOnce() + Send>;
    static QUEUE: OnceLock<Option<mpsc::SyncSender<Job>>> = OnceLock::new();
    QUEUE
        .get_or_init(|| {
            let (tx, rx) = mpsc::sync_channel::<Job>(8);
            std::thread::Builder::new()
                .name("velocity-tab-search".into())
                .spawn(move || {
                    for job in rx {
                        job();
                    }
                })
                .ok()?;
            Some(tx)
        })
        .as_ref()
        .is_some_and(|tx| tx.try_send(Box::new(job)).is_ok())
}

pub fn search(strip: &TabStrip, private: bool) -> Value {
    let mut out = json!({"private":private,"active":strip.active_id()});
    out["tabs"] = Value::Array(
        strip
            .tabs()
            .iter()
            .map(|tab| {
                json!({
                    "id": tab.id,
                    "title": tab.title,
                    "url": tab.url,
                    "host": crate::navigation::host_of(&tab.url),
                })
            })
            .collect(),
    );
    out["closed"] = Value::Array(
        strip
            .closed_entries()
            .take(if private {
                0
            } else {
                crate::tabs::CLOSED_TABS_LIMIT
            })
            .map(|(id, tab)| {
                json!({
                    "closed_id": id,
                    "title": tab.title,
                    "url": tab.url,
                    "host": crate::navigation::host_of(&tab.url),
                })
            })
            .collect(),
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tabs::{InsertAt, Tab};

    fn sample(n: usize) -> TabStrip {
        let mut strip = TabStrip::new();
        for i in 1..=n {
            let mut tab = Tab::new(i as u64, format!("https://example.org/{i}"));
            tab.title = format!("Page {i}");
            strip.insert(tab, InsertAt::End, false);
        }
        strip
    }

    fn menu_for(strip: &TabStrip, id: TabId) -> Value {
        menu(strip, id, std::iter::empty(), std::iter::empty())
    }

    #[test]
    fn menu_matches_bulk_commands_including_pinned_and_active_duplicates() {
        let mut strip = sample(6);
        for id in [2, 3, 5] {
            strip.get_mut(id).unwrap().url = format!("https://example.org/1#{id}");
        }
        strip.set_pinned(2, true);
        strip.set_pinned(5, true);
        for active in strip.ids() {
            strip.activate(active);
            for id in strip.ids() {
                let data = menu_for(&strip, id);
                assert_eq!(data["can_close_others"], !strip.others(id).is_empty());
                assert_eq!(data["can_close_right"], !strip.right_of(id).is_empty());
                assert_eq!(data["duplicates"], strip.duplicates(id).len());
            }
        }
        strip.activate(1);
        assert_eq!(menu_for(&strip, 1)["duplicates"], 1);
        strip.close(3, 42);
        assert_eq!(menu_for(&strip, 1)["duplicates"], 0);
        assert_eq!(menu_for(&strip, 1)["can_reopen"], true);
        assert!(menu_for(&strip, 3).is_null());
    }

    #[test]
    fn menu_only_includes_the_choices_it_can_display() {
        let mut strip = sample(1);
        let tab = strip.get_mut(1).unwrap();
        tab.context = "proxy:7".into();
        tab.volume = 245;
        tab.muted = true;
        tab.favicon = Some("large".repeat(4096).into());
        let data = menu(
            &strip,
            1,
            (1..=9).map(|i| (i, "Window")),
            (1..=40).map(|i| (i, "Route")),
        );
        assert_eq!(data["windows"].as_array().unwrap().len(), 5);
        assert_eq!(data["windows_more"], 4);
        assert_eq!(data["proxies"].as_array().unwrap().len(), 12);
        assert_eq!(data["proxies_more"], 28);
        assert_eq!(
            data["proxies"][6],
            json!({"id":7,"name":"Route","checked":true})
        );
        assert_eq!(data["proxies"][0]["checked"], false);
        assert_eq!(data["volume"], 245);
        assert_eq!(data["muted"], true);
        assert_eq!(data["web_page"], true);
        for field in [
            "can_move",
            "can_reopen",
            "can_close_others",
            "can_close_right",
            "default_proxy",
        ] {
            assert_eq!(data[field], false);
        }
        for field in ["tabs", "closed", "url", "title", "favicon", "context"] {
            assert!(data.get(field).is_none());
        }
        strip.get_mut(1).unwrap().url = "velocity://settings".into();
        assert_eq!(menu_for(&strip, 1)["web_page"], false);
    }

    #[test]
    fn search_worker_runs_off_thread_and_reuses_one_worker() {
        let (tx, rx) = std::sync::mpsc::channel();
        for _ in 0..2 {
            let tx = tx.clone();
            assert!(queue_search(move || tx
                .send(std::thread::current().id())
                .unwrap()));
        }
        let first = rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap();
        assert_ne!(first, std::thread::current().id());
        assert_eq!(
            first,
            rx.recv_timeout(std::time::Duration::from_secs(5)).unwrap()
        );
    }

    #[test]
    fn search_index_keeps_snapshot_ids_private_boundaries_and_small_replies() {
        let mut strip = sample(256);
        for id in 245..=256 {
            strip.close(id, 500);
        }
        let index = crate::history::TabSearchIndex::new(&strip, false);
        let private = crate::history::TabSearchIndex::new(&strip, true);
        let full = search(&strip, false).to_string().len();
        let expected = strip
            .closed_entries()
            .take(crate::tabs::CLOSED_TABS_LIMIT)
            .map(|(id, _)| id)
            .collect::<Vec<_>>();
        strip.clear_closed();
        strip.get_mut(1).unwrap().title = "Renamed".into();
        let reply = index.ranked("page");
        assert_eq!(reply["closed"], json!(expected));
        assert_eq!(reply["open"].as_array().unwrap().len(), 244);
        assert_eq!(reply["open"][0], 1);
        assert_eq!(private.ranked("page")["closed"], json!([]));
        assert_eq!(index.ranked("Renamed")["open"], json!([]));
        let bytes = reply.to_string().len();
        assert!(bytes * 10 < full);
        eprintln!("256 tabs: snapshot {full}, ranked IDs {bytes}");
    }

    #[test]
    fn search_keeps_closed_ids_and_omits_icons_and_private_history() {
        let mut strip = sample(14);
        strip.get_mut(1).unwrap().favicon = Some("large".repeat(4096).into());
        for id in 3..=14 {
            strip.close(id, 500);
        }
        let data = search(&strip, false);
        assert_eq!(data["active"], 1);
        assert_eq!(
            data["tabs"][0],
            json!({"id":1,"title":"Page 1","url":"https://example.org/1","host":"example.org"})
        );
        assert_eq!(data["closed"].as_array().unwrap().len(), 12);
        let latest = strip.closed_entries().next().unwrap().0;
        assert_eq!(
            data["closed"][0],
            json!({"closed_id":latest,"title":"Page 14","url":"https://example.org/14","host":"example.org"})
        );
        assert_eq!(search(&strip, true)["closed"], json!([]));
    }

    #[test]
    fn measure_popup_payloads() {
        for n in [1, 10, 20, 50, 100] {
            let mut strip = sample(n);
            let measure = |strip: &TabStrip| {
                let full = json!({"private": false, "tabs":strip.tabs(), "active":1, "closed_count":0, "closed":[], "views":n, "windows":[]});
                (
                    full.to_string().len(),
                    menu_for(strip, 1).to_string().len(),
                    search(strip, false).to_string().len(),
                )
            };
            let (plain, menu_bytes, search_bytes) = measure(&strip);
            for id in strip.ids() {
                strip.get_mut(id).unwrap().favicon =
                    Some(format!("data:image/png;base64,{}", "A".repeat(2048)).into());
            }
            let (icons, menu_icons, search_icons) = measure(&strip);
            assert_eq!((menu_icons, search_icons), (menu_bytes, search_bytes));
            assert!(menu_bytes < plain && search_bytes < plain);
            eprintln!("{n} tabs: list {plain} ({icons} with icons), menu {menu_bytes}, search {search_bytes}");
        }
    }

    #[test]
    fn two_hundred_tab_menu_and_search_bound_overflow_and_hide_icons() {
        let mut strip = sample(200);
        strip.get_mut(1).unwrap().context = "proxy:35".into();
        strip.get_mut(1).unwrap().favicon = Some("data:image/png;base64,AAAA".into());
        for id in 180..=200 {
            strip.close(id, 900);
        }
        let data = menu(
            &strip,
            1,
            (1..=40).map(|i| (i, "Win")),
            (1..=50).map(|i| (i, "Proxy")),
        );
        assert_eq!(data["windows"].as_array().unwrap().len(), 5);
        assert_eq!(data["windows_more"], 35);
        assert_eq!(data["proxies"].as_array().unwrap().len(), 12);
        assert_eq!(data["proxies_more"], 38);
        assert!(data["proxies"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["checked"] == false));
        assert!(data.get("favicon").is_none());

        let found = search(&strip, false);
        assert_eq!(found["tabs"].as_array().unwrap().len(), 179);
        assert_eq!(found["closed"].as_array().unwrap().len(), 21);
        assert!(found["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .all(|t| t.get("favicon").is_none()));
        assert_eq!(search(&strip, true)["closed"], json!([]));
    }

    #[test]
    fn menu_exact_limits_omit_overflow_fields() {
        let strip = sample(2);
        let data = menu(
            &strip,
            1,
            (1..=MAX_MENU_WINDOWS as u64).map(|i| (i, "Win")),
            (1..=MAX_MENU_PROXIES as i64).map(|i| (i, "Proxy")),
        );
        assert_eq!(data["windows"].as_array().unwrap().len(), MAX_MENU_WINDOWS);
        assert!(data.get("windows_more").is_none());
        assert_eq!(data["proxies"].as_array().unwrap().len(), MAX_MENU_PROXIES);
        assert!(data.get("proxies_more").is_none());
    }

    #[test]
    fn menu_treats_invalid_proxy_context_as_non_default_and_unchecked() {
        let mut strip = sample(1);
        strip.get_mut(1).unwrap().context = "proxy:0".into();
        let data = menu(
            &strip,
            1,
            std::iter::empty(),
            [(0, "Invalid"), (1, "One")].into_iter(),
        );
        assert_eq!(data["default_proxy"], false);
        assert!(data["proxies"]
            .as_array()
            .unwrap()
            .iter()
            .all(|p| p["checked"] == false));
        assert!(data.get("windows_more").is_none());
        assert!(data.get("proxies_more").is_none());
    }

    #[test]
    fn empty_strip_and_missing_tab_return_null_menu_and_empty_search() {
        let strip = TabStrip::new();
        assert!(menu_for(&strip, 1).is_null());
        let found = search(&strip, false);
        assert!(found["active"].is_null());
        assert_eq!(found["tabs"], json!([]));
        assert_eq!(found["closed"], json!([]));
        assert_eq!(found["private"], false);
    }

    #[test]
    fn search_256_tabs_preserves_order_and_bounds_closed_for_public_vs_private() {
        let mut strip = sample(256);
        for id in 241..=256 {
            strip.close(id, 1000);
        }
        let public = search(&strip, false);
        let tabs = public["tabs"].as_array().unwrap();
        assert_eq!(tabs.len(), 240);
        assert_eq!(tabs[0]["id"], 1);
        assert_eq!(tabs[239]["id"], 240);
        let closed = public["closed"].as_array().unwrap();
        assert_eq!(closed.len(), 16);
        assert_eq!(closed[0]["title"], "Page 256");

        let private = search(&strip, true);
        assert_eq!(private["private"], true);
        assert_eq!(private["tabs"].as_array().unwrap().len(), 240);
        assert_eq!(private["closed"], json!([]));
    }
}
