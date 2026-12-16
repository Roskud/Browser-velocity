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
}
