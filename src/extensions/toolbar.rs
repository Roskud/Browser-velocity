//! What the toolbar and its extensions menu show of the installed
//! extensions.
//!
//! The toolbar has a button for the extensions menu and, next to it, a
//! button for every extension pinned to it. The menu lists the extensions
//! that are turned on, says why they do not run when they do not, and leads
//! to the extensions page. Clicking an extension opens its window (the page
//! its manifest names for its toolbar button) under the button.
//!
//! The toolbar's part travels in the toolbar state, which is sent often, so
//! it carries no icons: those are sent on their own ([`icons`]) when they
//! change.

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use super::store::Installed;

/// How extensions stand in this run of the browser.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct EngineState {
    /// This build has an engine that runs extensions (WebView2).
    pub supported: bool,
    /// The engine of this run was started with extensions.
    pub running: bool,
    /// They are held back until the restart a mandatory proxy waits for.
    pub held: bool,
    /// One is turned on, and the engine was started without extensions.
    pub restart_needed: bool,
}

/// What the page in the active tab is, as the menu words it: extensions run
/// on web pages, never on the browser's own.
pub fn page_kind(url: &str) -> &'static str {
    if crate::navigation::is_web_url(url) {
        "web"
    } else if url.starts_with("velocity://") {
        "internal"
    } else {
        "other"
    }
}

/// The extensions the toolbar and the menu offer: those turned on, in the
/// order of the list (by name).
fn offered(installed: &[Installed]) -> impl Iterator<Item = &Installed> {
    installed.iter().filter(|extension| extension.enabled)
}

/// An icon the interface may show: a `data:` image, nothing else.
fn icon_of(extension: &Installed) -> Option<&str> {
    extension
        .icon
        .as_deref()
        .filter(|icon| icon.starts_with("data:image/"))
}

/// A window remembers only which version of its pins was delivered.
/// Engine state can change independently of the installed extensions.
#[derive(Debug, Default)]
pub struct ToolbarPins {
    sent: Option<(u64, EngineState, bool)>,
}

impl ToolbarPins {
    pub fn update(
        &mut self,
        revision: u64,
        installed: &[Installed],
        problems: &HashMap<String, String>,
        state: EngineState,
        private: bool,
    ) -> Option<Value> {
        let key = (revision, state, private);
        if self.sent == Some(key) {
            return None;
        }
        let shown = state.supported && !private && !installed.is_empty();
        let pins: Vec<Value> = offered(installed)
            .filter(|item| shown && item.pinned)
            .map(|item| json!({"id":item.id,"name":item.name,"problem":problems.contains_key(&item.id)}))
            .collect();
        self.sent = Some(key);
        let mut projection = json!({"shown":shown, "running":state.running, "held":state.held});
        projection["pins"] = Value::Array(pins);
        Some(projection)
    }
}

/// The full extension list for callers of the original toolbar API.
pub fn toolbar(
    installed: &[Installed],
    problems: &HashMap<String, String>,
    state: EngineState,
    private: bool,
) -> Value {
    let items: Vec<Value> = offered(installed)
        .map(|extension| {
            json!({
                "id": extension.id,
                "name": extension.name,
                "pinned": extension.pinned,
                "popup": extension.popup_page.is_some(),
                "options": extension.options_page.is_some(),
                "problem": problems.contains_key(&extension.id),
            })
        })
        .collect();
    json!({
        // Extensions do not run in private windows.
        "shown": state.supported && !private && !installed.is_empty(),
        "running": state.running,
        "held": state.held,
        "items": items,
    })
}

/// Compare borrowed image data before constructing any message. Reordering
/// may resend a map, but pinning or changing a warning cannot lose an icon.
pub fn icons_changed(before: &[Installed], after: &[Installed]) -> bool {
    fn entries(installed: &[Installed]) -> impl Iterator<Item = (&str, &str)> {
        offered(installed).filter_map(|item| Some((item.id.as_str(), icon_of(item)?)))
    }
    entries(before).ne(entries(after))
}

/// The icons of the extensions the toolbar shows, by identifier.
pub fn icons(installed: &[Installed]) -> Value {
    let icons: Map<String, Value> = offered(installed)
        .filter_map(|extension| {
            Some((
                extension.id.clone(),
                Value::String(icon_of(extension)?.to_string()),
            ))
        })
        .collect();
    Value::Object(icons)
}

fn item(extension: &Installed, problems: &HashMap<String, String>) -> Value {
    json!({
        "id": extension.id,
        "name": extension.name,
        "icon": icon_of(extension),
        "pinned": extension.pinned,
        "popup": extension.popup_page.is_some(),
        "options": extension.options_page.is_some(),
        "problem": problems.get(&extension.id),
    })
}

fn state_of(state: EngineState, private: bool, page: &str) -> Value {
    json!({
        "supported": state.supported,
        "running": state.running,
        "held": state.held,
        "restart_needed": state.restart_needed,
        "private": private,
        "page": page,
    })
}

/// What the extensions menu shows.
pub fn menu(
    installed: &[Installed],
    problems: &HashMap<String, String>,
    state: EngineState,
    private: bool,
    page: &str,
) -> Value {
    let items: Vec<Value> = offered(installed)
        .map(|extension| item(extension, problems))
        .collect();
    json!({
        "state": state_of(state, private, page),
        "items": items,
        "installed": installed.len(),
    })
}

/// What the menu of one extension's toolbar button shows.
pub fn item_menu(
    installed: &[Installed],
    problems: &HashMap<String, String>,
    state: EngineState,
    private: bool,
    page: &str,
    id: &str,
) -> Value {
    json!({
        "state": state_of(state, private, page),
        "item": offered(installed)
            .find(|extension| extension.id == id)
            .map(|extension| item(extension, problems)),
    })
}

/// Per-extension `chrome.action` / `chrome.browserAction` state driven by the
/// extension's background or pages via the Velocity bridge.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ActionState {
    pub badge_text: String,
    pub badge_color: Option<String>,
    pub title: Option<String>,
    /// What was set for one tab (`tabId`), by the address of its page, the
    /// latest last: shown over the rest while that page is in front. A tab
    /// that goes to another page shows the rest again, as in Chrome, where
    /// a tab's own values end with its page.
    pub pages: Vec<(String, PageAction)>,
}

/// An extension's badge and title for one page; `None` is "as for every
/// page".
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PageAction {
    pub badge_text: Option<String>,
    pub badge_color: Option<String>,
    pub title: Option<String>,
}

/// The pages an extension's values are kept for, at the most.
pub const PAGES_KEPT: usize = 64;

/// What a badge or title for one page is set to: text trimmed and cut.
fn short(text: Option<&str>, limit: usize) -> Option<String> {
    text.map(|text| text.trim().chars().take(limit).collect())
}

impl ActionState {
    /// Updates the badge text, trimming surrounding whitespace and capping to
    /// a short toolbar-friendly length.
    pub fn set_badge_text(&mut self, text: Option<&str>) {
        let trimmed = text.unwrap_or("").trim();
        self.badge_text = trimmed.chars().take(8).collect();
    }

    /// Updates the badge background color from either a CSS color string
    /// (`#rgb`, `#rrggbb`, `#rrggbbaa`) or a 3/4-element `[r, g, b(, a)]` array.
    pub fn set_badge_background_color(&mut self, color: &Value) {
        self.badge_color = parse_badge_color(color);
    }

    /// Updates the toolbar tooltip / accessible title.
    pub fn set_title(&mut self, title: Option<&str>) {
        let trimmed = title.unwrap_or("").trim();
        self.title = if trimmed.is_empty() {
            None
        } else {
            Some(trimmed.chars().take(200).collect())
        };
    }

    pub fn is_empty(&self) -> bool {
        self.badge_text.is_empty()
            && self.badge_color.is_none()
            && self.title.is_none()
            && self.pages.is_empty()
    }

    /// The values of the page at `url`, made if there are none yet (the
    /// oldest page's go when there are too many).
    fn page(&mut self, url: &str) -> &mut PageAction {
        if let Some(at) = self.pages.iter().position(|(page, _)| page == url) {
            let entry = self.pages.remove(at);
            self.pages.push(entry);
        } else {
            if self.pages.len() >= PAGES_KEPT {
                self.pages.remove(0);
            }
            self.pages.push((url.to_string(), PageAction::default()));
        }
        &mut self.pages.last_mut().expect("just pushed").1
    }

    /// `method` (`setBadgeText`, `setBadgeBackgroundColor`, `setTitle`)
    /// with its details: for the page at `page` when the extension named a
    /// tab, else for every page. False for a method it does not know.
    pub fn apply(&mut self, method: &str, details: &Value, page: Option<&str>) -> bool {
        match (method, page) {
            ("setBadgeText", None) => {
                self.set_badge_text(details.get("text").and_then(Value::as_str))
            }
            ("setBadgeBackgroundColor", None) => {
                self.set_badge_background_color(details.get("color").unwrap_or(&Value::Null))
            }
            ("setTitle", None) => self.set_title(details.get("title").and_then(Value::as_str)),
            ("setBadgeText", Some(url)) => {
                let text = short(details.get("text").and_then(Value::as_str), 8);
                self.page(url).badge_text = text;
            }
            ("setBadgeBackgroundColor", Some(url)) => {
                let color = parse_badge_color(details.get("color").unwrap_or(&Value::Null));
                self.page(url).badge_color = color;
            }
            ("setTitle", Some(url)) => {
                let title = short(details.get("title").and_then(Value::as_str), 200)
                    .filter(|title| !title.is_empty());
                self.page(url).title = title;
            }
            _ => return false,
        }
        if let Some(url) = page {
            // Nothing of its own left: the page shows the rest again.
            self.pages
                .retain(|(page, values)| page != url || *values != PageAction::default());
        }
        true
    }
}

/// Parses a Chrome extension badge color (`"#rrggbb"` or `[r, g, b, a]`) into a
/// safe CSS color string, returning `None` for invalid or empty inputs.
pub fn parse_badge_color(value: &Value) -> Option<String> {
    if let Some(raw) = value.as_str() {
        let s = raw.trim();
        if let Some(hex) = s.strip_prefix('#') {
            if matches!(hex.len(), 3 | 4 | 6 | 8) && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Some(format!("#{hex}"));
            }
        }
        return None;
    }
    if let Some(arr) = value.as_array() {
        if arr.len() != 3 && arr.len() != 4 {
            return None;
        }
        let r = arr[0].as_u64().filter(|&v| v <= 255)?;
        let g = arr[1].as_u64().filter(|&v| v <= 255)?;
        let b = arr[2].as_u64().filter(|&v| v <= 255)?;
        if arr.len() == 3 {
            return Some(format!("rgb({r}, {g}, {b})"));
        }
        let a = arr[3].as_u64().filter(|&v| v <= 255)?;
        let alpha = (a as f64) / 255.0;
        return Some(format!("rgba({r}, {g}, {b}, {alpha:.3})"));
    }
    None
}

/// Serializes all non-empty extension action states for the chrome `extension_actions` event.
pub fn actions_json(actions: &HashMap<String, ActionState>) -> Value {
    let map: Map<String, Value> = actions
        .iter()
        .filter(|(_, state)| !state.is_empty())
        .map(|(id, state)| {
            (
                id.clone(),
                json!({
                    "badge": state.badge_text,
                    "color": state.badge_color,
                    "title": state.title,
                    "pages": state
                        .pages
                        .iter()
                        .map(|(url, page)| {
                            (
                                url.clone(),
                                json!({
                                    "badge": page.badge_text,
                                    "color": page.badge_color,
                                    "title": page.title,
                                }),
                            )
                        })
                        .collect::<Map<String, Value>>(),
                }),
            )
        })
        .collect();
    Value::Object(map)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_badge_set_for_a_tab_is_its_page_s_and_over_the_rest() {
        let mut state = ActionState::default();
        assert!(state.apply("setBadgeText", &json!({ "text": "1" }), None));
        assert!(state.apply(
            "setBadgeText",
            &json!({ "text": " 12 " }),
            Some("https://a.example/")
        ));
        assert!(state.apply(
            "setBadgeBackgroundColor",
            &json!({ "color": "#ff0000" }),
            Some("https://a.example/")
        ));
        assert_eq!(state.badge_text, "1");
        assert_eq!(state.pages.len(), 1);
        assert_eq!(state.pages[0].1.badge_text.as_deref(), Some("12"));
        assert_eq!(state.pages[0].1.badge_color.as_deref(), Some("#ff0000"));
        let sent = actions_json(&HashMap::from([("x".to_string(), state.clone())]));
        assert_eq!(sent["x"]["badge"], "1");
        assert_eq!(sent["x"]["pages"]["https://a.example/"]["badge"], "12");
        // Cleared for the tab (text null, color not a color): the page
        // keeps nothing of its own, and shows the rest again.
        assert!(state.apply(
            "setBadgeText",
            &json!({ "text": null }),
            Some("https://a.example/")
        ));
        assert!(state.apply(
            "setBadgeBackgroundColor",
            &json!({ "color": null }),
            Some("https://a.example/")
        ));
        assert!(state.pages.is_empty());
        assert!(!state.apply("setPopup", &json!({}), None));
    }

    #[test]
    fn values_are_kept_for_so_many_pages_the_latest_last() {
        let mut state = ActionState::default();
        for n in 0..PAGES_KEPT + 5 {
            state.apply(
                "setBadgeText",
                &json!({ "text": n.to_string() }),
                Some(&format!("https://p{n}.example/")),
            );
        }
        assert_eq!(state.pages.len(), PAGES_KEPT);
        assert_eq!(state.pages[0].0, "https://p5.example/");
        // Set again, a page is the latest.
        state.apply(
            "setBadgeText",
            &json!({ "text": "x" }),
            Some("https://p5.example/"),
        );
        assert_eq!(
            state.pages.last().map(|(url, _)| url.as_str()),
            Some("https://p5.example/")
        );
    }

    fn extension(id: &str, name: &str, enabled: bool, pinned: bool) -> Installed {
        Installed {
            id: id.repeat(32),
            name: name.into(),
            version: "1.0".into(),
            description: String::new(),
            enabled,
            pinned,
            sites: None,
            directory: "1.0-ab".into(),
            origin: "crx".into(),
            source: "chrome_web_store".into(),
            verified: true,
            manifest_version: 3,
            assessment: Value::Null,
            options_page: None,
            popup_page: Some("popup.html".into()),
            icon: Some("data:image/png;base64,AAAA".into()),
            installed_at: 0,
            updated_at: 0,
        }
    }

    fn running() -> EngineState {
        EngineState {
            supported: true,
            running: true,
            ..Default::default()
        }
    }

    #[test]
    fn the_toolbar_carries_extensions_turned_on_without_their_icons() {
        let mut off = extension("b", "Off", false, true);
        off.popup_page = None;
        let mut odd_icon = extension("c", "Remote icon", true, false);
        odd_icon.icon = Some("https://example.com/icon.png".into());
        odd_icon.options_page = Some("options.html".into());
        let installed = [extension("a", "Notes", true, true), off, odd_icon];
        let problems: HashMap<String, String> =
            [("c".repeat(32), "Unspecified error (0x80004005)".into())].into();

        let bar = toolbar(&installed, &problems, running(), false);
        assert_eq!(bar["shown"], true);
        let items = bar["items"].as_array().unwrap();
        // Turned off: not offered.
        assert_eq!(items.len(), 2);
        assert_eq!(items[0]["name"], "Notes");
        assert_eq!(items[0]["pinned"], true);
        assert_eq!(items[0]["problem"], false);
        assert_eq!(items[1]["options"], true);
        assert_eq!(items[1]["problem"], true);
        // The state is sent often: no icons in it.
        assert!(!bar.to_string().contains("data:"));

        // The icons go on their own, and only data: images.
        let icons = icons(&installed);
        assert_eq!(icons.as_object().unwrap().len(), 1);
        assert_eq!(icons["a".repeat(32)], "data:image/png;base64,AAAA");
    }

    #[test]
    fn only_enabled_pins_are_sent_and_only_on_change() {
        let mut bar = ToolbarPins::default();
        let mut items = vec![
            extension("a", "One", true, true),
            extension("b", "Two", true, false),
            extension("c", "Off", false, true),
        ];
        let problems = HashMap::new();
        let first = bar.update(1, &items, &problems, running(), false).unwrap();
        assert_eq!(first["pins"].as_array().unwrap().len(), 1);
        assert_eq!(first["pins"][0]["name"], "One");
        assert!(!first.to_string().contains("data:image"));
        for _ in 0..100 {
            assert!(bar.update(1, &items, &problems, running(), false).is_none());
        }
        let held = EngineState {
            held: true,
            ..running()
        };
        assert_eq!(
            bar.update(1, &items, &problems, held, false).unwrap()["held"],
            true
        );
        let old = items.clone();
        items[1].pinned = true;
        assert!(!icons_changed(&old, &items));
        assert_eq!(
            bar.update(2, &items, &problems, held, false).unwrap()["pins"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        items[0].icon = None;
        assert!(icons_changed(&old, &items));
        let hidden = bar.update(2, &items, &problems, held, true).unwrap();
        assert_eq!(hidden["shown"], false);
        assert_eq!(hidden["pins"], json!([]));
    }

    #[test]
    fn there_is_no_button_where_extensions_cannot_run() {
        let installed = [extension("a", "Notes", true, true)];
        let none = HashMap::new();
        // Private windows.
        assert_eq!(toolbar(&installed, &none, running(), true)["shown"], false);
        // An engine without extensions (the Linux dev shell).
        let unsupported = EngineState::default();
        assert_eq!(
            toolbar(&installed, &none, unsupported, false)["shown"],
            false
        );
        // Nothing installed.
        assert_eq!(toolbar(&[], &none, running(), false)["shown"], false);
        // Installed but all turned off: the button leads to them.
        let off = [extension("a", "Notes", false, true)];
        let bar = toolbar(&off, &none, running(), false);
        assert_eq!(bar["shown"], true);
        assert!(bar["items"].as_array().unwrap().is_empty());
    }

    #[test]
    fn the_menu_says_how_extensions_stand_and_lists_them() {
        let installed = [
            extension("a", "Notes", true, true),
            extension("b", "Off", false, true),
        ];
        let problems: HashMap<String, String> =
            [("a".repeat(32), "Class not registered".into())].into();
        let held = EngineState {
            held: true,
            ..running()
        };
        let menu = menu(
            &installed,
            &problems,
            held,
            false,
            page_kind("velocity://settings"),
        );
        assert_eq!(menu["state"]["held"], true);
        assert_eq!(menu["state"]["page"], "internal");
        assert_eq!(menu["installed"], 2);
        let items = menu["items"].as_array().unwrap();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0]["icon"], "data:image/png;base64,AAAA");
        assert_eq!(items[0]["problem"], "Class not registered");

        let one = item_menu(
            &installed,
            &problems,
            running(),
            false,
            "web",
            &"a".repeat(32),
        );
        assert_eq!(one["item"]["name"], "Notes");
        assert_eq!(one["state"]["page"], "web");
        // A turned-off or unknown extension has no menu of its own.
        let off = item_menu(
            &installed,
            &problems,
            running(),
            false,
            "web",
            &"b".repeat(32),
        );
        assert!(off["item"].is_null());
    }

    #[test]
    fn pages_are_told_apart() {
        assert_eq!(page_kind("https://example.com/"), "web");
        assert_eq!(page_kind("http://example.com/a"), "web");
        assert_eq!(page_kind("velocity://newtab"), "internal");
        assert_eq!(page_kind("about:blank"), "other");
        assert_eq!(page_kind("chrome-extension://abc/popup.html"), "other");
    }

    #[test]
    fn action_state_tracks_badges_colors_and_titles() {
        let mut state = ActionState::default();
        assert!(state.is_empty());

        state.set_badge_text(Some(" 1234567890 "));
        assert_eq!(state.badge_text, "12345678");
        assert!(!state.is_empty());

        state.set_badge_background_color(&json!("#ff00aa"));
        assert_eq!(state.badge_color.as_deref(), Some("#ff00aa"));
        state.set_badge_background_color(&json!([10, 20, 30]));
        assert_eq!(state.badge_color.as_deref(), Some("rgb(10, 20, 30)"));
        state.set_badge_background_color(&json!([10, 20, 30, 255]));
        assert_eq!(
            state.badge_color.as_deref(),
            Some("rgba(10, 20, 30, 1.000)")
        );
        // Invalid colors are rejected safely.
        state.set_badge_background_color(&json!("javascript:alert(1)"));
        assert_eq!(state.badge_color, None);
        state.set_badge_background_color(&json!([300, 0, 0]));
        assert_eq!(state.badge_color, None);

        state.set_title(Some("  Blocked 5 trackers  "));
        assert_eq!(state.title.as_deref(), Some("Blocked 5 trackers"));

        let mut map = HashMap::new();
        map.insert("a".repeat(32), state.clone());
        map.insert("b".repeat(32), ActionState::default());
        let json = actions_json(&map);
        let obj = json.as_object().unwrap();
        assert_eq!(obj.len(), 1);
        assert_eq!(obj[&"a".repeat(32)]["badge"], "12345678");
        assert_eq!(obj[&"a".repeat(32)]["title"], "Blocked 5 trackers");

        state.set_badge_text(None);
        state.set_title(Some("   "));
        assert!(state.is_empty());
    }
}
