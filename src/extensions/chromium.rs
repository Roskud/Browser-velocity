//! Chromium's own extensions page (`chrome://extensions`) as the browser
//! drives it on CEF: the scripts it is asked to run and how its answers
//! read. The page itself is `webview::cef::extensions`.

use std::path::{Path, PathBuf};

use serde_json::{json, Value};

/// What the engine reports of an extension.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EngineExtension {
    pub id: String,
    pub enabled: bool,
    /// Its folder, as the engine loaded it.
    pub path: String,
}

/// Reads `getExtensionsInfo`'s answer. Extensions that are not of the
/// user's kind - Chromium's own components - are not listed by it.
pub fn parse_list(value: &Value) -> Result<Vec<EngineExtension>, String> {
    let items = value
        .as_array()
        .ok_or_else(|| "the engine's list is not a list".to_string())?;
    items
        .iter()
        .map(|item| {
            let id = item
                .get("id")
                .and_then(Value::as_str)
                .ok_or("an extension without an identifier")?;
            let state = item.get("state").and_then(Value::as_str).unwrap_or("");
            Ok(EngineExtension {
                id: id.to_string(),
                enabled: state == "ENABLED",
                path: item
                    .get("path")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string(),
            })
        })
        .collect()
}

/// The value of a `Runtime.evaluate` answer, or why there is none.
pub fn evaluated(answer: &str) -> Result<Value, String> {
    let answer: Value =
        serde_json::from_str(answer).map_err(|err| format!("not an answer: {err}"))?;
    if let Some(details) = answer.get("exceptionDetails") {
        let text = details
            .pointer("/exception/description")
            .or_else(|| details.get("text"))
            .and_then(Value::as_str)
            .unwrap_or("the script failed");
        return Err(text.to_string());
    }
    Ok(answer
        .pointer("/result/value")
        .cloned()
        .unwrap_or(Value::Null))
}

/// A script that runs `body` (an async function's body) and answers
/// `{ok: value}` or `{error: message}` - an engine's refusal is an answer.
pub fn script(body: &str) -> String {
    format!(
        "(async () => {{ try {{ return {{ ok: await (async () => {{ {body} }})() }}; }} \
         catch (e) {{ return {{ error: String(e && e.message || e) }}; }} }})()"
    )
}

pub const LIST: &str = "const all = await chrome.developerPrivate.getExtensionsInfo(\
    {includeDisabled: true, includeTerminated: true}); \
    return all.map(e => ({id: e.id, state: e.state, path: e.path || ''}));";

pub fn load_unpacked() -> String {
    script("await chrome.developerPrivate.loadUnpacked({failQuietly: true}); return true;")
}

pub fn set_enabled(id: &str, enabled: bool) -> String {
    script(&format!(
        "await chrome.management.setEnabled({}, {enabled}); return true;",
        json!(id)
    ))
}

/// The removal page's blank document.
pub const REMOVAL_DOCUMENT: &str = "<!doctype html><meta charset=\"utf-8\"><title></title>";

pub const REMOVE_SELF: &str = "chrome.management.uninstallSelf({showConfirmDialog: false}); true";

/// The answer of a script made by [`script`]: its value, or the error.
pub fn outcome(answer: Result<String, String>) -> Result<Value, String> {
    let value = evaluated(&answer?)?;
    if let Some(error) = value.get("error") {
        return Err(error.as_str().unwrap_or("refused").to_string());
    }
    Ok(value.get("ok").cloned().unwrap_or(Value::Null))
}

/// Whether two spellings of a folder name the same one.
pub fn same_folder(engine: &str, ours: &Path) -> bool {
    let engine = PathBuf::from(engine);
    if engine == ours {
        return true;
    }
    match (engine.canonicalize(), ours.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => engine
            .to_string_lossy()
            .eq_ignore_ascii_case(&ours.to_string_lossy()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_says_which_run() {
        let list = parse_list(&json!([
            {"id": "a", "state": "ENABLED", "path": "C:\\x\\a"},
            {"id": "b", "state": "DISABLED"},
            {"id": "c", "state": "TERMINATED", "path": ""},
        ]))
        .unwrap();
        assert_eq!(
            list.iter()
                .map(|e| (e.id.as_str(), e.enabled))
                .collect::<Vec<_>>(),
            [("a", true), ("b", false), ("c", false)]
        );
        assert_eq!(list[0].path, "C:\\x\\a");
        assert!(parse_list(&json!({"id": "a"})).is_err());
        assert!(parse_list(&json!([{"state": "ENABLED"}])).is_err());
    }

    #[test]
    fn an_answer_is_its_value_or_the_engine_s_refusal() {
        let ok = r#"{"result":{"type":"object","value":{"ok":[1]}}}"#;
        assert_eq!(outcome(Ok(ok.into())), Ok(json!([1])));
        let refused =
            r#"{"result":{"type":"object","value":{"error":"Manifest is not valid JSON."}}}"#;
        assert_eq!(
            outcome(Ok(refused.into())),
            Err("Manifest is not valid JSON.".into())
        );
        let thrown = r#"{"result":{"type":"object"},"exceptionDetails":{"text":"Uncaught","exception":{"description":"TypeError: x"}}}"#;
        assert_eq!(outcome(Ok(thrown.into())), Err("TypeError: x".into()));
        assert_eq!(outcome(Err("no page".into())), Err("no page".into()));
        assert!(evaluated("not json").is_err());
    }

    #[test]
    fn scripts_name_the_extension_as_a_string() {
        let script = set_enabled("abc\"); alert(1); //", false);
        assert!(script.contains(r#"setEnabled("abc\"); alert(1); //", false)"#));
        assert!(load_unpacked().contains("loadUnpacked({failQuietly: true})"));
    }

    #[test]
    fn a_folder_is_the_same_however_it_is_spelled() {
        let dir = std::env::temp_dir();
        assert!(same_folder(&dir.to_string_lossy(), &dir));
        assert!(same_folder("C:\\Ext\\A", Path::new("c:\\ext\\a")));
        assert!(!same_folder("C:\\Ext\\A", Path::new("C:\\Ext\\B")));
    }
}
