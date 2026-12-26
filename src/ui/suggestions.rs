//! Final ordering and payload size for the two omnibox consumers.
use crate::{navigation::InternalPage, security::Principal};
use serde_json::{json, Value};

/// Promote before truncation, even if the matching history entry would
/// normally fall outside the visible rows. Move the array with its icons.
pub fn reply(caller: Principal, mut items: Vec<Value>, autocomplete: Option<String>) -> Value {
    let new_tab = caller == Principal::Page(InternalPage::NewTab);
    if autocomplete.is_some() && items.first().and_then(|i| i["type"].as_str()) == Some("search") {
        if let Some(index) = items.iter().position(|i| i["type"] == "history") {
            items[..=index].rotate_right(1);
        }
    }
    items.truncate(if new_tab { 7 } else { 9 });
    let mut result = json!({});
    result["items"] = Value::Array(items);
    result["autocomplete"] = if new_tab {
        Value::Null
    } else {
        autocomplete.into()
    };
    result
}

/// Like [`reply`], but moves unique `favicon` strings into a top-level
/// `icons` map (`"i0"`, `"i1"`, ...) and stores `icon_key` on each item so
/// duplicate base64 icons are serialized once per keystroke.
pub fn reply_with_icons(
    caller: Principal,
    items: Vec<Value>,
    autocomplete: Option<String>,
) -> Value {
    let mut result = reply(caller, items, autocomplete);
    let mut by_data: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    let mut icons = serde_json::Map::new();
    if let Some(items) = result["items"].as_array_mut() {
        for item in items.iter_mut() {
            let Some(obj) = item.as_object_mut() else {
                continue;
            };
            let Some(Value::String(data)) = obj.remove("favicon") else {
                continue;
            };
            if data.is_empty() {
                continue;
            }
            let key = if let Some(existing) = by_data.get(&data) {
                existing.clone()
            } else {
                let next = format!("i{}", icons.len());
                icons.insert(next.clone(), Value::String(data.clone()));
                by_data.insert(data, next.clone());
                next
            };
            obj.insert("icon_key".into(), Value::String(key));
        }
    }
    result["icons"] = Value::Object(icons);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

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
    fn reply_with_icons_deduplicates_repeated_favicons() {
        let icon_a = "data:image/png;base64,AAAA";
        let icon_b = "data:image/png;base64,BBBB";
        let rows = vec![
            json!({"type": "tab", "title": "A1", "favicon": icon_a}),
            json!({"type": "bookmark", "title": "A2", "favicon": icon_a}),
            json!({"type": "history", "title": "B1", "favicon": icon_b}),
            json!({"type": "search", "title": "plain"}),
        ];
        let result = reply_with_icons(Principal::Overlay, rows, None);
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
}
