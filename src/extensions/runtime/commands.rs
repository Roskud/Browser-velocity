//! An extension's keyboard commands (`chrome.commands`): those its manifest
//! names under `commands`, each with the shortcut it suggests for this
//! system. A stroke the browser does not take for itself, and one of these
//! is bound to, runs the command: `_execute_action` is a click on the
//! extension's button, any other goes to its `commands.onCommand`.
//!
//! As in Chrome, a shortcut takes Ctrl or Alt (Shift only with one of
//! them), and one key; an extension gets at most four.

use serde_json::{json, Map, Value};

use crate::browser::shortcuts::{Key, KeyStroke};

/// The command that clicks the extension's button (and its older names).
pub const EXECUTE_ACTION: [&str; 3] = [
    "_execute_action",
    "_execute_browser_action",
    "_execute_page_action",
];

/// The suggested shortcuts an extension gets at most.
const MAX_SHORTCUTS: usize = 4;

/// One command of an extension.
#[derive(Debug, Clone, PartialEq)]
pub struct Command {
    pub name: String,
    /// As the manifest has it: possibly a `__MSG_...__` placeholder.
    pub description: String,
    /// Its shortcut, as the manifest writes it (`Ctrl+Shift+Y`), if it has
    /// one that is valid here.
    pub shortcut: Option<String>,
    pub stroke: Option<KeyStroke>,
}

impl Command {
    /// `commands.Command`.
    pub fn to_json(&self) -> Value {
        json!({
            "name": self.name,
            "description": self.description,
            "shortcut": self.shortcut.clone().unwrap_or_default(),
        })
    }

    pub fn is_action(&self) -> bool {
        EXECUTE_ACTION.contains(&self.name.as_str())
    }
}

/// The platform keys of `suggested_key` for this system, best first.
fn platform_keys() -> &'static [&'static str] {
    if cfg!(windows) {
        &["windows", "default"]
    } else if cfg!(target_os = "macos") {
        &["mac", "default"]
    } else {
        &["linux", "default"]
    }
}

/// The commands of a manifest, by name.
pub fn of(document: &Map<String, Value>) -> Vec<Command> {
    let Some(commands) = document.get("commands").and_then(Value::as_object) else {
        return Vec::new();
    };
    let mut bound = 0;
    let mut taken: Vec<KeyStroke> = Vec::new();
    commands
        .iter()
        .map(|(name, entry)| {
            let suggested = entry.get("suggested_key");
            let text = match suggested {
                Some(Value::String(text)) => Some(text.as_str()),
                Some(Value::Object(keys)) => platform_keys()
                    .iter()
                    .find_map(|platform| keys.get(*platform).and_then(Value::as_str)),
                _ => None,
            };
            let stroke = text
                .and_then(parse)
                .filter(|stroke| bound < MAX_SHORTCUTS && !taken.contains(stroke));
            if let Some(stroke) = stroke {
                bound += 1;
                taken.push(stroke);
            }
            let description = entry
                .get("description")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            Command {
                name: name.clone(),
                description,
                shortcut: stroke.and(text).map(str::to_string),
                stroke,
            }
        })
        .collect()
}

/// Reads a shortcut as a manifest writes it: `Ctrl+Shift+Y`, `Alt+P`. Only
/// the keys the browser can tell are read; `Command` (macOS) counts as
/// Ctrl, and `MacCtrl` only on macOS.
pub fn parse(text: &str) -> Option<KeyStroke> {
    let mut ctrl = false;
    let mut shift = false;
    let mut alt = false;
    let mut key = None;
    for part in text.split('+').map(str::trim) {
        match part {
            "Ctrl" | "Command" => ctrl = true,
            "MacCtrl" if cfg!(target_os = "macos") => ctrl = true,
            "Alt" => alt = true,
            "Shift" => shift = true,
            _ if key.is_some() => return None,
            _ => key = Some(key_of(part)?),
        }
    }
    // One key, with Ctrl or Alt.
    let key = key?;
    (ctrl || alt).then_some(KeyStroke {
        key,
        ctrl,
        shift,
        alt,
    })
}

fn key_of(name: &str) -> Option<Key> {
    let bytes = name.as_bytes();
    if bytes.len() == 1 {
        let c = bytes[0];
        return match c {
            b'A'..=b'Z' => Some(Key::Letter(c)),
            b'0'..=b'9' => Some(Key::Digit(c)),
            _ => None,
        };
    }
    if let Some(number) = name.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()) {
        return (1..=12).contains(&number).then_some(Key::Function(number));
    }
    Some(match name {
        "Home" => Key::Home,
        "End" => Key::End,
        "PageUp" => Key::PageUp,
        "PageDown" => Key::PageDown,
        "Delete" => Key::Delete,
        "Left" => Key::Left,
        "Right" => Key::Right,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_shortcut_is_read_as_a_manifest_writes_it() {
        let stroke = parse("Ctrl+Shift+Y").unwrap();
        assert_eq!(stroke.key, Key::Letter(b'Y'));
        assert!(stroke.ctrl && stroke.shift && !stroke.alt);
        assert_eq!(parse("Alt+7").unwrap().key, Key::Digit(b'7'));
        assert_eq!(parse("Alt+F5").unwrap().key, Key::Function(5));
        // A key alone, or Shift alone, or two keys: none.
        assert_eq!(parse("Y"), None);
        assert_eq!(parse("Shift+Y"), None);
        assert_eq!(parse("Ctrl+Y+U"), None);
        assert_eq!(parse("Ctrl+Comma2"), None);
    }

    #[test]
    fn commands_get_the_shortcut_suggested_for_this_system() {
        let document: Value = serde_json::from_str(
            r#"{"commands": {
                "_execute_action": {"suggested_key": {"default": "Ctrl+Shift+U", "linux": "Alt+Shift+U", "windows": "Alt+Shift+W"}},
                "zap": {"description": "__MSG_zap__"},
                "again": {"suggested_key": "Ctrl+Shift+U", "description": "Same keys"}
            }}"#,
        )
        .unwrap();
        let commands = of(document.as_object().unwrap());
        assert_eq!(commands.len(), 3);
        let action = commands
            .iter()
            .find(|c| c.name == "_execute_action")
            .unwrap();
        assert!(action.is_action());
        let expected = if cfg!(windows) {
            "Alt+Shift+W"
        } else if cfg!(target_os = "macos") {
            "Ctrl+Shift+U"
        } else {
            "Alt+Shift+U"
        };
        assert_eq!(action.shortcut.as_deref(), Some(expected));
        let zap = commands.iter().find(|c| c.name == "zap").unwrap();
        assert_eq!(zap.stroke, None);
        assert_eq!(zap.to_json()["shortcut"], "");
        assert_eq!(zap.to_json()["description"], "__MSG_zap__");
    }

    #[test]
    fn two_commands_never_share_a_stroke() {
        let document: Value = serde_json::from_str(
            r#"{"commands": {
                "a": {"suggested_key": "Alt+Shift+A"},
                "b": {"suggested_key": "Alt+Shift+A"}
            }}"#,
        )
        .unwrap();
        let commands = of(document.as_object().unwrap());
        let bound: Vec<_> = commands.iter().filter(|c| c.stroke.is_some()).collect();
        assert_eq!(bound.len(), 1);
    }
}
