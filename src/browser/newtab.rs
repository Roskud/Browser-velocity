//! Manual shortcuts only. Known rows are references in the new display order.
use crate::history::NewTabSite;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    sync::LazyLock,
};

static HASH: LazyLock<RandomState> = LazyLock::new(RandomState::new);

pub fn project<'a>(
    sites: Vec<NewTabSite>,
    grouped: bool,
    known: &Value,
    mut lookup: impl FnMut(&NewTabSite) -> Option<&'a str>,
) -> Value {
    let mut icons = serde_json::Map::new();
    let mut fingerprints = HashMap::new();
    let mut rows = Vec::with_capacity(sites.len());
    for site in &sites {
        let icon = lookup(site).filter(|data| !data.is_empty());
        if !grouped {
            let mut row = json!(site);
            row["favicon"] = json!(icon);
            rows.push(row);
            continue;
        }
        let fingerprint = *fingerprints
            .entry(&site.host)
            .or_insert_with(|| HASH.hash_one(icon));
        let key = format!(
            "{:016x}",
            HASH.hash_one((
                site.id,
                &site.title,
                &site.url,
                &site.host,
                site.position,
                fingerprint
            ))
        );
        if known.get(site.id.to_string()).and_then(Value::as_str) == Some(key.as_str()) {
            rows.push(site.id.into());
            continue;
        }
        let mut row = json!(site);
        row["cache_key"] = key.into();
        rows.push(row);
        if let Some(data) = icon {
            icons.entry(&site.host).or_insert_with(|| data.into());
        }
    }
    if !grouped {
        return Value::Array(rows);
    }
    let mut reply = serde_json::Map::new();
    reply.insert("items".into(), Value::Array(rows));
    reply.insert("icons".into(), Value::Object(icons));
    Value::Object(reply)
}

#[test]
fn shortcut_delta_reuses_only_unchanged_rows() {
    let mut sites: Vec<_> = (0..100)
        .map(|id| NewTabSite {
            id,
            title: format!("Item {id}"),
            url: format!("https://example.org/{id}"),
            host: "example.org".into(),
            position: id,
        })
        .collect();
    let icon = "a".repeat(4096);
    let full = project(sites.clone(), true, &Value::Null, |_| Some(&icon));
    let mut known = json!({});
    for row in full["items"].as_array().unwrap() {
        known[row["id"].to_string()] = row["cache_key"].clone();
    }
    sites[5].title.push('!');
    let patch = project(sites.clone(), true, &known, |_| Some(&icon));
    assert_eq!(patch["items"][4], 4);
    assert_eq!(patch["items"][5]["title"], "Item 5!");
    let unchanged = project(sites.clone(), true, &known, |_| Some(&icon));
    assert_eq!(unchanged, patch);
    let changed = project(sites.clone(), true, &known, |_| None);
    assert!(changed["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_object));
    sites.remove(5);
    let small = project(sites, true, &known, |_| Some(&icon));
    assert_eq!(small["items"][5], 6);
    assert_eq!(small["icons"], json!({}));
    eprintln!(
        "shortcuts: full {} edit {} removal {} known {}",
        full.to_string().len(),
        patch.to_string().len(),
        small.to_string().len(),
        known.to_string().len()
    );
    assert!(patch.to_string().len() < full.to_string().len() / 2);
}
