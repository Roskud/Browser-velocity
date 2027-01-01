//! History projections shared by the database worker and the window.
use crate::{history, storage::Result};
use rusqlite::Connection;
use serde_json::{json, Value};

pub struct Window {
    pub items: Vec<Value>,
    pub days: Vec<(usize, String)>,
    pub stats: Option<Value>,
}

pub fn stats(conn: &Connection) -> Result<Value> {
    let (urls, visits) = history::counts(conn)?;
    Ok(json!({ "urls": urls, "visits": visits }))
}

pub fn window(
    conn: &Connection,
    text: &str,
    before: Option<(i64, i64)>,
    limit: u32,
    mode: &str,
    compact: bool,
) -> Result<Window> {
    let visits = history::visit_window(conn, text, before, limit, mode)?;
    let days = if compact {
        history::day_boundaries(conn, visits.iter().map(|v| v.visit_time))?
    } else {
        Vec::new()
    };
    Ok(Window {
        items: visits.into_iter().map(history_row).collect(),
        days,
        stats: (compact && before.is_none() && text.is_empty())
            .then(|| stats(conn))
            .transpose()?,
    })
}

pub fn history_row(visit: history::Visit) -> Value {
    let stamp = visit.stamp();
    let mut row = serde_json::Map::with_capacity(7);
    row.insert("visit_id".into(), visit.visit_id.into());
    row.insert("url_id".into(), visit.url_id.into());
    row.insert("url".into(), visit.url.into());
    row.insert("title".into(), visit.title.into());
    row.insert("host".into(), visit.host.into());
    row.insert("visit_time".into(), visit.visit_time.into());
    row.insert("stamp".into(), stamp.into());
    Value::Object(row)
}

pub fn history_reply_with<'a>(
    mut items: Vec<Value>,
    grouped: bool,
    compact: bool,
    days: Vec<(usize, String)>,
    lookup: impl Fn(&str) -> Option<&'a str>,
) -> Value {
    if !grouped {
        for row in &mut items {
            let icon = row["host"]
                .as_str()
                .filter(|host| !host.is_empty())
                .and_then(&lookup)
                .filter(|data| !data.is_empty())
                .map(Value::from);
            row["favicon"] = icon.unwrap_or(Value::Null);
        }
        return Value::Array(items);
    }
    let mut icons = serde_json::Map::new();
    let mut aliases = serde_json::Map::new();
    {
        let mut seen = std::collections::HashSet::with_capacity(items.len());
        let mut images = std::collections::HashMap::<&str, &str>::new();
        for row in &items {
            let Some(host) = row["host"].as_str() else {
                continue;
            };
            if host.is_empty() || !seen.insert(host) {
                continue;
            }
            let Some(data) = lookup(host).filter(|data| !data.is_empty()) else {
                continue;
            };
            if compact {
                let owner = *images.entry(data).or_insert(host);
                if owner != host {
                    aliases.insert(host.into(), owner.into());
                    continue;
                }
            }
            icons.insert(host.into(), data.into());
        }
    }
    let mut reply = serde_json::Map::with_capacity(4);
    reply.insert("items".into(), Value::Array(items));
    reply.insert("icons".into(), Value::Object(icons));
    if compact {
        reply.insert("days".into(), json!(days));
    }
    if !aliases.is_empty() {
        reply.insert("aliases".into(), Value::Object(aliases));
    }
    Value::Object(reply)
}

/// Opt-in, page-local references only. Never collapse distinct visits,
/// bookmark positions, titles or deletion stamps. Owners are always literal.
pub fn compact_urls(reply: &mut Value) {
    let Some(rows) = reply["items"].as_array() else {
        return;
    };
    let mut owners = std::collections::HashMap::with_capacity(rows.len());
    let mut refs = Vec::new();
    for (i, row) in rows.iter().enumerate() {
        let Some(url) = row["url"].as_str().filter(|url| url.len() >= 24) else {
            continue;
        };
        let owner = *owners.entry(url).or_insert(i);
        if owner != i {
            refs.push((i, owner));
        }
    }
    if refs.is_empty() {
        return;
    }
    for &(i, _) in &refs {
        reply["items"][i].as_object_mut().unwrap().remove("url");
    }
    reply["url_refs"] = json!(refs);
}

#[test]
fn url_refs_keep_original_owners_and_ids() {
    let url = "https://example.org/a/long/path?q=12345678";
    let mut page =
        json!({"items":(0..150).map(|id| json!({"id":id,"url":url})).collect::<Vec<_>>()});
    let original = page.clone();
    compact_urls(&mut page);
    eprintln!(
        "150 rows: {} -> {} bytes",
        original.to_string().len(),
        page.to_string().len()
    );
    assert!(page.to_string().len() < original.to_string().len() / 2);
    let refs: Vec<(usize, usize)> =
        serde_json::from_value(page.as_object_mut().unwrap().remove("url_refs").unwrap()).unwrap();
    for (i, owner) in refs {
        assert_eq!(owner, 0);
        page["items"][i]["url"] = page["items"][owner]["url"].clone();
    }
    assert_eq!(page, original);
    let mut folders = json!({"items":[{},{"url":null},{"url":"x"},{"url":"x"}]});
    let copy = folders.clone();
    compact_urls(&mut folders);
    assert_eq!(folders, copy);
}
