//! `chrome.i18n`: an extension's messages in the browser's language, from
//! its `_locales/<locale>/messages.json`, with Chrome's placeholders
//! (`$NAME$`), substitutions (`$1`..`$9`) and predefined messages
//! (`@@extension_id`, `@@ui_locale`, `@@bidi_dir`...).

use std::collections::HashMap;
use std::path::Path;

use serde_json::Value;

/// The most a messages file may be.
const MAX_MESSAGES_BYTES: u64 = 4 * 1024 * 1024;

#[derive(Debug, Clone, Default, PartialEq)]
struct Message {
    text: String,
    /// Placeholder names (lower case) and their content.
    placeholders: HashMap<String, String>,
}

/// The messages of an extension in one language, falling back as Chrome
/// does: the full locale (`pt_BR`), its language (`pt`), then the default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Messages {
    /// Keys in lower case: names are compared without case.
    messages: HashMap<String, Message>,
    ui_locale: String,
}

fn parse(json: &[u8]) -> HashMap<String, Message> {
    let Ok(Value::Object(entries)) = serde_json::from_slice::<Value>(json) else {
        return HashMap::new();
    };
    entries
        .into_iter()
        .filter_map(|(name, entry)| {
            let text = entry.get("message")?.as_str()?.to_string();
            let placeholders = entry
                .get("placeholders")
                .and_then(Value::as_object)
                .map(|list| {
                    list.iter()
                        .filter_map(|(key, value)| {
                            Some((
                                key.to_lowercase(),
                                value.get("content")?.as_str()?.to_string(),
                            ))
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some((name.to_lowercase(), Message { text, placeholders }))
        })
        .collect()
}

/// The locales to look in, best first: `ui` (`pt-BR` or `pt_BR`), its
/// language, then the extension's default.
pub fn chain(ui: &str, default_locale: Option<&str>) -> Vec<String> {
    let ui = ui.replace('-', "_");
    let mut out = vec![ui.clone()];
    if let Some((language, _)) = ui.split_once('_') {
        out.push(language.to_string());
    }
    if let Some(default) = default_locale {
        out.push(default.replace('-', "_"));
    }
    out.dedup();
    out
}

impl Messages {
    /// Reads the messages of the extension in `dir` for the browser's
    /// language `ui` (`ru`, `en-US`).
    pub fn load(dir: &Path, ui: &str, default_locale: Option<&str>) -> Messages {
        let mut files = Vec::new();
        for locale in chain(ui, default_locale) {
            if locale.is_empty()
                || !locale
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                continue;
            }
            let path = dir.join("_locales").join(&locale).join("messages.json");
            let small = std::fs::metadata(&path).is_ok_and(|meta| meta.len() <= MAX_MESSAGES_BYTES);
            if let (true, Ok(bytes)) = (small, std::fs::read(&path)) {
                files.push(bytes);
            }
        }
        Messages::from_files(&files, ui)
    }

    /// The messages of files given best first.
    pub fn from_files(files: &[Vec<u8>], ui: &str) -> Messages {
        let mut messages = HashMap::new();
        // The best goes in last, over the others.
        for file in files.iter().rev() {
            messages.extend(parse(file));
        }
        Messages {
            messages,
            ui_locale: ui.replace('-', "_"),
        }
    }

    /// `i18n.getMessage(name, substitutions)`: "" if there is no such
    /// message.
    pub fn get(&self, name: &str, substitutions: &[String], extension_id: &str) -> String {
        let name = name.to_lowercase();
        match name.as_str() {
            "@@extension_id" => return extension_id.to_string(),
            "@@ui_locale" => return self.ui_locale.clone(),
            "@@bidi_dir" => return if self.rtl() { "rtl" } else { "ltr" }.into(),
            "@@bidi_reversed_dir" => return if self.rtl() { "ltr" } else { "rtl" }.into(),
            "@@bidi_start_edge" => return if self.rtl() { "right" } else { "left" }.into(),
            "@@bidi_end_edge" => return if self.rtl() { "left" } else { "right" }.into(),
            _ => {}
        }
        let Some(message) = self.messages.get(&name) else {
            return String::new();
        };
        // Named placeholders first ($NAME$, to their content), then the
        // substitutions their content and the text carry ($1..$9).
        let named = replace_named(&message.text, &message.placeholders);
        substitute(&named, substitutions)
    }

    /// The messages as a page of the extension is given them (`api.js`'s
    /// `__velocityExtensionMessages`): by lower-case name, named
    /// placeholders already put in, `$1..$9` left for `getMessage`; with
    /// the predefined `@@` messages.
    pub fn for_page(&self, extension_id: &str) -> serde_json::Map<String, Value> {
        let mut out: serde_json::Map<String, Value> = self
            .messages
            .iter()
            .map(|(name, message)| {
                (
                    name.clone(),
                    Value::String(replace_named(&message.text, &message.placeholders)),
                )
            })
            .collect();
        for name in [
            "@@extension_id",
            "@@ui_locale",
            "@@bidi_dir",
            "@@bidi_reversed_dir",
            "@@bidi_start_edge",
            "@@bidi_end_edge",
        ] {
            out.insert(
                name.to_string(),
                Value::String(self.get(name, &[], extension_id)),
            );
        }
        out
    }

    fn rtl(&self) -> bool {
        matches!(
            self.ui_locale.split('_').next().unwrap_or(""),
            "ar" | "he" | "fa" | "ur" | "yi"
        )
    }
}

fn replace_named(text: &str, placeholders: &HashMap<String, String>) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find('$') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        match after.find('$') {
            Some(end)
                if end > 0
                    && after[..end]
                        .chars()
                        .all(|c| c.is_ascii_alphanumeric() || c == '_')
                    && !after[..end].chars().all(|c| c.is_ascii_digit()) =>
            {
                let name = after[..end].to_lowercase();
                match placeholders.get(&name) {
                    Some(content) => out.push_str(content),
                    None => out.push_str(&rest[start..start + end + 2]),
                }
                rest = &after[end + 1..];
            }
            _ => {
                out.push('$');
                rest = after;
            }
        }
    }
    out.push_str(rest);
    out
}

fn substitute(text: &str, substitutions: &[String]) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '$' {
            out.push(c);
            continue;
        }
        match chars.peek().copied() {
            Some('$') => {
                chars.next();
                out.push('$');
            }
            Some(digit @ '1'..='9') => {
                chars.next();
                let index = digit as usize - '1' as usize;
                if let Some(value) = substitutions.get(index) {
                    out.push_str(value);
                }
            }
            _ => out.push('$'),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const EN: &str = r#"{
        "switchOn": { "message": "Skip on $SITE$" , "placeholders": { "site": { "content": "$1" } } },
        "count": { "message": "$1 of $2 videos, $$5" },
        "only_en": { "message": "English only" }
    }"#;
    const RU: &str = r#"{
        "SwitchOn": { "message": "Пропускать на $site$", "placeholders": { "SITE": { "content": "$1" } } }
    }"#;

    #[test]
    fn a_page_gets_its_messages_by_name_with_their_placeholders_in() {
        let messages = Messages::from_files(&[EN.as_bytes().to_vec()], "en");
        let page = messages.for_page("abc");
        assert_eq!(
            page.get("@@extension_id"),
            Some(&Value::String("abc".into()))
        );
        assert!(page.keys().all(|name| *name == name.to_lowercase()));
        assert!(page
            .values()
            .all(|text| !text.as_str().unwrap_or("").contains("$USER$")));
    }

    #[test]
    fn messages_come_in_the_browser_s_language_falling_back_to_the_default() {
        let messages =
            Messages::from_files(&[RU.as_bytes().to_vec(), EN.as_bytes().to_vec()], "ru");
        assert_eq!(
            messages.get("switchon", &["YouTube".into()], "id"),
            "Пропускать на YouTube"
        );
        assert_eq!(messages.get("only_en", &[], "id"), "English only");
        assert_eq!(messages.get("missing", &[], "id"), "");
    }

    #[test]
    fn placeholders_and_substitutions_are_filled_in() {
        let messages = Messages::from_files(&[EN.as_bytes().to_vec()], "en_US");
        assert_eq!(
            messages.get("SWITCHON", &["example.com".into()], "id"),
            "Skip on example.com"
        );
        assert_eq!(
            messages.get("count", &["3".into(), "7".into()], "id"),
            "3 of 7 videos, $5"
        );
        assert_eq!(messages.get("count", &[], "id"), " of  videos, $5");
    }

    #[test]
    fn predefined_messages_and_the_chain_of_locales() {
        let messages = Messages::from_files(&[], "ar");
        assert_eq!(messages.get("@@extension_id", &[], "abc"), "abc");
        assert_eq!(messages.get("@@ui_locale", &[], "abc"), "ar");
        assert_eq!(messages.get("@@bidi_dir", &[], "abc"), "rtl");
        assert_eq!(chain("pt-BR", Some("en")), ["pt_BR", "pt", "en"]);
        assert_eq!(chain("en", Some("en")), ["en"]);
    }

    #[test]
    fn messages_are_read_from_the_extension_s_folder() {
        let dir = std::env::temp_dir().join(format!("velocity-i18n-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        for (locale, body) in [("ru", RU), ("en", EN)] {
            let folder = dir.join("_locales").join(locale);
            std::fs::create_dir_all(&folder).unwrap();
            std::fs::write(folder.join("messages.json"), body.as_bytes()).unwrap();
        }
        let messages = Messages::load(&dir, "ru-RU", Some("en"));
        assert_eq!(
            messages.get("switchOn", &["YouTube".into()], "x"),
            "Пропускать на YouTube"
        );
        assert_eq!(messages.get("only_en", &[], "x"), "English only");
        // A locale that is not a name is never a path.
        let outside = Messages::load(&dir, "../../etc", None);
        assert_eq!(outside.get("only_en", &[], "x"), "");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
