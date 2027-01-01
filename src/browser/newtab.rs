//! Manual shortcuts only. Known rows are references in the new display order.
use crate::history::NewTabSite;
use serde_json::{json, Value};
use std::{
    collections::HashMap,
    hash::{BuildHasher, RandomState},
    sync::LazyLock,
};

static HASH: LazyLock<RandomState> = LazyLock::new(RandomState::new);

/// Keep only one projection per window. A tab that lost the baseline
/// gets a full response without another IPC round trip. No image bytes,
/// titles or URLs are retained in the snapshot.
#[derive(Default)]
pub struct Snapshot {
    revision: u64,
    order: Vec<i64>,
    keys: HashMap<i64, u64>,
    icons: HashMap<String, u64>,
}

pub fn project<'a>(
    sites: Vec<NewTabSite>,
    grouped: bool,
    known: &Value,
    lookup: impl FnMut(&NewTabSite) -> Option<&'a str>,
) -> Value {
    project_versioned(sites, grouped, known, None, None, lookup)
}

pub fn project_versioned<'a>(
    sites: Vec<NewTabSite>,
    grouped: bool,
    known: &Value,
    cache: Option<&mut Snapshot>,
    base: Option<u64>,
    mut lookup: impl FnMut(&NewTabSite) -> Option<&'a str>,
) -> Value {
    if !grouped {
        return Value::Array(
            sites
                .iter()
                .map(|site| {
                    let mut row = json!(site);
                    row["favicon"] = json!(lookup(site).filter(|data| !data.is_empty()));
                    row
                })
                .collect(),
        );
    }
    let previous = cache
        .as_deref()
        .filter(|s| s.revision != 0 && Some(s.revision) == base);
    let mut next = Snapshot::default();
    let mut icons = serde_json::Map::new();
    let mut rows = Vec::with_capacity(sites.len());
    let mut changed = 0;
    for site in &sites {
        let icon = lookup(site).filter(|data| !data.is_empty());
        let fingerprint = match next.icons.get(&site.host) {
            Some(&hash) => hash,
            None => {
                let hash = HASH.hash_one(icon);
                next.icons.insert(site.host.clone(), hash);
                hash
            }
        };
        let key = HASH.hash_one((
            site.id,
            &site.title,
            &site.url,
            &site.host,
            site.position,
            fingerprint,
        ));
        if cache.is_some() {
            next.keys.insert(site.id, key);
        }
        if previous.is_some_and(|s| s.keys.get(&site.id) == Some(&key)) {
            rows.push(site.id.into());
            continue;
        }
        let mut row = json!(site);
        if base.is_none() {
            // Legacy callers may be using the original per-ID keys.
            let hex = format!("{key:016x}");
            if known.is_object()
                && known.get(site.id.to_string()).and_then(Value::as_str) == Some(&hex)
            {
                rows.push(site.id.into());
                continue;
            }
            row["cache_key"] = hex.into();
        }
        if let Some(data) = icon {
            if previous.is_some_and(|s| s.icons.get(&site.host) == Some(&fingerprint)) {
                row["reuse_icon"] = true.into();
            } else if !icons.contains_key(&site.host) {
                icons.insert(site.host.clone(), data.into());
            }
        }
        changed += 1;
        rows.push(row);
    }
    let mut reply = serde_json::Map::new();
    let unchanged = previous.is_some_and(|s| changed == 0 && s.keys.len() == sites.len());
    if let Some(cache) = cache {
        // Ties in persisted positions are possible.
        if unchanged && cache.order.iter().copied().eq(sites.iter().map(|s| s.id)) {
            return json!({"revision":cache.revision, "unchanged":true});
        }
        next.order = sites.iter().map(|s| s.id).collect();
        next.revision = cache.revision.wrapping_add(1).max(1);
        reply.insert("revision".into(), next.revision.into());
        *cache = next;
    }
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
    let mut cache = Snapshot::default();
    let baseline = project_versioned(
        sites.clone(),
        true,
        &Value::Null,
        Some(&mut cache),
        None,
        |_| Some(&icon),
    );
    let base = baseline["revision"].as_u64();
    let stable = project_versioned(
        sites.clone(),
        true,
        &Value::Null,
        Some(&mut cache),
        base,
        |_| Some(&icon),
    );
    assert_eq!(stable, json!({"revision":1,"unchanged":true}));
    let mut known = json!({});
    for row in full["items"].as_array().unwrap() {
        known[row["id"].to_string()] = row["cache_key"].clone();
    }
    sites[5].title.push('!');
    let patch = project(sites.clone(), true, &known, |_| Some(&icon));
    let v2 = project_versioned(
        sites.clone(),
        true,
        &Value::Null,
        Some(&mut cache),
        base,
        |_| Some(&icon),
    );
    assert_eq!(v2["items"][5]["reuse_icon"], true);
    assert_eq!(v2["icons"], json!({}));
    assert_eq!(v2["items"][4], 4);
    let stale = project_versioned(
        sites.clone(),
        true,
        &Value::Null,
        Some(&mut cache),
        base,
        |_| Some(&icon),
    );
    assert!(stale["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(Value::is_object));
    assert_eq!(stale["icons"]["example.org"], icon);
    let lost = project_versioned(
        sites.clone(),
        true,
        &Value::Null,
        Some(&mut cache),
        stale["revision"].as_u64(),
        |_| None,
    );
    assert!(lost["items"]
        .as_array()
        .unwrap()
        .iter()
        .all(|row| row.is_object() && row.get("reuse_icon").is_none()));
    let old_request = json!({"grouped_icons":true,"known":known});
    let new_request = json!({"grouped_icons":true,"base":base});
    eprintln!(
        "revision IPC: old request {} old response {} new request {} new response {} unchanged {}",
        old_request.to_string().len(),
        patch.to_string().len(),
        new_request.to_string().len(),
        v2.to_string().len(),
        stable.to_string().len()
    );
    assert!(v2.to_string().len() < patch.to_string().len() / 4);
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
