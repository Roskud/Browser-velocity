//! `chrome.tabs` over the browser's own tabs: what an extension is told of
//! a tab (`tabs.Tab`), which tabs a `tabs.query` finds, and what a
//! `tabs.create` / `tabs.update` asks the browser to do, checked.
//!
//! The browser gives the runtime what it knows of its tabs and windows
//! (`TabInfo`); the runtime answers from that. Which window is the
//! caller's "current" one is the caller's: a content script's is its tab's
//! window, an extension's popup's is the browser window it opened over.

use serde_json::{json, Value};

use super::patterns::MatchPattern;

/// What the browser knows of one of its tabs.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct TabInfo {
    pub id: u64,
    pub window_id: u64,
    pub index: usize,
    pub url: String,
    pub title: String,
    pub favicon_url: Option<String>,
    pub active: bool,
    pub pinned: bool,
    pub audible: bool,
    pub muted: bool,
    pub loading: bool,
    /// Unloaded to save memory: its page comes back when it is shown.
    pub discarded: bool,
    pub private: bool,
    pub opener: Option<u64>,
    pub width: u32,
    pub height: u32,
    /// The page's zoom factor (0: not told, as 1).
    pub zoom: f64,
}

/// The windows a query's `currentWindow` and `lastFocusedWindow` name.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct WindowsOfCaller {
    /// The caller's own window, if it has one.
    pub current: Option<u64>,
    pub last_focused: Option<u64>,
}

/// A tab as `tabs.Tab`. `with_url`: the extension may see its address and
/// title (the `tabs` permission, or a host permission for its site).
pub fn tab_json(tab: &TabInfo, with_url: bool) -> Value {
    let mut value = json!({
        "id": tab.id,
        "index": tab.index,
        "windowId": tab.window_id,
        "active": tab.active,
        "highlighted": tab.active,
        "selected": tab.active,
        "pinned": tab.pinned,
        "audible": tab.audible,
        "discarded": tab.discarded,
        "autoDiscardable": true,
        "mutedInfo": { "muted": tab.muted },
        "status": if tab.loading { "loading" } else { "complete" },
        "incognito": tab.private,
        "width": tab.width,
        "height": tab.height,
        "groupId": -1,
    });
    if let Some(opener) = tab.opener {
        value["openerTabId"] = json!(opener);
    }
    if with_url {
        value["url"] = json!(tab.url);
        value["title"] = json!(tab.title);
        if let Some(icon) = &tab.favicon_url {
            value["favIconUrl"] = json!(icon);
        }
    }
    value
}

/// Why a query or call was refused, in `lastError`'s words.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TabsError(pub String);

fn title_glob(pattern: &str, text: &str) -> bool {
    let (p, t): (Vec<char>, Vec<char>) = (pattern.chars().collect(), text.chars().collect());
    let (mut pi, mut ti) = (0, 0);
    let mut star: Option<(usize, usize)> = None;
    while ti < t.len() {
        if pi < p.len() && p[pi] == '*' {
            star = Some((pi, ti));
            pi += 1;
        } else if pi < p.len() && p[pi] == t[ti] {
            pi += 1;
            ti += 1;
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

/// `tabs.query(query)` over `tabs`, for a caller whose windows are `of`.
/// A private tab is never found by an extension that is not allowed in
/// private windows (`private_allowed`).
pub fn query(
    tabs: &[TabInfo],
    query: &Value,
    of: WindowsOfCaller,
    private_allowed: bool,
) -> Result<Vec<TabInfo>, TabsError> {
    let empty = serde_json::Map::new();
    let query = match query {
        Value::Object(map) => map,
        Value::Null => &empty,
        _ => return Err(TabsError("Invalid query: an object".into())),
    };
    let patterns: Option<Vec<MatchPattern>> = match query.get("url") {
        None | Some(Value::Null) => None,
        Some(Value::String(one)) => Some(vec![MatchPattern::parse(one)
            .ok_or_else(|| TabsError(format!("Invalid url pattern '{one}'")))?]),
        Some(Value::Array(list)) => Some(
            list.iter()
                .map(|item| {
                    let text = item.as_str().unwrap_or("");
                    MatchPattern::parse(text)
                        .ok_or_else(|| TabsError(format!("Invalid url pattern '{text}'")))
                })
                .collect::<Result<_, _>>()?,
        ),
        Some(_) => return Err(TabsError("Invalid url: a pattern or a list of them".into())),
    };
    let flag = |key: &str| query.get(key).and_then(Value::as_bool);
    Ok(tabs
        .iter()
        .filter(|tab| private_allowed || !tab.private)
        .filter(|tab| {
            let address = url::Url::parse(&tab.url).ok();
            flag("active").is_none_or(|wanted| tab.active == wanted)
                && flag("highlighted").is_none_or(|wanted| tab.active == wanted)
                && flag("pinned").is_none_or(|wanted| tab.pinned == wanted)
                && flag("audible").is_none_or(|wanted| tab.audible == wanted)
                && flag("muted").is_none_or(|wanted| tab.muted == wanted)
                && flag("discarded").is_none_or(|wanted| tab.discarded == wanted)
                && query
                    .get("status")
                    .and_then(Value::as_str)
                    .is_none_or(|status| status == if tab.loading { "loading" } else { "complete" })
                && query
                    .get("windowId")
                    .and_then(Value::as_i64)
                    .is_none_or(|id| {
                        // -2: the caller's current window.
                        if id == -2 {
                            of.current == Some(tab.window_id)
                        } else {
                            u64::try_from(id).ok() == Some(tab.window_id)
                        }
                    })
                && query
                    .get("index")
                    .and_then(Value::as_u64)
                    .is_none_or(|index| index == tab.index as u64)
                && query
                    .get("title")
                    .and_then(Value::as_str)
                    .is_none_or(|pattern| title_glob(pattern, &tab.title))
                && patterns.as_ref().is_none_or(|patterns| {
                    address
                        .as_ref()
                        .is_some_and(|address| patterns.iter().any(|p| p.matches(address)))
                })
                // true: that window of the caller's (nothing if it has
                // none); false: any other.
                && flag("currentWindow").is_none_or(|wanted| {
                    (of.current == Some(tab.window_id)) == wanted
                })
                && flag("lastFocusedWindow").is_none_or(|wanted| {
                    (of.last_focused == Some(tab.window_id)) == wanted
                })
        })
        .cloned()
        .collect())
}

/// What `tabs.create` asks for, checked.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Create {
    pub url: Option<String>,
    pub active: bool,
    pub pinned: bool,
    pub window_id: Option<u64>,
    pub index: Option<usize>,
    pub opener: Option<u64>,
}

/// An address an extension may open in a tab: a web page, or a page of its
/// own (`base` is its `chrome-extension://<id>/`, a relative address is
/// resolved against it). Never another extension's page, nor the browser's.
pub fn openable(url: &str, base: &url::Url) -> Result<String, TabsError> {
    let resolved = base
        .join(url)
        .map_err(|_| TabsError(format!("Invalid url: '{url}'")))?;
    let allowed = match resolved.scheme() {
        "http" | "https" | "ftp" | "data" => true,
        "chrome-extension" => resolved.host_str() == base.host_str(),
        "about" => resolved.as_str() == "about:blank",
        _ => false,
    };
    if !allowed {
        return Err(TabsError(format!("Cannot navigate to '{url}'")));
    }
    Ok(resolved.into())
}

/// `tabs.create(properties)`.
pub fn create(properties: &Value, base: &url::Url) -> Result<Create, TabsError> {
    let get = |key: &str| properties.get(key);
    Ok(Create {
        url: get("url")
            .and_then(Value::as_str)
            .map(|url| openable(url, base))
            .transpose()?,
        active: get("active").and_then(Value::as_bool).unwrap_or(true),
        pinned: get("pinned").and_then(Value::as_bool).unwrap_or(false),
        window_id: get("windowId").and_then(Value::as_u64),
        index: get("index")
            .and_then(Value::as_u64)
            .map(|index| index as usize),
        opener: get("openerTabId").and_then(Value::as_u64),
    })
}

/// What `tabs.update` asks for, checked: only what was given changes.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Update {
    pub url: Option<String>,
    pub active: Option<bool>,
    pub pinned: Option<bool>,
    pub muted: Option<bool>,
}

/// `tabs.update(tabId?, properties)`.
pub fn update(properties: &Value, base: &url::Url) -> Result<Update, TabsError> {
    let get = |key: &str| properties.get(key);
    Ok(Update {
        url: get("url")
            .and_then(Value::as_str)
            .map(|url| openable(url, base))
            .transpose()?,
        active: get("active")
            .or_else(|| get("highlighted"))
            .and_then(Value::as_bool),
        pinned: get("pinned").and_then(Value::as_bool),
        muted: get("muted").and_then(Value::as_bool),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tab(id: u64, window_id: u64, url: &str, active: bool) -> TabInfo {
        TabInfo {
            id,
            window_id,
            index: id as usize,
            url: url.into(),
            title: format!("Tab {id}"),
            active,
            ..TabInfo::default()
        }
    }

    fn ids(found: &[TabInfo]) -> Vec<u64> {
        found.iter().map(|tab| tab.id).collect()
    }

    fn tabs() -> Vec<TabInfo> {
        let mut private = tab(5, 3, "https://private.example/", true);
        private.private = true;
        vec![
            tab(1, 1, "https://www.youtube.com/watch?v=1", true),
            tab(2, 1, "https://example.com/", false),
            tab(3, 2, "https://www.youtube.com/", true),
            tab(4, 2, "velocity://settings", false),
            private,
        ]
    }

    #[test]
    fn the_active_tab_of_the_caller_s_window_is_found() {
        let of = WindowsOfCaller {
            current: Some(1),
            last_focused: Some(2),
        };
        let found = query(
            &tabs(),
            &json!({"active": true, "currentWindow": true}),
            of,
            false,
        )
        .unwrap();
        assert_eq!(ids(&found), [1]);
        let found = query(
            &tabs(),
            &json!({"active": true, "lastFocusedWindow": true}),
            of,
            false,
        )
        .unwrap();
        assert_eq!(ids(&found), [3]);
        // A caller with no window of its own (a background): nothing current.
        let none = WindowsOfCaller::default();
        assert!(query(&tabs(), &json!({"currentWindow": true}), none, false)
            .unwrap()
            .is_empty());
        let found = query(&tabs(), &json!({"windowId": -2}), of, false).unwrap();
        assert_eq!(ids(&found), [1, 2]);
    }

    #[test]
    fn tabs_are_found_by_address_title_and_state() {
        let of = WindowsOfCaller::default();
        let found = query(
            &tabs(),
            &json!({"url": "https://*.youtube.com/*"}),
            of,
            false,
        )
        .unwrap();
        assert_eq!(ids(&found), [1, 3]);
        let found = query(
            &tabs(),
            &json!({"url": ["*://example.com/*", "https://www.youtube.com/"]}),
            of,
            false,
        )
        .unwrap();
        assert_eq!(ids(&found), [2, 3]);
        let found = query(&tabs(), &json!({"title": "Tab 4"}), of, false).unwrap();
        assert_eq!(ids(&found), [4]);
        assert_eq!(
            ids(&query(&tabs(), &json!({"active": false}), of, false).unwrap()),
            [2, 4]
        );
        assert!(query(&tabs(), &json!({"url": "not a pattern"}), of, false).is_err());
        // A private tab only for an extension allowed there.
        assert_eq!(
            ids(&query(&tabs(), &Value::Null, of, false).unwrap()),
            [1, 2, 3, 4]
        );
        assert_eq!(
            ids(&query(&tabs(), &Value::Null, of, true).unwrap()),
            [1, 2, 3, 4, 5]
        );
    }

    #[test]
    fn a_tab_tells_its_address_only_to_an_extension_that_may_see_it() {
        let shown = tab_json(&tabs()[0], true);
        assert_eq!(shown["url"], "https://www.youtube.com/watch?v=1");
        assert_eq!(shown["active"], true);
        assert_eq!(shown["status"], "complete");
        let hidden = tab_json(&tabs()[0], false);
        assert!(hidden.get("url").is_none() && hidden.get("title").is_none());
        assert_eq!(hidden["id"], 1);
    }

    #[test]
    fn an_extension_opens_web_pages_and_its_own_only() {
        let base = url::Url::parse("chrome-extension://abcdefghijklmnopabcdefghijklmnop/").unwrap();
        assert_eq!(
            openable("options.html", &base).unwrap(),
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/options.html"
        );
        assert_eq!(
            openable("https://example.com/", &base).unwrap(),
            "https://example.com/"
        );
        for refused in [
            "chrome-extension://otherotherotherotherotherotherot/page.html",
            "velocity://settings",
            "chrome://settings",
            "file:///C:/secret.txt",
            "javascript:alert(1)",
        ] {
            assert!(openable(refused, &base).is_err(), "{refused}");
        }
        let created = create(&json!({"url": "page.html", "active": false}), &base).unwrap();
        assert!(!created.active);
        assert!(created.url.unwrap().ends_with("/page.html"));
        assert!(create(&json!({"url": "velocity://newtab"}), &base).is_err());
        let updated = update(&json!({"muted": true}), &base).unwrap();
        assert_eq!(
            updated,
            Update {
                muted: Some(true),
                ..Update::default()
            }
        );
    }
}
