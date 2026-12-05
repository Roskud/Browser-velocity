//! An extension's toolbar button: `chrome.action` (Manifest V3), and
//! `browserAction` / `pageAction` (V2) - its title, icon, badge and popup,
//! for all tabs and for one tab, and what a click on it does.
//!
//! A value set for one tab is over the one for all tabs, until that tab goes
//! to another page or closes. The browser draws the button from
//! [`ActionState::shown`]; the extension's calls come in by name through
//! [`ActionState::call`].

use std::collections::HashMap;

use serde_json::{json, Map, Value};

use crate::extensions::manifest::inner_path;

/// Which of the manifest's buttons it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// `action` (V3).
    Action,
    /// `browser_action` (V2): on in every tab.
    Browser,
    /// `page_action` (V2): off until the extension shows it in a tab.
    Page,
}

/// An icon: a path in the extension per size in pixels, or pixels the
/// extension drew (`ImageData` as the page gives it, drawn by the browser).
#[derive(Debug, Clone, PartialEq)]
pub enum Icon {
    Paths(Vec<(u32, String)>),
    Pixels(Value),
}

impl Icon {
    /// The path best for `size` pixels: the smallest that is not smaller,
    /// or the largest there is.
    pub fn path_for(&self, size: u32) -> Option<&str> {
        let Icon::Paths(paths) = self else {
            return None;
        };
        paths
            .iter()
            .filter(|(each, _)| *each >= size)
            .min_by_key(|(each, _)| *each)
            .or_else(|| paths.iter().max_by_key(|(each, _)| *each))
            .map(|(_, path)| path.as_str())
    }
}

/// A colour as `[r, g, b, a]`, 0..=255.
pub type Color = [u8; 4];

#[derive(Debug, Clone, Default, PartialEq)]
struct Values {
    title: Option<String>,
    popup: Option<String>,
    icon: Option<Icon>,
    badge_text: Option<String>,
    badge_background: Option<Color>,
    badge_text_color: Option<Color>,
    enabled: Option<bool>,
}

impl Values {
    fn over(&self, under: &Values) -> Values {
        Values {
            title: self.title.clone().or_else(|| under.title.clone()),
            popup: self.popup.clone().or_else(|| under.popup.clone()),
            icon: self.icon.clone().or_else(|| under.icon.clone()),
            badge_text: self.badge_text.clone().or_else(|| under.badge_text.clone()),
            badge_background: self.badge_background.or(under.badge_background),
            badge_text_color: self.badge_text_color.or(under.badge_text_color),
            enabled: self.enabled.or(under.enabled),
        }
    }
}

/// What the browser draws for the button in one tab.
#[derive(Debug, Clone, PartialEq)]
pub struct Shown {
    pub title: String,
    /// The page the click opens over the button, a path in the extension.
    pub popup: Option<String>,
    pub icon: Option<Icon>,
    pub badge_text: String,
    /// None: the browser's own colour.
    pub badge_background: Option<Color>,
    pub badge_text_color: Option<Color>,
    pub enabled: bool,
}

/// What a click on the button does.
#[derive(Debug, Clone, PartialEq)]
pub enum Click {
    /// Open this page of the extension over the button.
    Popup(String),
    /// Tell the extension: `action.onClicked` with the tab.
    Clicked,
    /// The button is off in this tab.
    Nothing,
}

/// One extension's button.
#[derive(Debug, Clone, PartialEq)]
pub struct ActionState {
    pub kind: Kind,
    /// From the manifest.
    defaults: Values,
    /// Set by the extension for all tabs.
    all: Values,
    tabs: HashMap<u64, Values>,
}

/// An icon's path in the extension, read as an address in it is: `.` and `..`
/// are resolved, and `..` at the root stays at the root (a manifest in a
/// folder asking for `../icons/x.png` is asking for `/icons/x.png`).
fn icon_path(value: &Value) -> Option<String> {
    let text = value.as_str()?.trim();
    let mut parts: Vec<&str> = Vec::new();
    for part in text.trim_start_matches('/').split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            part => parts.push(part),
        }
    }
    inner_path(Some(&Value::String(parts.join("/"))))
}

fn icon_from(value: &Value) -> Option<Icon> {
    match value {
        Value::String(_) => Some(Icon::Paths(vec![(16, icon_path(value)?)])),
        Value::Object(sizes) => {
            let mut paths: Vec<(u32, String)> = sizes
                .iter()
                .filter_map(|(size, path)| Some((size.parse().ok()?, icon_path(path)?)))
                .collect();
            paths.sort();
            (!paths.is_empty()).then_some(Icon::Paths(paths))
        }
        _ => None,
    }
}

/// A page of the extension with its query and fragment kept
/// (`popup.html?mode=small`), if the path is one inside the extension.
fn page_path(value: Option<&Value>) -> Option<String> {
    let text = value?.as_str()?.trim();
    let path = inner_path(Some(&Value::String(text.to_string())))?;
    let rest = text.find(['?', '#']).map_or("", |at| &text[at..]);
    Some(path + rest)
}

/// A colour as an extension gives it: `[r, g, b, a]` or `#rgb`,
/// `#rrggbb`, `#rrggbbaa`.
pub fn color_from(value: &Value) -> Option<Color> {
    match value {
        Value::Array(parts) if parts.len() == 4 => {
            let mut color = [0u8; 4];
            for (slot, part) in color.iter_mut().zip(parts) {
                *slot = u8::try_from(part.as_u64()?).ok()?;
            }
            Some(color)
        }
        Value::String(text) => {
            let hex = text.trim().strip_prefix('#')?;
            if !hex.chars().all(|c| c.is_ascii_hexdigit()) {
                return None;
            }
            let digit = |i: usize| u8::from_str_radix(&hex[i..i + 1], 16).ok();
            let pair = |i: usize| u8::from_str_radix(&hex[i..i + 2], 16).ok();
            match hex.len() {
                3 => Some([digit(0)? * 17, digit(1)? * 17, digit(2)? * 17, 255]),
                6 => Some([pair(0)?, pair(2)?, pair(4)?, 255]),
                8 => Some([pair(0)?, pair(2)?, pair(4)?, pair(6)?]),
                _ => None,
            }
        }
        _ => None,
    }
}

/// The tab a call is about (`details.tabId`), if any.
fn tab_of(details: &Map<String, Value>) -> Result<Option<u64>, String> {
    match details.get("tabId") {
        None | Some(Value::Null) => Ok(None),
        Some(value) => value
            .as_u64()
            .map(Some)
            .ok_or_else(|| "tabId must be a tab's number".to_string()),
    }
}

impl ActionState {
    /// The button of a manifest (its JSON), if it has one.
    pub fn of(document: &Map<String, Value>) -> Option<ActionState> {
        let (kind, action) = [
            ("action", Kind::Action),
            ("browser_action", Kind::Browser),
            ("page_action", Kind::Page),
        ]
        .into_iter()
        .find_map(|(key, kind)| Some((kind, document.get(key)?.as_object()?)))?;
        let defaults = Values {
            title: action
                .get("default_title")
                .and_then(Value::as_str)
                .map(str::to_string),
            popup: page_path(action.get("default_popup")),
            icon: action
                .get("default_icon")
                .and_then(icon_from)
                .or_else(|| document.get("icons").and_then(icon_from)),
            enabled: Some(kind != Kind::Page),
            ..Values::default()
        };
        Some(ActionState {
            kind,
            defaults,
            all: Values::default(),
            tabs: HashMap::new(),
        })
    }

    /// What the button is in tab `tab` (None: no tab, the window's).
    pub fn shown(&self, tab: Option<u64>) -> Shown {
        let general = self.all.over(&self.defaults);
        let values = match tab.and_then(|tab| self.tabs.get(&tab)) {
            Some(own) => own.over(&general),
            None => general,
        };
        Shown {
            title: values.title.unwrap_or_default(),
            // "" is the popup turned off.
            popup: values.popup.filter(|popup| !popup.is_empty()),
            icon: values.icon,
            badge_text: values.badge_text.unwrap_or_default(),
            badge_background: values.badge_background,
            badge_text_color: values.badge_text_color,
            enabled: values.enabled.unwrap_or(true),
        }
    }

    /// The user clicked the button in tab `tab`.
    pub fn click(&self, tab: u64) -> Click {
        let shown = self.shown(Some(tab));
        match (shown.enabled, shown.popup) {
            (false, _) => Click::Nothing,
            (true, Some(popup)) => Click::Popup(popup),
            (true, None) => Click::Clicked,
        }
    }

    /// Tab `tab` went to another page (not within its own) or closed: what
    /// was set for it alone goes.
    pub fn tab_gone(&mut self, tab: u64) {
        self.tabs.remove(&tab);
    }

    fn values_mut(&mut self, tab: Option<u64>) -> &mut Values {
        match tab {
            Some(tab) => self.tabs.entry(tab).or_default(),
            None => &mut self.all,
        }
    }

    /// A call of the extension: `method` without its namespace (`setTitle`,
    /// `getBadgeText`...), `args` as the page sent them. The answer, or the
    /// error the page's call fails with.
    pub fn call(&mut self, method: &str, args: &[Value]) -> Result<Value, String> {
        let empty = Map::new();
        let first = args.first();
        let details = first.and_then(Value::as_object).unwrap_or(&empty);
        match method {
            // (tabId?) for these; pageAction.show/hide take the tab alone.
            "enable" | "disable" | "show" | "hide" | "isEnabled" => {
                let tab = match first {
                    None | Some(Value::Null) => None,
                    Some(Value::Number(_)) => first.and_then(Value::as_u64),
                    Some(_) => return Err("tabId must be a tab's number".into()),
                };
                if matches!(method, "show" | "hide") && tab.is_none() {
                    return Err("pageAction needs a tab".into());
                }
                if method == "isEnabled" {
                    return Ok(json!(self.shown(tab).enabled));
                }
                let on = matches!(method, "enable" | "show");
                self.values_mut(tab).enabled = Some(on);
                Ok(Value::Null)
            }
            "getTitle"
            | "getPopup"
            | "getBadgeText"
            | "getBadgeBackgroundColor"
            | "getBadgeTextColor" => {
                let shown = self.shown(tab_of(details)?);
                Ok(match method {
                    "getTitle" => json!(shown.title),
                    "getPopup" => json!(shown.popup.unwrap_or_default()),
                    "getBadgeText" => json!(shown.badge_text),
                    "getBadgeBackgroundColor" => json!(shown.badge_background.unwrap_or([0; 4])),
                    _ => json!(shown.badge_text_color.unwrap_or([0; 4])),
                })
            }
            "setTitle" | "setPopup" | "setBadgeText" => {
                let tab = tab_of(details)?;
                let key = match method {
                    "setTitle" => "title",
                    "setPopup" => "popup",
                    _ => "text",
                };
                // null (or no value) takes this level's back: the tab's, to
                // the one for all tabs; that one, to the manifest's.
                let value = match details.get(key) {
                    None | Some(Value::Null) => None,
                    Some(Value::String(text)) => Some(text.clone()),
                    Some(_) => return Err(format!("{key} must be a string")),
                };
                let popup = match (method, &value) {
                    // "" turns the popup off: clicks come to onClicked.
                    ("setPopup", Some(path)) if !path.is_empty() => Some(
                        page_path(Some(&Value::String(path.clone())))
                            .ok_or("popup must be a page of the extension")?,
                    ),
                    _ => value.clone(),
                };
                let values = self.values_mut(tab);
                match method {
                    "setTitle" => values.title = value,
                    "setPopup" => values.popup = popup,
                    _ => values.badge_text = value,
                }
                Ok(Value::Null)
            }
            "setBadgeBackgroundColor" | "setBadgeTextColor" => {
                let tab = tab_of(details)?;
                let color = match details.get("color") {
                    None | Some(Value::Null) => None,
                    Some(value) => Some(color_from(value).ok_or("color is not a colour")?),
                };
                let values = self.values_mut(tab);
                if method == "setBadgeBackgroundColor" {
                    values.badge_background = color;
                } else {
                    values.badge_text_color = color;
                }
                Ok(Value::Null)
            }
            "setIcon" => {
                let tab = tab_of(details)?;
                let icon = if let Some(pixels) = details.get("imageData").filter(|v| !v.is_null()) {
                    Icon::Pixels(pixels.clone())
                } else {
                    details
                        .get("path")
                        .and_then(icon_from)
                        .ok_or("path must be an image of the extension")?
                };
                self.values_mut(tab).icon = Some(icon);
                Ok(Value::Null)
            }
            _ => Err(format!("{method} is not supported")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn button(json: &str) -> ActionState {
        let document: Value = serde_json::from_str(json).unwrap();
        ActionState::of(document.as_object().unwrap()).unwrap()
    }

    const SKIP: &str = r#"{"manifest_version":3,"name":"S","version":"1",
        "icons":{"128":"icon128.png"},
        "action":{"default_title":"Skip","default_popup":"popup.html",
                  "default_icon":{"16":"i16.png","32":"i32.png"}}}"#;

    #[test]
    fn the_manifest_gives_the_button_and_a_click_opens_its_popup() {
        let action = button(SKIP);
        assert_eq!(action.kind, Kind::Action);
        let shown = action.shown(Some(1));
        assert_eq!(shown.title, "Skip");
        assert_eq!(shown.popup.as_deref(), Some("popup.html"));
        assert!(shown.enabled);
        assert_eq!(shown.icon.as_ref().unwrap().path_for(24), Some("i32.png"));
        assert_eq!(shown.icon.as_ref().unwrap().path_for(64), Some("i32.png"));
        assert_eq!(action.click(1), Click::Popup("popup.html".into()));

        let none: Value =
            serde_json::from_str(r#"{"manifest_version":3,"name":"x","version":"1"}"#).unwrap();
        assert!(ActionState::of(none.as_object().unwrap()).is_none());
    }

    #[test]
    fn a_tab_s_values_are_over_the_general_ones_until_it_goes() {
        let mut action = button(SKIP);
        action
            .call("setBadgeText", &[json!({"text": "3"})])
            .unwrap();
        action
            .call("setBadgeText", &[json!({"text": "7", "tabId": 5})])
            .unwrap();
        action
            .call("setTitle", &[json!({"title": "On", "tabId": 5})])
            .unwrap();
        assert_eq!(
            action.call("getBadgeText", &[json!({"tabId": 5})]),
            Ok(json!("7"))
        );
        assert_eq!(
            action.call("getBadgeText", &[json!({"tabId": 6})]),
            Ok(json!("3"))
        );
        assert_eq!(action.call("getBadgeText", &[json!({})]), Ok(json!("3")));
        assert_eq!(
            action.call("getTitle", &[json!({"tabId": 5})]),
            Ok(json!("On"))
        );
        // null takes the tab's own back.
        action
            .call("setBadgeText", &[json!({"text": null, "tabId": 5})])
            .unwrap();
        assert_eq!(
            action.call("getBadgeText", &[json!({"tabId": 5})]),
            Ok(json!("3"))
        );
        action.tab_gone(5);
        assert_eq!(
            action.call("getTitle", &[json!({"tabId": 5})]),
            Ok(json!("Skip"))
        );
        // null for all tabs gives the manifest's back.
        action
            .call("setTitle", &[json!({"title": "Other"})])
            .unwrap();
        action.call("setTitle", &[json!({"title": null})]).unwrap();
        assert_eq!(action.shown(None).title, "Skip");
    }

    #[test]
    fn popup_off_sends_clicks_to_the_extension_and_disable_stops_them() {
        let mut action = button(SKIP);
        action
            .call("setPopup", &[json!({"popup": "", "tabId": 2})])
            .unwrap();
        assert_eq!(action.click(2), Click::Clicked);
        assert_eq!(action.click(3), Click::Popup("popup.html".into()));
        action.call("setPopup", &[json!({"popup": ""})]).unwrap();
        assert_eq!(action.click(3), Click::Clicked);
        action
            .call("setPopup", &[json!({"popup": "/other.html?x=1"})])
            .unwrap();
        assert_eq!(
            action.call("getPopup", &[json!({})]),
            Ok(json!("other.html?x=1"))
        );
        assert!(action
            .call("setPopup", &[json!({"popup": "https://example.com/"})])
            .is_err());
        assert!(action
            .call("setPopup", &[json!({"popup": "../outside.html"})])
            .is_err());

        action.call("disable", &[json!(4)]).unwrap();
        assert_eq!(action.click(4), Click::Nothing);
        assert_eq!(action.call("isEnabled", &[json!(4)]), Ok(json!(false)));
        assert_eq!(action.call("isEnabled", &[]), Ok(json!(true)));
        action.call("disable", &[]).unwrap();
        action.call("enable", &[json!(4)]).unwrap();
        assert!(action.shown(Some(4)).enabled);
        assert!(!action.shown(Some(9)).enabled);
    }

    #[test]
    fn a_page_action_is_off_until_shown_in_a_tab() {
        let mut action = button(
            r#"{"manifest_version":2,"name":"P","version":"1",
                "page_action":{"default_icon":"p.png"}}"#,
        );
        assert_eq!(action.kind, Kind::Page);
        assert_eq!(action.click(1), Click::Nothing);
        assert!(action.call("show", &[]).is_err());
        action.call("show", &[json!(1)]).unwrap();
        assert_eq!(action.click(1), Click::Clicked);
        action.call("hide", &[json!(1)]).unwrap();
        assert_eq!(action.click(1), Click::Nothing);
    }

    #[test]
    fn colours_and_icons_are_checked() {
        assert_eq!(color_from(&json!("#f00")), Some([255, 0, 0, 255]));
        assert_eq!(color_from(&json!("#1a2b3c")), Some([0x1a, 0x2b, 0x3c, 255]));
        assert_eq!(
            color_from(&json!("#1a2b3c80")),
            Some([0x1a, 0x2b, 0x3c, 0x80])
        );
        assert_eq!(color_from(&json!([1, 2, 3, 4])), Some([1, 2, 3, 4]));
        assert_eq!(color_from(&json!([1, 2, 300, 4])), None);
        assert_eq!(color_from(&json!("red; x")), None);

        let mut action = button(SKIP);
        action
            .call(
                "setBadgeBackgroundColor",
                &[json!({"color": "#00ff00", "tabId": 1})],
            )
            .unwrap();
        assert_eq!(
            action.call("getBadgeBackgroundColor", &[json!({"tabId": 1})]),
            Ok(json!([0, 255, 0, 255]))
        );
        assert_eq!(action.shown(Some(2)).badge_background, None);
        assert!(action
            .call("setBadgeTextColor", &[json!({"color": "blue"})])
            .is_err());

        action
            .call(
                "setIcon",
                &[json!({"path": {"19": "on19.png", "38": "on38.png"}, "tabId": 1})],
            )
            .unwrap();
        assert_eq!(
            action.shown(Some(1)).icon.unwrap().path_for(32),
            Some("on38.png")
        );
        action
            .call("setIcon", &[json!({"imageData": {"16": {"width": 16}}})])
            .unwrap();
        assert!(matches!(action.shown(None).icon, Some(Icon::Pixels(_))));
        assert!(action
            .call("setIcon", &[json!({"path": "C:/Windows/x.png"})])
            .is_err());
        assert!(action.call("openPopup", &[]).is_err());
    }

    #[test]
    fn an_icon_path_is_an_address_in_the_extension() {
        let path = |text: &str| icon_path(&json!(text));
        assert_eq!(path("icons/a.png").as_deref(), Some("icons/a.png"));
        assert_eq!(path("../icons/a.png").as_deref(), Some("icons/a.png"));
        assert_eq!(path("/a/../../b.png").as_deref(), Some("b.png"));
        assert_eq!(path("./x/./y.png").as_deref(), Some("x/y.png"));
        assert_eq!(path(".."), None);
    }
}
