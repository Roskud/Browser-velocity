//! `chrome.scripting.registerContentScripts` and its kin: content scripts
//! an extension adds while it runs (for a site the user just switched on,
//! say), next to those its manifest declares. They are kept between runs
//! of the browser unless the extension says otherwise.

use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use super::content_scripts::{inner_path, strings, ContentScript, RunAt};
use super::patterns::MatchPattern;

/// One registered script.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Registered {
    pub id: String,
    pub script: ContentScript,
    /// Kept when the browser restarts (`persistAcrossSessions`, on unless
    /// turned off).
    pub persist: bool,
}

/// An extension's registered scripts, in the order they were registered.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Scripts {
    list: Vec<Registered>,
}

fn run_at_name(run_at: RunAt) -> &'static str {
    match run_at {
        RunAt::DocumentStart => "document_start",
        RunAt::DocumentEnd => "document_end",
        RunAt::DocumentIdle => "document_idle",
    }
}

impl Registered {
    pub fn to_json(&self) -> Value {
        let script = &self.script;
        let mut out = json!({
            "id": self.id,
            "matches": script.matches,
            "runAt": run_at_name(script.run_at),
            "allFrames": script.all_frames,
            "persistAcrossSessions": self.persist,
            "world": if script.main_world { "MAIN" } else { "ISOLATED" },
        });
        if !script.exclude_matches.is_empty() {
            out["excludeMatches"] = json!(script.exclude_matches);
        }
        if !script.js.is_empty() {
            out["js"] = json!(script.js);
        }
        if !script.css.is_empty() {
            out["css"] = json!(script.css);
        }
        out
    }
}

/// One script as the page describes it, over `base` (its earlier version,
/// for `updateContentScripts`). `exists`: is this file in the extension?
fn parse(
    entry: &Map<String, Value>,
    base: Option<&Registered>,
    exists: &dyn Fn(&str) -> bool,
) -> Result<Registered, String> {
    let id = entry
        .get("id")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    if id.is_empty() {
        return Err("A script needs an id.".into());
    }
    if id.starts_with('_') {
        return Err(format!("Script's ID '{id}' must not start with '_'"));
    }
    let mut script = base
        .map(|base| base.script.clone())
        .unwrap_or(ContentScript {
            matches: Vec::new(),
            exclude_matches: Vec::new(),
            include_globs: Vec::new(),
            exclude_globs: Vec::new(),
            js: Vec::new(),
            css: Vec::new(),
            run_at: RunAt::DocumentIdle,
            all_frames: false,
            main_world: false,
        });
    let patterns = |key: &str| -> Result<Option<Vec<String>>, String> {
        let Some(value) = entry.get(key) else {
            return Ok(None);
        };
        let list = strings(Some(value));
        if let Some(bad) = list.iter().find(|p| MatchPattern::parse(p).is_none()) {
            return Err(format!(
                "Script with ID '{id}' has invalid value for {key}: '{bad}'"
            ));
        }
        Ok(Some(list))
    };
    if let Some(matches) = patterns("matches")? {
        script.matches = matches;
    }
    if let Some(exclude) = patterns("excludeMatches")? {
        script.exclude_matches = exclude;
    }
    for (key, files) in [("js", &mut script.js), ("css", &mut script.css)] {
        if let Some(value) = entry.get(key) {
            let mut list = Vec::new();
            for item in strings(Some(value)) {
                let path = inner_path(&item)
                    .filter(|path| exists(path))
                    .ok_or_else(|| format!("Could not load file: '{item}'."))?;
                list.push(path);
            }
            *files = list;
        }
    }
    if let Some(run_at) = entry.get("runAt").and_then(Value::as_str) {
        script.run_at = match run_at {
            "document_start" => RunAt::DocumentStart,
            "document_end" => RunAt::DocumentEnd,
            "document_idle" => RunAt::DocumentIdle,
            other => return Err(format!("Invalid runAt '{other}'")),
        };
    }
    if let Some(all) = entry.get("allFrames").and_then(Value::as_bool) {
        script.all_frames = all;
    }
    if let Some(world) = entry.get("world").and_then(Value::as_str) {
        script.main_world = world == "MAIN";
    }
    if script.matches.is_empty() {
        return Err(format!("Script with ID '{id}' must specify 'matches'."));
    }
    if script.js.is_empty() && script.css.is_empty() {
        return Err(format!(
            "Script with ID '{id}' must specify at least one js or css file."
        ));
    }
    let persist = entry
        .get("persistAcrossSessions")
        .and_then(Value::as_bool)
        .unwrap_or_else(|| base.is_none_or(|base| base.persist));
    Ok(Registered {
        id,
        script,
        persist,
    })
}

fn entries(value: &Value) -> Result<Vec<&Map<String, Value>>, String> {
    value
        .as_array()
        .ok_or("scripts must be a list")?
        .iter()
        .map(|entry| {
            entry
                .as_object()
                .ok_or_else(|| "a script must be an object".into())
        })
        .collect()
}

/// The ids a filter (`{ids: [...]}`) names; None: all.
fn ids_of(filter: &Value) -> Option<Vec<String>> {
    filter
        .get("ids")
        .filter(|ids| !ids.is_null())
        .map(|ids| strings(Some(ids)))
}

impl Scripts {
    /// `registerContentScripts(scripts)`: all of them, or none.
    pub fn register(&mut self, value: &Value, exists: &dyn Fn(&str) -> bool) -> Result<(), String> {
        let mut new = Vec::new();
        for entry in entries(value)? {
            let script = parse(entry, None, exists)?;
            if self
                .list
                .iter()
                .chain(&new)
                .any(|have: &Registered| have.id == script.id)
            {
                return Err(format!("Duplicate script ID '{}'", script.id));
            }
            new.push(script);
        }
        self.list.extend(new);
        Ok(())
    }

    /// `updateContentScripts(scripts)`: what each names changes.
    pub fn update(&mut self, value: &Value, exists: &dyn Fn(&str) -> bool) -> Result<(), String> {
        let mut changed = self.list.clone();
        for entry in entries(value)? {
            let id = entry.get("id").and_then(Value::as_str).unwrap_or("");
            let at = changed
                .iter()
                .position(|have| have.id == id)
                .ok_or_else(|| {
                    format!("Script with ID '{id}' does not exist or is not fully registered")
                })?;
            changed[at] = parse(entry, Some(&changed[at]), exists)?;
        }
        self.list = changed;
        Ok(())
    }

    /// `getRegisteredContentScripts(filter)`.
    pub fn get(&self, filter: &Value) -> Value {
        let ids = ids_of(filter);
        Value::Array(
            self.list
                .iter()
                .filter(|script| ids.as_ref().is_none_or(|ids| ids.contains(&script.id)))
                .map(Registered::to_json)
                .collect(),
        )
    }

    /// `unregisterContentScripts(filter)`: those named (all with no filter);
    /// an id that is not registered fails it all.
    pub fn unregister(&mut self, filter: &Value) -> Result<(), String> {
        match ids_of(filter) {
            None => self.list.clear(),
            Some(ids) => {
                if let Some(missing) = ids
                    .iter()
                    .find(|id| !self.list.iter().any(|s| &s.id == *id))
                {
                    return Err(format!("Nonexistent script ID '{missing}'"));
                }
                self.list.retain(|script| !ids.contains(&script.id));
            }
        }
        Ok(())
    }

    pub fn scripts(&self) -> impl Iterator<Item = &ContentScript> {
        self.list.iter().map(|registered| &registered.script)
    }

    /// The browser starts again: only those kept across sessions remain.
    pub fn from_json(value: &Value) -> Scripts {
        let list = value
            .as_array()
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_object)
                    .filter_map(|entry| parse(entry, None, &|_| true).ok())
                    .filter(|script| script.persist)
                    .collect()
            })
            .unwrap_or_default();
        Scripts { list }
    }

    pub fn to_json(&self) -> Value {
        Value::Array(
            self.list
                .iter()
                .filter(|script| script.persist)
                .map(Registered::to_json)
                .collect(),
        )
    }
}

fn file_of(dir: &Path) -> PathBuf {
    dir.join("registered-scripts.json")
}

pub fn load(dir: &Path) -> Scripts {
    std::fs::read(file_of(dir))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .map(|value| Scripts::from_json(&value))
        .unwrap_or_default()
}

/// Whole, to a new file first, then in place of the old one.
pub fn save(dir: &Path, scripts: &Scripts) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let path = file_of(dir);
    let fresh = path.with_extension("json.new");
    std::fs::write(&fresh, serde_json::to_vec(&scripts.to_json())?)?;
    std::fs::rename(&fresh, &path)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn any(_: &str) -> bool {
        true
    }

    const YOUTUBE: &str = r#"[{"id":"opt-in-youtube","matches":["*://www.youtube.com/*"],
        "js":["content-scripts/content.js"],"runAt":"document_idle"}]"#;

    fn value(text: &str) -> Value {
        serde_json::from_str(text).unwrap()
    }

    #[test]
    fn scripts_are_registered_listed_and_unregistered() {
        let mut scripts = Scripts::default();
        scripts.register(&value(YOUTUBE), &any).unwrap();
        let listed = scripts.get(&Value::Null);
        assert_eq!(listed[0]["id"], "opt-in-youtube");
        assert_eq!(listed[0]["js"], json!(["content-scripts/content.js"]));
        assert_eq!(listed[0]["persistAcrossSessions"], true);
        let page = url::Url::parse("https://www.youtube.com/watch?v=1").unwrap();
        assert!(scripts
            .scripts()
            .any(|script| script.applies_to(&page, true)));

        // Again: a duplicate, and nothing changes.
        assert!(scripts
            .register(&value(YOUTUBE), &any)
            .unwrap_err()
            .contains("Duplicate"));
        assert_eq!(scripts.get(&Value::Null).as_array().unwrap().len(), 1);

        scripts
            .update(&json!([{"id": "opt-in-youtube", "allFrames": true}]), &any)
            .unwrap();
        assert_eq!(
            scripts.get(&json!({"ids": ["opt-in-youtube"]}))[0]["allFrames"],
            true
        );
        assert!(scripts.update(&json!([{"id": "other"}]), &any).is_err());

        assert!(scripts.unregister(&json!({"ids": ["other"]})).is_err());
        scripts
            .unregister(&json!({"ids": ["opt-in-youtube"]}))
            .unwrap();
        assert_eq!(scripts.get(&Value::Null), json!([]));
    }

    #[test]
    fn bad_scripts_are_refused_whole() {
        let mut scripts = Scripts::default();
        let missing_file = |path: &str| path != "gone.js";
        for bad in [
            json!([{"id": "a", "matches": ["*://x.com/*"], "js": ["gone.js"]}]),
            json!([{"id": "a", "matches": ["*://x.com/*"], "js": ["../outside.js"]}]),
            json!([{"id": "a", "matches": ["not a pattern"], "js": ["a.js"]}]),
            json!([{"id": "a", "js": ["a.js"]}]),
            json!([{"id": "a", "matches": ["*://x.com/*"]}]),
            json!([{"id": "_a", "matches": ["*://x.com/*"], "js": ["a.js"]}]),
            json!([{"id": "a", "matches": ["*://x.com/*"], "js": ["a.js"], "runAt": "later"}]),
            json!([
                {"id": "a", "matches": ["*://x.com/*"], "js": ["a.js"]},
                {"id": "a", "matches": ["*://y.com/*"], "js": ["a.js"]}
            ]),
        ] {
            assert!(scripts.register(&bad, &missing_file).is_err(), "{bad}");
        }
        assert_eq!(scripts, Scripts::default());
    }

    #[test]
    fn only_kept_scripts_come_back_after_a_restart() {
        let dir = std::env::temp_dir().join(format!("velocity-scripting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let mut scripts = Scripts::default();
        scripts.register(&value(YOUTUBE), &any).unwrap();
        scripts
            .register(
                &json!([{"id": "now", "matches": ["*://x.com/*"], "css": ["a.css"],
                    "persistAcrossSessions": false}]),
                &any,
            )
            .unwrap();
        save(&dir, &scripts).unwrap();
        let back = load(&dir);
        let ids: Vec<String> = back
            .get(&Value::Null)
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap().to_string())
            .collect();
        assert_eq!(ids, ["opt-in-youtube"]);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
