//! Content scripts: which of an extension's scripts and style sheets go
//! into a page, when, and into which of its frames - as the manifest's
//! `content_scripts` says.

use serde_json::{Map, Value};

use super::patterns::{any_matches, MatchPattern};

/// When in a page's loading a content script runs.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum RunAt {
    /// Before the page's own scripts, with only the document element there.
    DocumentStart,
    /// Once the document is parsed (`DOMContentLoaded`).
    DocumentEnd,
    /// Once the document has loaded, or soon after (the default).
    DocumentIdle,
}

/// One entry of the manifest's `content_scripts`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentScript {
    pub matches: Vec<String>,
    pub exclude_matches: Vec<String>,
    pub include_globs: Vec<String>,
    pub exclude_globs: Vec<String>,
    /// Paths inside the extension, in order.
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub run_at: RunAt,
    /// Into every frame of the page, not only its top one.
    pub all_frames: bool,
    /// MV3 `world`: the page's own (`MAIN`) instead of the extension's
    /// isolated one.
    pub main_world: bool,
}

/// What a page gets of one extension: its scripts and style sheets, in the
/// manifest's order, with when they run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Injection {
    pub js: Vec<String>,
    pub css: Vec<String>,
    pub run_at: RunAt,
    pub main_world: bool,
}

pub(super) fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(|item| item.trim().to_string())
                .filter(|item| !item.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

/// A path inside the extension: relative, without `..`; None otherwise.
pub(super) fn inner_path(path: &str) -> Option<String> {
    let path = path.trim_start_matches('/').replace('\\', "/");
    if path.is_empty() || path.contains(':') || path.split('/').any(|part| part == "..") {
        return None;
    }
    Some(path)
}

/// The content scripts the manifest declares. Entries with no valid match
/// pattern, or with nothing to inject, are left out.
pub fn declared(document: &Map<String, Value>) -> Vec<ContentScript> {
    let Some(entries) = document.get("content_scripts").and_then(Value::as_array) else {
        return Vec::new();
    };
    entries
        .iter()
        .filter_map(Value::as_object)
        .filter_map(|entry| {
            let matches: Vec<String> = strings(entry.get("matches"))
                .into_iter()
                .filter(|pattern| MatchPattern::parse(pattern).is_some())
                .collect();
            let js: Vec<String> = strings(entry.get("js"))
                .iter()
                .filter_map(|p| inner_path(p))
                .collect();
            let css: Vec<String> = strings(entry.get("css"))
                .iter()
                .filter_map(|p| inner_path(p))
                .collect();
            if matches.is_empty() || (js.is_empty() && css.is_empty()) {
                return None;
            }
            let run_at = match entry.get("run_at").and_then(Value::as_str) {
                Some("document_start") => RunAt::DocumentStart,
                Some("document_end") => RunAt::DocumentEnd,
                _ => RunAt::DocumentIdle,
            };
            Some(ContentScript {
                matches,
                exclude_matches: strings(entry.get("exclude_matches")),
                include_globs: strings(entry.get("include_globs")),
                exclude_globs: strings(entry.get("exclude_globs")),
                js,
                css,
                run_at,
                all_frames: entry
                    .get("all_frames")
                    .and_then(Value::as_bool)
                    .unwrap_or(false),
                main_world: entry.get("world").and_then(Value::as_str) == Some("MAIN"),
            })
        })
        .collect()
}

/// A glob of `include_globs` / `exclude_globs`: `*` any run of characters,
/// `?` one, matched against the whole address.
fn glob_matches(glob: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (glob.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && (p[pi] == '?' || p[pi] == t[ti]) {
            pi += 1;
            ti += 1;
        } else if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if let Some((at, from)) = star {
            pi = at + 1;
            ti = from + 1;
            star = Some((at, from + 1));
        } else {
            return false;
        }
    }
    p[pi..].iter().all(|c| *c == '*')
}

impl ContentScript {
    /// Does it go into a frame showing `address`? `top`: the page's top frame.
    pub fn applies_to(&self, address: &url::Url, top: bool) -> bool {
        if !top && !self.all_frames {
            return false;
        }
        if !any_matches(&self.matches, address) || any_matches(&self.exclude_matches, address) {
            return false;
        }
        let text = address.as_str();
        if !self.include_globs.is_empty()
            && !self
                .include_globs
                .iter()
                .any(|glob| glob_matches(glob, text))
        {
            return false;
        }
        !self
            .exclude_globs
            .iter()
            .any(|glob| glob_matches(glob, text))
    }
}

/// What goes into a frame showing `address` of the scripts `declared`, in
/// the manifest's order.
pub fn for_frame(declared: &[ContentScript], address: &url::Url, top: bool) -> Vec<Injection> {
    declared
        .iter()
        .filter(|script| script.applies_to(address, top))
        .map(|script| Injection {
            js: script.js.clone(),
            css: script.css.clone(),
            run_at: script.run_at,
            main_world: script.main_world,
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest(json: &str) -> Map<String, Value> {
        serde_json::from_str::<Value>(json)
            .unwrap()
            .as_object()
            .unwrap()
            .clone()
    }

    fn url(text: &str) -> url::Url {
        url::Url::parse(text).unwrap()
    }

    const SWITCH: &str = r#"{
        "manifest_version": 3,
        "content_scripts": [
            { "matches": ["https://*.youtube.com/*"], "js": ["content.js"], "css": ["style.css"], "run_at": "document_start" },
            { "matches": ["<all_urls>"], "exclude_matches": ["https://*.example.com/*"], "js": ["/all.js"], "all_frames": true },
            { "matches": ["https://*/*"], "include_globs": ["*watch*"], "exclude_globs": ["*embed*"], "js": ["watch.js"], "world": "MAIN" },
            { "matches": ["nonsense"], "js": ["never.js"] },
            { "matches": ["https://a.example/*"] },
            { "matches": ["https://a.example/*"], "js": ["../outside.js"] }
        ]
    }"#;

    #[test]
    fn the_manifest_s_scripts_are_read_and_the_invalid_left_out() {
        let scripts = declared(&manifest(SWITCH));
        assert_eq!(scripts.len(), 3);
        assert_eq!(scripts[0].run_at, RunAt::DocumentStart);
        assert_eq!(scripts[0].css, ["style.css"]);
        assert_eq!(scripts[1].js, ["all.js"]);
        assert!(scripts[1].all_frames);
        assert_eq!(scripts[1].run_at, RunAt::DocumentIdle);
        assert!(scripts[2].main_world);
        assert!(declared(&manifest(r#"{"name":"x"}"#)).is_empty());
    }

    #[test]
    fn a_page_gets_the_scripts_for_its_address_and_frame() {
        let scripts = declared(&manifest(SWITCH));
        let watch = for_frame(&scripts, &url("https://www.youtube.com/watch?v=1"), true);
        let files: Vec<_> = watch.iter().flat_map(|inject| inject.js.clone()).collect();
        assert_eq!(files, ["content.js", "all.js", "watch.js"]);
        // A frame inside the page: only the scripts for every frame.
        let frame = for_frame(&scripts, &url("https://www.youtube.com/watch?v=1"), false);
        assert_eq!(frame.len(), 1);
        assert_eq!(frame[0].js, ["all.js"]);
        // Excluded by address, and by glob.
        assert!(
            for_frame(&scripts, &url("https://www.example.com/watch"), true)
                .iter()
                .all(|inject| inject.js != ["all.js"])
        );
        let embed = for_frame(&scripts, &url("https://www.youtube.com/embed/watch"), true);
        assert!(embed.iter().all(|inject| inject.js != ["watch.js"]));
        // Not a web page: nothing.
        assert!(for_frame(&scripts, &url("velocity://newtab"), true).is_empty());
    }
}
