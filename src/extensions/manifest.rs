//! What an extension says about itself: `manifest.json`.
//!
//! The file is the extension author's. Everything in it is read as a claim
//! to be shown or judged, nothing as an instruction: names are clipped and
//! shown as text, paths are checked before they are used, and what the
//! extension asks to be allowed is weighed in [`super::permissions`].

use serde_json::{Map, Value};

/// Longest name or description kept, in characters.
const MAX_TEXT_CHARS: usize = 300;
/// Most entries of one list (permissions, sites) that are looked at.
const MAX_LIST: usize = 2000;
/// The largest manifest or message file read.
pub const MAX_MANIFEST_BYTES: usize = 2 * 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ManifestError {
    #[error("the package has no manifest.json")]
    Missing,
    #[error("manifest.json is too large")]
    TooLarge,
    #[error("manifest.json is not valid JSON")]
    NotJson,
    #[error("manifest.json does not describe an extension: {0}")]
    Invalid(&'static str),
}

impl ManifestError {
    pub fn code(&self) -> &'static str {
        match self {
            ManifestError::Missing => "extension_no_manifest",
            ManifestError::TooLarge | ManifestError::NotJson | ManifestError::Invalid(_) => {
                "extension_bad_manifest"
            }
        }
    }
}

/// The manifest of an extension, as far as the browser looks at it.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Manifest {
    pub manifest_version: u8,
    /// As written: possibly a `__MSG_...__` placeholder.
    pub name: String,
    pub description: String,
    pub version: String,
    /// API permissions it needs (never host patterns).
    pub permissions: Vec<String>,
    /// API permissions it may ask for later.
    pub optional_permissions: Vec<String>,
    /// Sites it needs access to: host permissions and the sites its content
    /// scripts run on, as match patterns.
    pub hosts: Vec<String>,
    /// Sites it may ask for later.
    pub optional_hosts: Vec<String>,
    /// A page of its own for its settings, relative to its directory.
    pub options_page: Option<String>,
    /// The page its toolbar button would show.
    pub popup_page: Option<String>,
    pub default_locale: Option<String>,
    /// The public key that fixes its identifier (base64), if it carries one.
    pub key: Option<String>,
    /// Where the browser it was installed in asks for newer versions: the
    /// store it came from (see `crate::migration`), as written.
    pub update_url: Option<String>,
    /// The largest icon it has, relative to its directory.
    pub icon: Option<String>,
    /// It is something other than an extension: a packaged app or a theme.
    pub kind: Kind,
    /// It replaces pages of the browser (new tab, history, bookmarks).
    pub overrides_pages: bool,
    pub has_background: bool,
    /// The whole document, to be written back with one field changed.
    document: Map<String, Value>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Kind {
    #[default]
    Extension,
    App,
    Theme,
}

/// One-line text from somebody else's file, fit to be shown.
fn shown(text: &str) -> String {
    let spaced: String = text
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect();
    let joined = spaced.split_whitespace().collect::<Vec<_>>().join(" ");
    joined.chars().take(MAX_TEXT_CHARS).collect()
}

/// A list of the manifest that is judged entry by entry. The engine is
/// handed the whole manifest, so there is no entry here that may go
/// unjudged: a list too long, an entry too long or one that is not text
/// refuses the manifest rather than being skipped.
fn strings(value: Option<&Value>) -> Result<Vec<String>, ManifestError> {
    let Some(list) = value.and_then(Value::as_array) else {
        return Ok(Vec::new());
    };
    if list.len() > MAX_LIST {
        return Err(ManifestError::Invalid("a list too long to judge"));
    }
    let mut items = Vec::with_capacity(list.len());
    for item in list {
        let item = item
            .as_str()
            .ok_or(ManifestError::Invalid("a list entry that is not text"))?
            .trim();
        if item.len() > 512 {
            return Err(ManifestError::Invalid("a list entry too long to judge"));
        }
        if !item.is_empty() {
            items.push(item.to_string());
        }
    }
    Ok(items)
}

/// Is this entry of a permission list a site pattern rather than the name of
/// an API? (Version 2 manifests list both together.)
pub fn is_host_pattern(permission: &str) -> bool {
    permission == "<all_urls>" || permission.contains("://")
}

/// Normalizes a relative path inside the extension (accepting leading `/` or
/// `./`), rejecting empty paths, traversal (`..`), mid-path `.`, backslashes,
/// schemes/colons, or control characters.
fn normalize_inner_path(raw: &str) -> Option<&str> {
    let mut path = raw;
    while let Some(rest) = path.strip_prefix('/').or_else(|| path.strip_prefix("./")) {
        path = rest;
    }
    if path.is_empty()
        || path.len() > 512
        || path.contains("://")
        || path.contains('\\')
        || path.contains(':')
        || path
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
        || path.chars().any(char::is_control)
    {
        return None;
    }
    Some(path)
}

/// A path inside the extension as the manifest gives it, if it is one: not
/// absolute, not leading out of the directory, no query.
fn inner_path(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    let path = text.split(['?', '#']).next().unwrap_or("");
    normalize_inner_path(path).map(str::to_string)
}

/// A page path inside the extension (such as `default_popup` or
/// `options_page`), preserving any `?query` or `#hash` suffix.
fn inner_page_path(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    if text.len() > 512 || text.chars().any(char::is_control) {
        return None;
    }
    let split_at = text.find(['?', '#']).unwrap_or(text.len());
    let (raw_path, suffix) = text.split_at(split_at);
    let path = normalize_inner_path(raw_path)?;
    Some(format!("{path}{suffix}"))
}

/// JSON as Chromium reads a manifest: a byte order mark and comments are
/// allowed. Returns the text without them.
fn without_comments(text: &str) -> String {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    let mut in_string = false;
    while let Some(c) = chars.next() {
        if in_string {
            out.push(c);
            match c {
                '\\' => {
                    if let Some(next) = chars.next() {
                        out.push(next);
                    }
                }
                '"' => in_string = false,
                _ => {}
            }
            continue;
        }
        match (c, chars.peek()) {
            ('"', _) => {
                in_string = true;
                out.push(c);
            }
            ('/', Some('/')) => {
                for skipped in chars.by_ref() {
                    if skipped == '\n' {
                        out.push('\n');
                        break;
                    }
                }
            }
            ('/', Some('*')) => {
                chars.next();
                let mut previous = ' ';
                for skipped in chars.by_ref() {
                    if previous == '*' && skipped == '/' {
                        break;
                    }
                    previous = skipped;
                }
                out.push(' ');
            }
            _ => out.push(c),
        }
    }
    out
}

/// Removes trailing commas before `]` or `}` outside string literals, as
/// Chromium's `JSON_ALLOW_TRAILING_COMMAS` parser allows in extension manifests
/// and `_locales/*/messages.json`.
fn strip_trailing_commas(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    let mut in_string = false;
    while i < bytes.len() {
        let ch = text[i..].chars().next().unwrap();
        let len = ch.len_utf8();
        if in_string {
            out.push(ch);
            i += len;
            if ch == '\\' && i < bytes.len() {
                let next = text[i..].chars().next().unwrap();
                out.push(next);
                i += next.len_utf8();
            } else if ch == '"' {
                in_string = false;
            }
            continue;
        }
        if ch == '"' {
            in_string = true;
            out.push(ch);
            i += len;
            continue;
        }
        if ch == ',' {
            let next_non_ws = bytes[i + 1..]
                .iter()
                .copied()
                .find(|b| !b.is_ascii_whitespace());
            if matches!(next_non_ws, Some(b']' | b'}')) {
                i += 1;
                continue;
            }
        }
        out.push(ch);
        i += len;
    }
    out
}

pub(crate) fn parse_json(bytes: &[u8]) -> Option<Map<String, Value>> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if let Ok(Value::Object(map)) = serde_json::from_slice::<Value>(bytes) {
        return Some(map);
    }
    let text = std::str::from_utf8(bytes).ok()?;
    let cleaned = strip_trailing_commas(&without_comments(text));
    match serde_json::from_str::<Value>(&cleaned) {
        Ok(Value::Object(map)) => Some(map),
        _ => None,
    }
}

impl Manifest {
    /// Reads `manifest.json`.
    pub fn parse(bytes: &[u8]) -> Result<Manifest, ManifestError> {
        if bytes.len() > MAX_MANIFEST_BYTES {
            return Err(ManifestError::TooLarge);
        }
        let document = parse_json(bytes).ok_or(ManifestError::NotJson)?;
        let manifest_version = document
            .get("manifest_version")
            .and_then(Value::as_u64)
            .ok_or(ManifestError::Invalid("no manifest_version"))?;
        let manifest_version = u8::try_from(manifest_version)
            .map_err(|_| ManifestError::Invalid("manifest_version"))?;
        let text = |key: &str| document.get(key).and_then(Value::as_str).unwrap_or("");
        let name = shown(text("name"));
        if name.is_empty() {
            return Err(ManifestError::Invalid("no name"));
        }
        let version = text("version").trim().to_string();
        if !valid_version(&version) {
            return Err(ManifestError::Invalid("no usable version"));
        }

        // Version 2 lists sites among the permissions; version 3 lists them
        // apart. Content scripts name theirs themselves.
        let mut permissions = Vec::new();
        let mut hosts = strings(document.get("host_permissions"))?;
        for item in strings(document.get("permissions"))? {
            if is_host_pattern(&item) {
                hosts.push(item);
            } else {
                permissions.push(item);
            }
        }
        if let Some(scripts) = document.get("content_scripts").and_then(Value::as_array) {
            if scripts.len() > MAX_LIST {
                return Err(ManifestError::Invalid("a list too long to judge"));
            }
            for script in scripts {
                hosts.extend(strings(script.get("matches"))?);
            }
        }
        let mut optional_permissions = Vec::new();
        let mut optional_hosts = strings(document.get("optional_host_permissions"))?;
        for item in strings(document.get("optional_permissions"))? {
            if is_host_pattern(&item) {
                optional_hosts.push(item);
            } else {
                optional_permissions.push(item);
            }
        }
        for list in [
            &mut permissions,
            &mut hosts,
            &mut optional_permissions,
            &mut optional_hosts,
        ] {
            list.sort();
            list.dedup();
        }

        let popup_page = ["action", "browser_action", "page_action"]
            .iter()
            .find_map(|key| {
                inner_page_path(
                    document
                        .get(*key)
                        .and_then(|action| action.get("default_popup")),
                )
            });
        let options_page = inner_page_path(document.get("options_page")).or_else(|| {
            inner_page_path(
                document
                    .get("options_ui")
                    .and_then(|options| options.get("page")),
            )
        });
        // The largest icon: the list is by size in pixels (with `default_icon`
        // as fallback if `icons` has none).
        let icon = icon_candidates_from(&document).into_iter().next();
        let kind = if document.contains_key("theme") {
            Kind::Theme
        } else if document.contains_key("app") {
            Kind::App
        } else {
            Kind::Extension
        };
        Ok(Manifest {
            manifest_version,
            name,
            description: shown(text("description")),
            version,
            permissions,
            optional_permissions,
            hosts,
            optional_hosts,
            options_page,
            popup_page,
            default_locale: document
                .get("default_locale")
                .and_then(Value::as_str)
                .filter(|locale| valid_locale(locale))
                .map(str::to_string),
            key: document
                .get("key")
                .and_then(Value::as_str)
                .map(|key| key.split_whitespace().collect::<String>())
                .filter(|key| !key.is_empty()),
            update_url: document
                .get("update_url")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|url| !url.is_empty() && url.len() <= 2048)
                .map(str::to_string),
            icon,
            kind,
            overrides_pages: document.contains_key("chrome_url_overrides"),
            has_background: document.contains_key("background"),
            document,
        })
    }

    /// Icon paths from `manifest.json` ordered from largest to smallest (first
    /// top-level `icons`, then action `default_icon` fallbacks), deduplicated.
    pub fn icon_candidates(&self) -> Vec<String> {
        icon_candidates_from(&self.document)
    }

    /// The manifest as a file again, with `key` set: the public key that
    /// fixes the identifier of the extension. Nothing else is changed.
    pub fn with_key(&self, key_base64: &str) -> Vec<u8> {
        let mut document = self.document.clone();
        document.insert("key".into(), Value::String(key_base64.to_string()));
        serde_json::to_vec_pretty(&Value::Object(document)).unwrap_or_default()
    }

    /// Is the name (or the description) a placeholder for a message of the
    /// extension's own (`__MSG_name__`)? Returns the name of the message.
    pub fn message_key(text: &str) -> Option<&str> {
        let inner = text.strip_prefix("__MSG_")?.strip_suffix("__")?;
        (!inner.is_empty()
            && inner
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '@'))
        .then_some(inner)
    }

    /// The message files worth looking at for a text in one of `languages`
    /// ("ru", "en", "pt-BR"), best first: those languages (normalized to
    /// Chromium's `_locales/` underscore convention, plus base language), then
    /// the extension's own default and `"en"`.
    pub fn locale_files(&self, languages: &[&str]) -> Vec<String> {
        let mut locales: Vec<String> = Vec::new();
        let mut push_locale = |raw: &str| {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                return;
            }
            let underscored = trimmed.replace('-', "_");
            if valid_locale(&underscored) && !locales.contains(&underscored) {
                locales.push(underscored.clone());
            }
            if let Some((base, _)) = underscored.split_once('_') {
                if valid_locale(base) && !locales.iter().any(|existing| existing == base) {
                    locales.push(base.to_string());
                }
            }
        };
        for language in languages {
            push_locale(language);
        }
        if let Some(default) = &self.default_locale {
            push_locale(default);
        }
        push_locale("en");
        locales
            .into_iter()
            .map(|locale| format!("_locales/{locale}/messages.json"))
            .collect()
    }
}

/// A message of a `messages.json`, by name (names are matched without
/// regard to case, as the engine does).
pub fn message_from(messages_json: &[u8], key: &str) -> Option<String> {
    if messages_json.len() > MAX_MANIFEST_BYTES {
        return None;
    }
    let messages = parse_json(messages_json)?;
    let (_, entry) = messages
        .iter()
        .find(|(name, _)| name.eq_ignore_ascii_case(key))?;
    let message = shown(entry.get("message")?.as_str()?);
    (!message.is_empty()).then_some(message)
}

/// Icon candidates from `document`, ordered largest-first (`icons` then
/// action `default_icon` fallbacks) and deduplicated.
fn icon_candidates_from(document: &Map<String, Value>) -> Vec<String> {
    let mut out = Vec::new();
    let collect_map = |map: &Map<String, Value>, out: &mut Vec<String>| {
        let mut sized: Vec<(u32, String)> = map
            .iter()
            .filter_map(|(size, path)| Some((size.parse::<u32>().ok()?, inner_path(Some(path))?)))
            .collect();
        sized.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        for (_, path) in sized {
            if !out.contains(&path) {
                out.push(path);
            }
        }
    };
    if let Some(icons) = document.get("icons").and_then(Value::as_object) {
        collect_map(icons, &mut out);
    }
    for key in ["action", "browser_action", "page_action"] {
        let Some(default_icon) = document.get(key).and_then(|a| a.get("default_icon")) else {
            continue;
        };
        if let Some(map) = default_icon.as_object() {
            collect_map(map, &mut out);
        } else if let Some(path) = inner_path(Some(default_icon)) {
            if !out.contains(&path) {
                out.push(path);
            }
        }
    }
    out
}

fn valid_locale(locale: &str) -> bool {
    (2..=12).contains(&locale.len())
        && locale
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

/// One to four numbers separated by dots, as the engine requires.
pub fn valid_version(version: &str) -> bool {
    let parts: Vec<&str> = version.split('.').collect();
    (1..=4).contains(&parts.len())
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.len() <= 9
                && part.bytes().all(|byte| byte.is_ascii_digit())
                && part.parse::<u32>().is_ok_and(|number| number <= 65_535)
        })
}

/// Orders versions as numbers, part by part.
pub fn compare_versions(a: &str, b: &str) -> std::cmp::Ordering {
    let numbers = |version: &str| -> Vec<u32> {
        version
            .split('.')
            .map(|part| part.parse().unwrap_or(0))
            .collect()
    };
    let (a, b) = (numbers(a), numbers(b));
    let length = a.len().max(b.len());
    let at = |list: &[u32], index: usize| list.get(index).copied().unwrap_or(0);
    (0..length)
        .map(|index| at(&a, index).cmp(&at(&b, index)))
        .find(|ordering| ordering.is_ne())
        .unwrap_or(std::cmp::Ordering::Equal)
}

#[cfg(test)]
mod tests {
    use super::*;

    const FULL: &str = r#"{
        "manifest_version": 3,
        "name": "__MSG_extName__",
        "description": "Blocks\n  things\tquietly.",
        "version": "2024.11.3.1",
        "default_locale": "en",
        "permissions": ["storage", "declarativeNetRequest", "activeTab", "storage"],
        "optional_permissions": ["management"],
        "host_permissions": ["<all_urls>"],
        "optional_host_permissions": ["https://*.example.org/*"],
        "content_scripts": [
            { "matches": ["https://*.example.com/*", "https://mail.example/*"], "js": ["a.js"] },
            { "matches": ["https://*.example.com/*"], "css": ["a.css"] }
        ],
        "background": { "service_worker": "sw.js" },
        "action": { "default_popup": "popup/index.html?tab=1#top", "default_title": "x" },
        "options_ui": { "page": "/options.html", "open_in_tab": true },
        "icons": { "16": "img/16.png", "128": "img/128.png", "48": "img/48.png", "huge": "x.png" },
        "key": "MIIBIjANBgkq\nhkiG9w0BAQEF",
        "update_url": " https://clients2.google.com/service/update2/crx ",
        "chrome_url_overrides": { "newtab": "tab.html" }
    }"#;

    #[test]
    fn a_manifest_of_version_3() {
        let manifest = Manifest::parse(FULL.as_bytes()).unwrap();
        assert_eq!(manifest.manifest_version, 3);
        assert_eq!(manifest.name, "__MSG_extName__");
        assert_eq!(manifest.description, "Blocks things quietly.");
        assert_eq!(manifest.version, "2024.11.3.1");
        assert_eq!(
            manifest.permissions,
            ["activeTab", "declarativeNetRequest", "storage"]
        );
        assert_eq!(manifest.optional_permissions, ["management"]);
        assert_eq!(
            manifest.hosts,
            [
                "<all_urls>",
                "https://*.example.com/*",
                "https://mail.example/*"
            ]
        );
        assert_eq!(manifest.optional_hosts, ["https://*.example.org/*"]);
        assert_eq!(
            manifest.popup_page.as_deref(),
            Some("popup/index.html?tab=1#top")
        );
        assert_eq!(manifest.options_page.as_deref(), Some("options.html"));
        assert_eq!(manifest.icon.as_deref(), Some("img/128.png"));
        assert_eq!(manifest.key.as_deref(), Some("MIIBIjANBgkqhkiG9w0BAQEF"));
        assert_eq!(
            manifest.update_url.as_deref(),
            Some("https://clients2.google.com/service/update2/crx")
        );
        assert_eq!(manifest.default_locale.as_deref(), Some("en"));
        assert_eq!(manifest.kind, Kind::Extension);
        assert!(manifest.overrides_pages && manifest.has_background);
        assert_eq!(Manifest::message_key(&manifest.name), Some("extName"));
        assert_eq!(
            manifest.locale_files(&["ru", "en"]),
            ["_locales/ru/messages.json", "_locales/en/messages.json"]
        );
    }

    #[test]
    fn a_manifest_of_version_2_lists_sites_among_the_permissions() {
        let manifest = Manifest::parse(
            br#"{
                "manifest_version": 2, "name": " Old\u0000 one ", "version": "1.0",
                "permissions": ["tabs", "http://*/*", "https://*/*", "proxy", "webRequest"],
                "optional_permissions": ["history", "*://*.example.com/*"],
                "browser_action": { "default_popup": "popup.html" },
                "options_page": "options/index.html",
                "background": { "scripts": ["bg.js"] }
            }"#,
        )
        .unwrap();
        assert_eq!(manifest.manifest_version, 2);
        assert_eq!(manifest.name, "Old one");
        assert_eq!(manifest.permissions, ["proxy", "tabs", "webRequest"]);
        assert_eq!(manifest.hosts, ["http://*/*", "https://*/*"]);
        assert_eq!(manifest.optional_permissions, ["history"]);
        assert_eq!(manifest.optional_hosts, ["*://*.example.com/*"]);
        assert_eq!(manifest.popup_page.as_deref(), Some("popup.html"));
        assert_eq!(manifest.options_page.as_deref(), Some("options/index.html"));
        assert_eq!(manifest.icon, None);
        assert_eq!(manifest.key, None);
    }

    #[test]
    fn comments_and_a_byte_order_mark_are_allowed() {
        let text = "\u{feff}{\n  // the name\n  \"name\": \"With // slashes /* inside */\",\n  /* and\n the version */ \"version\": \"1\",\n  \"manifest_version\": 3 // last\n}";
        let manifest = Manifest::parse(text.as_bytes()).unwrap();
        assert_eq!(manifest.name, "With // slashes /* inside */");
        assert_eq!(manifest.version, "1");
        // A quote that is escaped does not end a string.
        let text =
            r#"{ "name": "A \"quoted\" // name", "version": "1", "manifest_version": 3 } // end"#;
        assert_eq!(
            Manifest::parse(text.as_bytes()).unwrap().name,
            "A \"quoted\" // name"
        );
    }

    #[test]
    fn what_is_not_a_manifest() {
        let failure = |text: &str| Manifest::parse(text.as_bytes()).unwrap_err();
        assert_eq!(failure(""), ManifestError::NotJson);
        assert_eq!(failure("[1]"), ManifestError::NotJson);
        assert_eq!(failure("{ name: 1 }"), ManifestError::NotJson);
        assert!(matches!(
            failure(r#"{"name": "x", "version": "1"}"#),
            ManifestError::Invalid(_)
        ));
        assert!(matches!(
            failure(r#"{"manifest_version": 3, "version": "1"}"#),
            ManifestError::Invalid("no name")
        ));
        assert!(matches!(
            failure(r#"{"manifest_version": 3, "name": "\n\t ", "version": "1"}"#),
            ManifestError::Invalid("no name")
        ));
        for version in ["", "1.2.3.4.5", "1..2", "v1", "1.-2", "70000", "1.2.x"] {
            let text = format!(r#"{{"manifest_version": 3, "name": "x", "version": "{version}"}}"#);
            assert!(
                matches!(failure(&text), ManifestError::Invalid(_)),
                "{version}"
            );
        }
        assert!(matches!(
            failure(r#"{"manifest_version": 999, "name": "x", "version": "1"}"#),
            ManifestError::Invalid(_)
        ));
        let huge = format!(
            r#"{{"manifest_version": 3, "name": "x", "version": "1", "pad": "{}"}}"#,
            "a".repeat(MAX_MANIFEST_BYTES)
        );
        assert_eq!(failure(&huge), ManifestError::TooLarge);
        assert_eq!(ManifestError::Missing.code(), "extension_no_manifest");
        assert_eq!(ManifestError::NotJson.code(), "extension_bad_manifest");
    }

    #[test]
    fn paths_that_lead_out_of_the_extension_are_not_taken() {
        let manifest = |popup: &str, options: &str| {
            Manifest::parse(
                serde_json::json!({
                    "manifest_version": 3, "name": "x", "version": "1",
                    "action": { "default_popup": popup },
                    "options_page": options,
                    "icons": { "48": "../../icon.png", "32": "ok.png" },
                })
                .to_string()
                .as_bytes(),
            )
            .unwrap()
        };
        for wrong in [
            "../outside.html",
            "a/../../b.html",
            "https://evil.example/popup.html",
            "C:\\Windows\\x.html",
            "c:/x.html",
            "a\\b.html",
            "",
            "?only=query",
            "a//b.html",
        ] {
            let manifest = manifest(wrong, wrong);
            assert_eq!(manifest.popup_page, None, "{wrong}");
            assert_eq!(manifest.options_page, None, "{wrong}");
            // The icon that leads out is passed over for the one that does not.
            assert_eq!(manifest.icon.as_deref(), Some("ok.png"));
        }
        let dot_slash = manifest("./ui/popup.html?tab=1", "././options.html#general");
        assert_eq!(dot_slash.popup_page.as_deref(), Some("ui/popup.html?tab=1"));
        assert_eq!(
            dot_slash.options_page.as_deref(),
            Some("options.html#general")
        );
        assert_eq!(manifest("a/./b.html", ".").popup_page, None);
        assert_eq!(manifest("a/./b.html", ".").options_page, None);
        let fine = manifest("/ui/popup.html", "options.html#general");
        assert_eq!(fine.popup_page.as_deref(), Some("ui/popup.html"));
        assert_eq!(fine.options_page.as_deref(), Some("options.html#general"));
    }

    #[test]
    fn icon_candidates_order_largest_first_and_fall_back_to_default_icon() {
        let m = Manifest::parse(
            serde_json::json!({
                "manifest_version": 3,
                "name": "x",
                "version": "1",
                "icons": { "16": "./16.png", "512": "512.png", "128": "128.png" },
                "action": { "default_icon": { "32": "32.png", "16": "16.png" } }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(m.icon.as_deref(), Some("512.png"));
        assert_eq!(
            m.icon_candidates(),
            vec!["512.png", "128.png", "16.png", "32.png"]
        );

        let fallback = Manifest::parse(
            serde_json::json!({
                "manifest_version": 3,
                "name": "x",
                "version": "1",
                "action": { "default_icon": "./action.png" }
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(fallback.icon.as_deref(), Some("action.png"));
        assert_eq!(fallback.icon_candidates(), vec!["action.png"]);
    }

    #[test]
    fn apps_and_themes_are_told_apart() {
        let kind = |extra: &str| {
            Manifest::parse(
                format!(r#"{{"manifest_version": 2, "name": "x", "version": "1", {extra}}}"#)
                    .as_bytes(),
            )
            .unwrap()
            .kind
        };
        assert_eq!(kind(r#""theme": {"colors": {}}"#), Kind::Theme);
        assert_eq!(
            kind(r#""app": {"launch": {"web_url": "https://x.example/"}}"#),
            Kind::App
        );
        assert_eq!(kind(r#""background": {"scripts": []}"#), Kind::Extension);
    }

    #[test]
    fn the_key_is_written_back_and_nothing_else_changes() {
        let manifest = Manifest::parse(FULL.as_bytes()).unwrap();
        let written = manifest.with_key("QUJD");
        let again = Manifest::parse(&written).unwrap();
        assert_eq!(again.key.as_deref(), Some("QUJD"));
        let mut expected = manifest.clone();
        expected.key = Some("QUJD".into());
        expected.document.insert("key".into(), "QUJD".into());
        assert_eq!(again, expected);
    }

    #[test]
    fn messages() {
        let messages = r#"{
            // comment
            "extName": { "message": "  Блокировщик\n рекламы ", "description": "x" },
            "EMPTY": { "message": "" },
            "broken": "not an object"
        }"#;
        assert_eq!(
            message_from(messages.as_bytes(), "extname").as_deref(),
            Some("Блокировщик рекламы")
        );
        assert_eq!(message_from(messages.as_bytes(), "empty"), None);
        assert_eq!(message_from(messages.as_bytes(), "broken"), None);
        assert_eq!(message_from(messages.as_bytes(), "missing"), None);
        assert_eq!(message_from(b"not json", "extName"), None);
        assert_eq!(Manifest::message_key("__MSG_app_name__"), Some("app_name"));
        assert_eq!(Manifest::message_key("__MSG___"), None);
        assert_eq!(Manifest::message_key("Plain name"), None);
        assert_eq!(Manifest::message_key("__MSG_a b__"), None);
    }

    #[test]
    fn versions() {
        use std::cmp::Ordering::*;
        assert!(valid_version("0") && valid_version("1.2.3.4") && valid_version("65535.0"));
        assert_eq!(compare_versions("1.10", "1.9"), Greater);
        assert_eq!(compare_versions("1.0", "1"), Equal);
        assert_eq!(compare_versions("2024.1.1", "2024.1.1.1"), Less);
        assert_eq!(compare_versions("3", "2.99.99.99"), Greater);
    }

    #[test]
    fn nothing_in_a_judged_list_goes_unjudged() {
        // The engine is handed the whole manifest: an entry this reader
        // would skip is an entry nobody judged.
        let with = |field: &str, list: serde_json::Value| {
            let mut document = serde_json::json!({
                "manifest_version": 3, "name": "x", "version": "1"
            });
            document[field] = list;
            Manifest::parse(document.to_string().as_bytes())
        };
        let padded = |last: &str| {
            let mut list: Vec<String> = vec!["storage".into(); MAX_LIST];
            list.push(last.into());
            serde_json::json!(list)
        };
        for field in [
            "permissions",
            "optional_permissions",
            "host_permissions",
            "optional_host_permissions",
        ] {
            assert!(with(field, padded("proxy")).is_err(), "{field}");
            let long = format!("https://*/{}", "*".repeat(600));
            assert!(with(field, serde_json::json!([long])).is_err(), "{field}");
            assert!(
                with(field, serde_json::json!([{ "proxy": true }])).is_err(),
                "{field}"
            );
            assert!(
                with(field, serde_json::json!(vec!["storage"; MAX_LIST])).is_ok(),
                "{field}"
            );
        }
        let scripts: Vec<serde_json::Value> = (0..=MAX_LIST)
            .map(|_| serde_json::json!({ "matches": ["https://a.example/*"], "js": ["a.js"] }))
            .collect();
        assert!(with("content_scripts", serde_json::json!(scripts)).is_err());
        let matches = serde_json::json!([{ "matches": padded("<all_urls>"), "js": ["a.js"] }]);
        assert!(with("content_scripts", matches).is_err());
    }

    #[test]
    fn trailing_commas_and_hyphenated_locales_are_handled_as_in_chromium() {
        let manifest_bytes = br#"{
            // comment with comma,
            "manifest_version": 3,
            "name": "Comma, Test",
            "version": "1.2.3",
            "default_locale": "ru",
            "permissions": ["storage", "tabs",],
        }"#;
        let parsed = Manifest::parse(manifest_bytes).expect("trailing commas accepted");
        assert_eq!(parsed.name, "Comma, Test");
        assert_eq!(parsed.permissions, vec!["storage", "tabs"]);

        let messages_bytes = br#"{
            "extName": { "message": "Hello, world!", },
        }"#;
        assert_eq!(
            message_from(messages_bytes, "extName").as_deref(),
            Some("Hello, world!")
        );

        let files = parsed.locale_files(&["pt-BR", "en", "ru"]);
        assert_eq!(
            files,
            vec![
                "_locales/pt_BR/messages.json",
                "_locales/pt/messages.json",
                "_locales/en/messages.json",
                "_locales/ru/messages.json",
            ]
        );
    }
}
