//! `chrome.storage`: an extension's own keys and values, by area (`local`,
//! `sync`, `session`), with Chrome's rules for what `get`, `set`, `remove`
//! and `clear` take and give, its quotas, and the changes `onChanged`
//! reports.
//!
//! An area lives in memory; `local` and `sync` are kept in a JSON file of
//! their own in the extension's folder of the profile, written whole to a
//! new file and then put in place, so that a write cut short leaves the
//! last one. (`sync` is not synchronised anywhere: it is kept like `local`,
//! with `sync`'s quotas, as extensions expect.)

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

/// Which storage area.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Area {
    Local,
    Sync,
    /// Kept in memory only, for as long as the browser runs.
    Session,
}

impl Area {
    pub fn parse(name: &str) -> Option<Area> {
        match name {
            "local" => Some(Area::Local),
            "sync" => Some(Area::Sync),
            "session" => Some(Area::Session),
            _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Area::Local => "local",
            Area::Sync => "sync",
            Area::Session => "session",
        }
    }

    /// Chrome's quotas: all of the area, each item (key and value), and the
    /// number of items. None where there is no limit.
    fn quotas(self) -> (usize, Option<usize>, Option<usize>) {
        match self {
            Area::Local => (10 * 1024 * 1024, None, None),
            Area::Sync => (102_400, Some(8_192), Some(512)),
            Area::Session => (10 * 1024 * 1024, None, None),
        }
    }
}

/// Why a call was refused, in the words Chrome's `runtime.lastError` uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageError(pub String);

impl std::fmt::Display for StorageError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// One change for `storage.onChanged`: the key, and its value before and
/// after (absent: there was none, or there is none now).
#[derive(Debug, Clone, PartialEq)]
pub struct Change {
    pub key: String,
    pub old: Option<Value>,
    pub new: Option<Value>,
}

/// The changes as `onChanged` gives them: `{key: {oldValue, newValue}}`.
pub fn changes_json(changes: &[Change]) -> Value {
    let mut out = Map::new();
    for change in changes {
        let mut entry = Map::new();
        if let Some(old) = &change.old {
            entry.insert("oldValue".into(), old.clone());
        }
        if let Some(new) = &change.new {
            entry.insert("newValue".into(), new.clone());
        }
        out.insert(change.key.clone(), Value::Object(entry));
    }
    Value::Object(out)
}

/// The bytes a key and its value count for, as Chrome counts them: the
/// key's length and the value's JSON.
fn size_of(key: &str, value: &Value) -> usize {
    key.len() + value.to_string().len()
}

/// One storage area of one extension.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct StorageArea {
    items: BTreeMap<String, Value>,
}

impl StorageArea {
    /// `get(keys)`: `null` (everything), a key, a list of keys, or an object
    /// whose values are the defaults of keys that have none.
    pub fn get(&self, keys: &Value) -> Result<Value, StorageError> {
        let mut out = Map::new();
        match keys {
            Value::Null => {
                for (key, value) in &self.items {
                    out.insert(key.clone(), value.clone());
                }
            }
            Value::String(key) => {
                if let Some(value) = self.items.get(key) {
                    out.insert(key.clone(), value.clone());
                }
            }
            Value::Array(list) => {
                for key in list {
                    let key = key
                        .as_str()
                        .ok_or_else(|| StorageError("Invalid key: keys must be strings".into()))?;
                    if let Some(value) = self.items.get(key) {
                        out.insert(key.to_string(), value.clone());
                    }
                }
            }
            Value::Object(defaults) => {
                for (key, default) in defaults {
                    let value = self.items.get(key).unwrap_or(default);
                    out.insert(key.clone(), value.clone());
                }
            }
            _ => {
                return Err(StorageError(
                    "Invalid keys: a key, a list of keys or an object".into(),
                ))
            }
        }
        Ok(Value::Object(out))
    }

    /// `set(items)`: the changes made (a value set to what it was is not
    /// one). Nothing is changed if the area would go over its quotas.
    pub fn set(&mut self, area: Area, items: &Value) -> Result<Vec<Change>, StorageError> {
        let items = items
            .as_object()
            .ok_or_else(|| StorageError("Invalid items: an object of keys and values".into()))?;
        let (total, per_item, max_items) = area.quotas();
        let mut next = self.items.clone();
        for (key, value) in items {
            // `undefined` arrives as null from the page's JSON: Chrome stores
            // no key for it.
            if value.is_null() {
                continue;
            }
            if let Some(limit) = per_item {
                if size_of(key, value) > limit {
                    return Err(StorageError(format!(
                        "QUOTA_BYTES_PER_ITEM quota exceeded (item \"{key}\")"
                    )));
                }
            }
            next.insert(key.clone(), value.clone());
        }
        if max_items.is_some_and(|limit| next.len() > limit) {
            return Err(StorageError("MAX_ITEMS quota exceeded".into()));
        }
        if next
            .iter()
            .map(|(key, value)| size_of(key, value))
            .sum::<usize>()
            > total
        {
            return Err(StorageError("QUOTA_BYTES quota exceeded".into()));
        }
        let mut changes = Vec::new();
        for (key, value) in items {
            if value.is_null() {
                continue;
            }
            let old = self.items.get(key).cloned();
            if old.as_ref() != Some(value) {
                changes.push(Change {
                    key: key.clone(),
                    old,
                    new: Some(value.clone()),
                });
            }
        }
        self.items = next;
        Ok(changes)
    }

    /// `remove(keys)`: a key or a list of keys; the changes made.
    pub fn remove(&mut self, keys: &Value) -> Result<Vec<Change>, StorageError> {
        let keys: Vec<String> = match keys {
            Value::String(key) => vec![key.clone()],
            Value::Array(list) => list
                .iter()
                .map(|key| key.as_str().map(str::to_string))
                .collect::<Option<_>>()
                .ok_or_else(|| StorageError("Invalid key: keys must be strings".into()))?,
            _ => return Err(StorageError("Invalid keys: a key or a list of keys".into())),
        };
        Ok(keys
            .into_iter()
            .filter_map(|key| {
                let old = self.items.remove(&key)?;
                Some(Change {
                    key,
                    old: Some(old),
                    new: None,
                })
            })
            .collect())
    }

    /// `clear()`: every key goes; the changes made.
    pub fn clear(&mut self) -> Vec<Change> {
        std::mem::take(&mut self.items)
            .into_iter()
            .map(|(key, old)| Change {
                key,
                old: Some(old),
                new: None,
            })
            .collect()
    }

    /// `getBytesInUse(keys)`: what the keys (all, for null) count for.
    pub fn bytes_in_use(&self, keys: &Value) -> Result<usize, StorageError> {
        let chosen = self.get(&match keys {
            Value::Object(_) => {
                return Err(StorageError("Invalid keys: a key or a list of keys".into()))
            }
            other => other.clone(),
        })?;
        Ok(chosen
            .as_object()
            .map(|items| items.iter().map(|(key, value)| size_of(key, value)).sum())
            .unwrap_or(0))
    }

    /// The area as kept in its file.
    pub fn to_json(&self) -> Value {
        json!(self.items)
    }

    pub fn from_json(value: &Value) -> StorageArea {
        StorageArea {
            items: value
                .as_object()
                .map(|items| items.iter().map(|(k, v)| (k.clone(), v.clone())).collect())
                .unwrap_or_default(),
        }
    }
}

/// Where an extension's area is kept: `<dir>/storage-<area>.json`. None
/// for `session`, which is never written.
pub fn file_of(extension_dir: &Path, area: Area) -> Option<PathBuf> {
    match area {
        Area::Session => None,
        other => Some(extension_dir.join(format!("storage-{}.json", other.name()))),
    }
}

/// Reads an area from its file; empty if there is none (or it is not one
/// the browser wrote).
pub fn load(extension_dir: &Path, area: Area) -> StorageArea {
    file_of(extension_dir, area)
        .and_then(|path| std::fs::read(path).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|value| StorageArea::from_json(&value))
        .unwrap_or_default()
}

/// Writes an area to its file: whole, to a new file first, then put in
/// place of the old one.
pub fn save(extension_dir: &Path, area: Area, storage: &StorageArea) -> std::io::Result<()> {
    let Some(path) = file_of(extension_dir, area) else {
        return Ok(());
    };
    std::fs::create_dir_all(extension_dir)?;
    let fresh = path.with_extension("json.new");
    std::fs::write(&fresh, serde_json::to_vec(&storage.to_json())?)?;
    std::fs::rename(&fresh, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn get_takes_a_key_a_list_an_object_of_defaults_or_nothing() {
        let mut area = StorageArea::default();
        area.set(Area::Local, &json!({"site": true, "count": 3}))
            .unwrap();
        assert_eq!(
            area.get(&Value::Null).unwrap(),
            json!({"site": true, "count": 3})
        );
        assert_eq!(area.get(&json!("site")).unwrap(), json!({"site": true}));
        assert_eq!(area.get(&json!("missing")).unwrap(), json!({}));
        assert_eq!(
            area.get(&json!(["site", "missing"])).unwrap(),
            json!({"site": true})
        );
        assert_eq!(
            area.get(&json!({"site": false, "volume": 50})).unwrap(),
            json!({"site": true, "volume": 50})
        );
        assert!(area.get(&json!(5)).is_err());
        assert!(area.get(&json!([1])).is_err());
    }

    #[test]
    fn set_remove_and_clear_report_what_changed() {
        let mut area = StorageArea::default();
        let changes = area.set(Area::Local, &json!({"site": false})).unwrap();
        assert_eq!(changes_json(&changes), json!({"site": {"newValue": false}}));
        let changes = area
            .set(Area::Local, &json!({"site": true, "same": 1}))
            .unwrap();
        assert_eq!(
            changes_json(&changes),
            json!({"same": {"newValue": 1}, "site": {"oldValue": false, "newValue": true}})
        );
        // The same value again: no change to report.
        assert!(area
            .set(Area::Local, &json!({"same": 1}))
            .unwrap()
            .is_empty());
        let changes = area.remove(&json!(["site", "missing"])).unwrap();
        assert_eq!(changes_json(&changes), json!({"site": {"oldValue": true}}));
        let changes = area.clear();
        assert_eq!(changes_json(&changes), json!({"same": {"oldValue": 1}}));
        assert_eq!(area.get(&Value::Null).unwrap(), json!({}));
    }

    #[test]
    fn sync_keeps_its_quotas_and_changes_nothing_past_them() {
        let mut area = StorageArea::default();
        let big = "x".repeat(9_000);
        let refused = area
            .set(Area::Sync, &json!({"ok": 1, "big": big}))
            .unwrap_err();
        assert!(refused.0.contains("QUOTA_BYTES_PER_ITEM"), "{refused}");
        assert_eq!(
            area.get(&Value::Null).unwrap(),
            json!({}),
            "nothing of a refused set is kept"
        );
        // Local takes it.
        assert!(area.set(Area::Local, &json!({"big": big})).is_ok());
        let mut many = Map::new();
        for i in 0..513 {
            many.insert(format!("k{i}"), json!(i));
        }
        let mut sync = StorageArea::default();
        assert!(sync
            .set(Area::Sync, &Value::Object(many))
            .unwrap_err()
            .0
            .contains("MAX_ITEMS"));
    }

    #[test]
    fn bytes_in_use_counts_keys_and_values() {
        let mut area = StorageArea::default();
        area.set(Area::Local, &json!({"ab": "cd", "n": 10}))
            .unwrap();
        assert_eq!(area.bytes_in_use(&json!("ab")).unwrap(), 2 + 4);
        assert_eq!(area.bytes_in_use(&Value::Null).unwrap(), 6 + 1 + 2);
    }

    #[test]
    fn an_area_is_kept_in_its_file_and_read_back() {
        let dir = std::env::temp_dir().join(format!("velocity-storage-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut area = StorageArea::default();
        area.set(Area::Local, &json!({"site": {"youtube.com": true}}))
            .unwrap();
        save(&dir, Area::Local, &area).unwrap();
        assert_eq!(load(&dir, Area::Local), area);
        // Session is never written; an area with no file is empty.
        save(&dir, Area::Session, &area).unwrap();
        assert!(!dir.join("storage-session.json").exists());
        assert_eq!(load(&dir, Area::Sync), StorageArea::default());
        std::fs::write(dir.join("storage-sync.json"), b"not json").unwrap();
        assert_eq!(load(&dir, Area::Sync), StorageArea::default());
        let _ = std::fs::remove_dir_all(&dir);
    }
}
