//! `chrome.windows` for extensions the browser runs itself: the browser's
//! windows as Chrome describes them, from what the browser tells the host
//! of them ([`WindowInfo`]) and of their tabs. Reading is answered here;
//! opening, changing and closing a window is the browser's to do
//! (`calls::Request::Window`), read by `crate::extensions::windows`, which
//! the WebView2 build uses for the same calls.

use serde_json::{json, Value};

use super::tabs::{tab_json, TabInfo};
use crate::extensions::windows::Kind;

/// What the browser tells of one of its windows.
#[derive(Debug, Clone, PartialEq)]
pub struct WindowInfo {
    pub id: u64,
    pub kind: Kind,
    pub left: i64,
    pub top: i64,
    pub width: i64,
    pub height: i64,
    /// "normal", "minimized", "maximized" or "fullscreen".
    pub state: &'static str,
    pub private: bool,
}

/// The browser's tabs, and whether the extension may see a tab's address.
pub type TabsSeen<'a> = (&'a [TabInfo], &'a dyn Fn(&TabInfo) -> bool);

/// A window as `chrome.windows.Window`; with `tabs`, its tabs (each as the
/// extension may see it: `with_url(tab)`).
pub fn window_json(window: &WindowInfo, focused: bool, tabs: Option<TabsSeen>) -> Value {
    let mut value = json!({
        "id": window.id,
        "focused": focused,
        "top": window.top,
        "left": window.left,
        "width": window.width,
        "height": window.height,
        "incognito": window.private,
        "type": window.kind.as_str(),
        "state": window.state,
        "alwaysOnTop": false,
    });
    if let Some((all, with_url)) = tabs {
        let mut own: Vec<&TabInfo> = all
            .iter()
            .filter(|tab| tab.window_id == window.id)
            .collect();
        own.sort_by_key(|tab| tab.index);
        value["tabs"] = Value::Array(
            own.into_iter()
                .map(|tab| tab_json(tab, with_url(tab)))
                .collect(),
        );
    }
    value
}

/// The window changes extensions hear of: `windows.onCreated` (with the
/// window) and `windows.onRemoved` (with its id).
pub fn changes<'a>(
    before: &'a [WindowInfo],
    after: &'a [WindowInfo],
) -> (Vec<&'a WindowInfo>, Vec<&'a WindowInfo>) {
    let created = after
        .iter()
        .filter(|window| !before.iter().any(|was| was.id == window.id))
        .collect();
    let removed = before
        .iter()
        .filter(|window| !after.iter().any(|now| now.id == window.id))
        .collect();
    (created, removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn window(id: u64) -> WindowInfo {
        WindowInfo {
            id,
            kind: Kind::Normal,
            left: 10,
            top: 20,
            width: 800,
            height: 600,
            state: "normal",
            private: false,
        }
    }

    #[test]
    fn a_window_has_its_tabs_in_order_each_as_the_extension_may_see_it() {
        let tab = |id: u64, window: u64, index: usize, url: &str| TabInfo {
            id,
            window_id: window,
            index,
            url: url.into(),
            ..TabInfo::default()
        };
        let tabs = [
            tab(3, 1, 1, "https://seen.example/"),
            tab(4, 2, 0, "https://other-window.example/"),
            tab(2, 1, 0, "https://hidden.example/"),
        ];
        let seen = |tab: &TabInfo| tab.url.contains("seen");
        let value = window_json(&window(1), true, Some((&tabs, &seen)));
        assert_eq!(value["focused"], true);
        assert_eq!(value["type"], "normal");
        let listed: Vec<Value> = value["tabs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|tab| json!([tab["id"], tab.get("url")]))
            .collect();
        assert_eq!(
            listed,
            vec![json!([2, null]), json!([3, "https://seen.example/"])]
        );
        assert_eq!(window_json(&window(1), false, None).get("tabs"), None);
    }

    #[test]
    fn created_and_removed_windows_are_found() {
        let before = [window(1), window(2)];
        let after = [window(2), window(3)];
        let (created, removed) = changes(&before, &after);
        assert_eq!(created.iter().map(|w| w.id).collect::<Vec<_>>(), vec![3]);
        assert_eq!(removed.iter().map(|w| w.id).collect::<Vec<_>>(), vec![1]);
    }
}
