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

/// The toolbar's part of the window state.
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

/// Where the browser runs extensions itself (Servo): each item of a
/// [`toolbar`] gets what its extension set for its button in the active
/// tab - its title, badge and colours, and whether it is on there.
/// `shown`: the button of an extension (`runtime::host::Host::button`).
pub fn with_buttons(
    toolbar: &mut Value,
    shown: &dyn Fn(&str) -> Option<crate::extensions::runtime::action::Shown>,
) {
    let Some(items) = toolbar.get_mut("items").and_then(Value::as_array_mut) else {
        return;
    };
    let color = |color: Option<[u8; 4]>| {
        color.map(|[r, g, b, a]| format!("rgba({r}, {g}, {b}, {:.3})", f64::from(a) / 255.0))
    };
    for item in items {
        let Some(id) = item.get("id").and_then(Value::as_str) else {
            continue;
        };
        let Some(button) = shown(id) else {
            continue;
        };
        let Some(fields) = item.as_object_mut() else {
            continue;
        };
        if !button.title.is_empty() {
            fields.insert("title".into(), Value::String(button.title));
        }
        fields.insert("badge".into(), Value::String(button.badge_text));
        fields.insert(
            "badge_background".into(),
            json!(color(button.badge_background)),
        );
        fields.insert("badge_color".into(), json!(color(button.badge_text_color)));
        fields.insert("enabled".into(), Value::Bool(button.enabled));
        fields.insert("popup".into(), Value::Bool(button.popup.is_some()));
    }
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

/// [`icons`], where the browser runs extensions itself (Servo): the
/// picture each extension set for its button in the active tab, where it
/// set one. `picture`: `runtime::host::Host::button_icon`.
pub fn icons_with_buttons(
    installed: &[Installed],
    picture: &dyn Fn(&str) -> Option<String>,
) -> Value {
    let mut icons = icons(installed);
    if let Some(map) = icons.as_object_mut() {
        for extension in offered(installed) {
            if let Some(image) =
                picture(&extension.id).filter(|image| image.starts_with("data:image/"))
            {
                map.insert(extension.id.clone(), Value::String(image));
            }
        }
    }
    icons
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

#[cfg(test)]
mod tests {
    use super::*;

    fn extension(id: &str, name: &str, enabled: bool, pinned: bool) -> Installed {
        Installed {
            id: id.repeat(32),
            name: name.into(),
            version: "1.0".into(),
            description: String::new(),
            enabled,
            pinned,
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
    fn where_the_browser_runs_extensions_the_button_shows_what_they_set() {
        use crate::extensions::runtime::action::ActionState;
        let installed = [
            extension("a", "Notes", true, true),
            extension("b", "Plain", true, true),
        ];
        let mut bar = toolbar(&installed, &HashMap::new(), running(), false);
        let document =
            serde_json::from_value(json!({"action": {"default_title": "Notes"}})).unwrap();
        let mut action = ActionState::of(&document).unwrap();
        action
            .call("setBadgeText", &[json!({"text": "12"})])
            .unwrap();
        action
            .call(
                "setBadgeBackgroundColor",
                &[json!({"color": [255, 0, 0, 255]})],
            )
            .unwrap();
        action.call("disable", &[json!(7)]).unwrap();
        let notes = "a".repeat(32);
        with_buttons(&mut bar, &|id| (id == notes).then(|| action.shown(Some(7))));
        let items = bar["items"].as_array().unwrap();
        assert_eq!(items[0]["title"], "Notes");
        assert_eq!(items[0]["badge"], "12");
        assert_eq!(items[0]["badge_background"], "rgba(255, 0, 0, 1.000)");
        assert_eq!(items[0]["badge_color"], Value::Null);
        assert_eq!(items[0]["enabled"], false);
        assert_eq!(items[0]["popup"], false);
        // An extension the runtime has no button for keeps what it had.
        assert_eq!(items[1].get("badge"), None);
        assert_eq!(items[1]["popup"], true);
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
}
