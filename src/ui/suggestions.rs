//! Final ordering and payload size for the two omnibox consumers.
use crate::{navigation::InternalPage, security::Principal};
use serde_json::Value;

const ICON_KEYS: [&str; 9] = ["i0", "i1", "i2", "i3", "i4", "i5", "i6", "i7", "i8"];

/// Promote before truncation, even if the matching history entry would
/// normally fall outside the visible rows. Move the array with its icons.
pub fn reply(caller: Principal, mut items: Vec<Value>, autocomplete: Option<String>) -> Value {
    let new_tab = caller == Principal::Page(InternalPage::NewTab);
    if autocomplete.is_some() && items.first().and_then(|i| i["type"].as_str()) == Some("search") {
        if let Some(index) = items.iter().position(|i| i["type"] == "history") {
            items[..=index].rotate_right(1);
        }
    }
    items.truncate(if new_tab { 7 } else { ICON_KEYS.len() });
    let mut result = serde_json::Map::with_capacity(3);
    result.insert("items".into(), Value::Array(items));
    result.insert(
        "autocomplete".into(),
        if new_tab {
            Value::Null
        } else {
            autocomplete.into()
        },
    );
    Value::Object(result)
}

/// Resolve only visible rows after promotion. Borrow image bytes for
/// deduplication and allocate one JSON string per distinct image.
pub fn reply_with_icons<'a>(
    caller: Principal,
    items: Vec<Value>,
    autocomplete: Option<String>,
    lookup: impl Fn(&Value) -> Option<&'a str>,
) -> Value {
    let mut result = reply(caller, items, autocomplete);
    // reply() caps both surfaces at nine rows. Avoid allocating a hash
    // table and hashing every byte of a data URI for this small dictionary.
    let mut seen = [""; ICON_KEYS.len()];
    let mut icons = serde_json::Map::new();
    for row in result["items"].as_array_mut().into_iter().flatten() {
        if let Some(data) = lookup(row).filter(|data| !data.is_empty()) {
            let used = icons.len();
            let existing = seen[..used].iter().position(|&s| s == data);
            let index = existing.unwrap_or_else(|| {
                seen[used] = data;
                icons.insert(ICON_KEYS[used].into(), data.into());
                used
            });
            row["icon_key"] = ICON_KEYS[index].into();
        }
    }
    result["icons"] = Value::Object(icons);
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn promotion_survives_both_display_limits_and_keeps_other_rows_in_order() {
        let mut rows = vec![json!({"type": "search"})];
        rows.extend((1..10).map(|id| json!({"type": "bookmark", "id": id})));
        rows.push(json!({"type": "history", "title": "Rust"}));
        for (caller, limit) in [
            (Principal::Overlay, 9),
            (Principal::Page(InternalPage::NewTab), 7),
        ] {
            let result = reply(caller, rows.clone(), Some("rust-lang.org".into()));
            let items = result["items"].as_array().unwrap();
            assert_eq!(items.len(), limit);
            assert_eq!(items[0], rows[10]);
            assert_eq!(items[1..], rows[..limit - 1]);
            if caller == Principal::Overlay {
                assert_eq!(result["autocomplete"], "rust-lang.org");
            } else {
                assert!(result["autocomplete"].is_null());
            }
        }
        let plain = reply(Principal::Overlay, rows.clone(), None);
        assert_eq!(plain["items"].as_array().unwrap(), &rows[..9]);
    }

    #[test]
    fn discarded_rows_never_resolve_icons() {
        let rows = (0..20).map(|id| json!({"tab_id":id})).collect();
        let reply = reply_with_icons(Principal::Overlay, rows, None, |row| {
            assert!(row["tab_id"].as_u64().unwrap() < 9);
            Some("data:shared")
        });
        assert_eq!(reply.to_string().matches("data:shared").count(), 1);
    }

    #[test]
    fn reply_with_icons_deduplicates_repeated_favicons() {
        let icon_a = "data:image/png;base64,AAAA";
        let icon_b = "data:image/png;base64,BBBB";
        let rows = vec![
            json!({"type": "tab", "title": "A1"}),
            json!({"type": "bookmark", "title": "A2"}),
            json!({"type": "history", "title": "B1"}),
            json!({"type": "search", "title": "plain"}),
        ];
        let result = reply_with_icons(Principal::Overlay, rows, None, |row| {
            match row["type"].as_str()? {
                "tab" | "bookmark" => Some(icon_a),
                "history" => Some(icon_b),
                _ => None,
            }
        });
        let icons = result["icons"].as_object().unwrap();
        assert_eq!(icons.len(), 2);
        let items = result["items"].as_array().unwrap();
        assert!(items[0].get("favicon").is_none());
        assert_eq!(items[0]["icon_key"], items[1]["icon_key"]);
        assert_ne!(items[0]["icon_key"], items[2]["icon_key"]);
        assert!(items[3].get("icon_key").is_none());
        assert_eq!(icons[items[0]["icon_key"].as_str().unwrap()], icon_a);
        assert_eq!(icons[items[2]["icon_key"].as_str().unwrap()], icon_b);
    }

    #[test]
    fn newtab_truncates_before_icon_lookup_and_skips_empty_icons() {
        let rows = (0..12).map(|id| json!({"tab_id": id})).collect();
        let result = reply_with_icons(
            Principal::Page(InternalPage::NewTab),
            rows,
            Some("ignored".into()),
            |row| {
                let id = row["tab_id"].as_u64().unwrap();
                assert!(id < 7, "newtab must truncate before icon lookup: {id}");
                if id == 0 {
                    Some("")
                } else {
                    Some("data:ok")
                }
            },
        );
        assert!(result["autocomplete"].is_null());
        assert_eq!(result["items"].as_array().unwrap().len(), 7);
        assert!(result["items"][0].get("icon_key").is_none());
        assert_eq!(result["icons"].as_object().unwrap().len(), 1);
        assert_eq!(result["icons"]["i0"], "data:ok");
    }

    #[test]
    fn overlay_assigns_all_static_icon_keys_for_nine_distinct_icons() {
        let rows: Vec<Value> = (0..12).map(|id| json!({"id": id})).collect();
        let data_urls: Vec<String> = (0..12).map(|id| format!("data:icon-{id}")).collect();
        let result = reply_with_icons(Principal::Overlay, rows, None, |row| {
            let id = row["id"].as_u64().unwrap() as usize;
            Some(data_urls[id].as_str())
        });
        let items = result["items"].as_array().unwrap();
        let icons = result["icons"].as_object().unwrap();
        assert_eq!(items.len(), 9);
        assert_eq!(icons.len(), 9);
        for (idx, expected) in ICON_KEYS.iter().enumerate() {
            assert_eq!(items[idx]["icon_key"], *expected);
            assert_eq!(icons[*expected], data_urls[idx]);
        }
    }

    #[test]
    fn reply_handles_empty_rows_and_history_already_at_front() {
        let empty = reply_with_icons(Principal::Overlay, Vec::new(), None, |_| Some("data:x"));
        assert_eq!(empty["items"], json!([]));
        assert_eq!(empty["icons"], json!({}));

        let rows = vec![
            json!({"type": "history", "title": "First"}),
            json!({"type": "search", "title": "Query"}),
        ];
        let unchanged = reply(Principal::Overlay, rows.clone(), Some("first".into()));
        assert_eq!(unchanged["items"], Value::Array(rows));
    }

    #[test]
    fn reply_with_icons_dedups_large_interleaved_data_uris_without_hash_map() {
        let icon_a = format!("data:image/png;base64,{}", "A".repeat(4096));
        let icon_b = format!("data:image/png;base64,{}", "B".repeat(4096));
        let icon_c = format!("data:image/png;base64,{}", "C".repeat(4096));
        let rows: Vec<Value> = [0, 1, 0, 2, 1, 2, 0]
            .into_iter()
            .map(|slot| json!({ "slot": slot }))
            .collect();
        let result = reply_with_icons(Principal::Overlay, rows, None, |row| {
            match row["slot"].as_u64().unwrap() {
                0 => Some(icon_a.as_str()),
                1 => Some(icon_b.as_str()),
                _ => Some(icon_c.as_str()),
            }
        });
        assert_eq!(result["icons"].as_object().unwrap().len(), 3);
        let keys: Vec<&str> = result["items"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["icon_key"].as_str().unwrap())
            .collect();
        assert_eq!(keys, vec!["i0", "i1", "i0", "i2", "i1", "i2", "i0"]);
        let serialized = result.to_string();
        assert_eq!(serialized.matches(&icon_a).count(), 1);
        assert_eq!(serialized.matches(&icon_b).count(), 1);
        assert_eq!(serialized.matches(&icon_c).count(), 1);
    }
}
