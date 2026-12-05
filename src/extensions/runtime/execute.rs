//! `chrome.scripting.executeScript`, `insertCSS` and `removeCSS`: code or
//! style an extension puts into a tab's page when it asks, not at a
//! document's start as content scripts are. The runtime checks that the
//! extension may (the `scripting` permission and access to the tab's
//! address) and reads its files; the engine's layer runs it in the tab's
//! top document and reports the result, which answers the call.
//!
//! As content scripts there, the code runs in the page's own world (Servo
//! has no isolated ones), and frames other than the top one are not
//! reached: a call that names one fails, as Chrome fails for a frame it
//! does not have.

use std::path::Path;

use serde_json::{json, Value};

/// What runs.
#[derive(Debug, Clone, PartialEq)]
pub enum Code {
    /// The source of a function, called with `args`; its result (a
    /// promise's, once it settles) is the call's.
    Function { source: String, args: Vec<Value> },
    /// Script files' text, one after another; the value of the last
    /// statement is the result.
    Files(String),
    /// Style put into the page, or taken out of it.
    Css { css: String, remove: bool },
}

/// One piece of code for the engine to run, answered with
/// [`super::host::Host::executed`] (or, for a function, the bridge message
/// `{"type": "executed", "token", "result" | "error"}` from the extension's
/// content-script channel in that tab).
#[derive(Debug, Clone, PartialEq)]
pub struct Execution {
    pub token: u64,
    pub tab: u64,
    pub extension: String,
    pub code: Code,
}

/// What kind of call it answers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Script,
    Css,
}

/// An `injection` (`ScriptInjection` or `CSSInjection`) read.
#[derive(Debug, PartialEq)]
pub struct Asked {
    pub tab: u64,
    pub code: Code,
}

/// The tab of an injection's `target`, if it is the top frame it is about.
fn target_tab(injection: &Value) -> Result<u64, String> {
    let target = injection
        .get("target")
        .ok_or("The injection needs a target.")?;
    let tab = target
        .get("tabId")
        .and_then(Value::as_u64)
        .ok_or("The target needs a tabId.")?;
    if let Some(frames) = target.get("frameIds").and_then(Value::as_array) {
        if let Some(frame) = frames.iter().find(|frame| frame.as_u64() != Some(0)) {
            return Err(format!("No frame with id {frame} in tab with id {tab}."));
        }
    }
    if target.get("documentIds").is_some() {
        return Err("documentIds are not supported in Velocity yet.".into());
    }
    Ok(tab)
}

/// The text of `files`, paths in the extension at `dir`, in order.
fn read_files(dir: &Path, files: &Value) -> Result<Vec<String>, String> {
    let list = files.as_array().ok_or("files must be a list.")?;
    if list.is_empty() {
        return Err("No files given.".into());
    }
    list.iter()
        .map(|file| {
            let name = file.as_str().ok_or("A file must be a path.")?;
            let path = super::content_scripts::inner_path(name)
                .ok_or_else(|| format!("Could not load file: '{name}'."))?;
            std::fs::read_to_string(dir.join(path))
                .map_err(|_| format!("Could not load file: '{name}'."))
        })
        .collect()
}

/// Reads `scripting.executeScript`'s injection (`func` comes as its
/// source, `funcSource`, from `api.js`).
pub fn script(injection: &Value, dir: &Path) -> Result<Asked, String> {
    let tab = target_tab(injection)?;
    let source = injection.get("funcSource").and_then(Value::as_str);
    let files = injection.get("files");
    let code = match (source, files) {
        (Some(_), Some(_)) | (None, None) => {
            return Err("Exactly one of 'func' and 'files' must be specified.".into())
        }
        (Some(source), None) => Code::Function {
            source: source.to_string(),
            args: injection
                .get("args")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default(),
        },
        (None, Some(files)) => Code::Files(read_files(dir, files)?.join("\n;\n")),
    };
    Ok(Asked { tab, code })
}

/// Reads `insertCSS`'s or `removeCSS`'s injection.
pub fn css(injection: &Value, dir: &Path, remove: bool) -> Result<Asked, String> {
    let tab = target_tab(injection)?;
    let css = match (
        injection.get("css").and_then(Value::as_str),
        injection.get("files"),
    ) {
        (Some(_), Some(_)) | (None, None) => {
            return Err("Exactly one of 'css' and 'files' must be specified.".into())
        }
        (Some(css), None) => css.to_string(),
        (None, Some(files)) => read_files(dir, files)?.join("\n"),
    };
    Ok(Asked {
        tab,
        code: Code::Css { css, remove },
    })
}

/// The answer to the call, once the code ran: `executeScript`'s list of
/// `InjectionResult`s (the top frame's), or nothing for style.
pub fn answer(kind: Kind, result: Result<Value, String>) -> Result<Option<Value>, String> {
    let value = result?;
    Ok(match kind {
        Kind::Script => Some(json!([{"frameId": 0, "result": value}])),
        Kind::Css => None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_injection_is_read_for_the_top_frame_only() {
        let dir = std::env::temp_dir();
        let asked = script(
            &json!({"target": {"tabId": 4}, "funcSource": "(a) => a + 1", "args": [1]}),
            &dir,
        )
        .unwrap();
        assert_eq!(asked.tab, 4);
        assert_eq!(
            asked.code,
            Code::Function {
                source: "(a) => a + 1".into(),
                args: vec![json!(1)]
            }
        );
        assert!(script(
            &json!({"target": {"tabId": 4, "frameIds": [3]}, "funcSource": "x"}),
            &dir
        )
        .unwrap_err()
        .contains("No frame with id 3"));
        assert!(script(&json!({"target": {"tabId": 4}}), &dir).is_err());
        assert!(script(&json!({"target": {"tabId": 4}, "files": ["../x.js"]}), &dir).is_err());
        let style = css(&json!({"target": {"tabId": 2}, "css": "a{}"}), &dir, true).unwrap();
        assert_eq!(
            style.code,
            Code::Css {
                css: "a{}".into(),
                remove: true
            }
        );
    }

    #[test]
    fn a_script_s_result_is_the_top_frame_s() {
        assert_eq!(
            answer(Kind::Script, Ok(json!(5))),
            Ok(Some(json!([{"frameId": 0, "result": 5}])))
        );
        assert_eq!(answer(Kind::Css, Ok(Value::Null)), Ok(None));
        assert_eq!(answer(Kind::Script, Err("x".into())), Err("x".into()));
    }
}
