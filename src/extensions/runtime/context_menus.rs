//! `chrome.contextMenus`: the entries an extension adds to the page menu
//! (the menu of a right click on a page). The runtime keeps each
//! extension's entries, says which of them a click on a page's link,
//! image, selection or the page itself shows, and words the click the
//! extension hears (`contextMenus.onClicked`).
//!
//! The entries live as long as the browser runs, as an extension's
//! background is told `onInstalled` and makes them again. A menu shows an
//! extension's entries under its name; an entry with a parent is shown as
//! `parent › entry`, and a parent with entries of its own only through
//! them. Separators, icons and the contexts `frame`, `video`, `audio` and
//! `launcher` are not offered (the engine does not tell what a click was on
//! beyond link, image, selection, editable text and page).

use std::collections::BTreeMap;

use serde_json::{json, Map, Value};

use super::patterns::MatchPattern;

/// The most entries an extension may have.
const MOST_ITEMS: usize = 200;

/// What the page menu was opened on, as far as the engine tells.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Target {
    pub page_url: String,
    pub link_url: Option<String>,
    pub source_url: Option<String>,
    pub is_image: bool,
    pub selection: Option<String>,
    /// The click was on a text the user can type in.
    pub is_editable: bool,
}

impl Target {
    fn is_plain_page(&self) -> bool {
        self.link_url.is_none() && !self.is_image && self.selection.is_none() && !self.is_editable
    }

    /// Does an entry for `context` apply here?
    fn is(&self, context: &str) -> bool {
        match context {
            "all" => true,
            "page" => self.is_plain_page(),
            "selection" => self.selection.is_some(),
            "link" => self.link_url.is_some(),
            "editable" => self.is_editable,
            "image" => self.is_image && self.source_url.is_some(),
            _ => false,
        }
    }
}

/// One entry as the extension gave it.
#[derive(Debug, Clone, PartialEq)]
pub struct Item {
    pub id: String,
    pub title: String,
    pub contexts: Vec<String>,
    pub parent: Option<String>,
    /// "normal", "checkbox", "radio" or "separator".
    pub kind: String,
    pub visible: bool,
    pub enabled: bool,
    pub checked: bool,
    document_patterns: Vec<String>,
    target_patterns: Vec<String>,
}

/// One entry of a menu to show: what it says and what choosing it is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Shown {
    pub id: String,
    pub label: String,
    pub enabled: bool,
    pub checked: Option<bool>,
}

/// An extension's entries.
#[derive(Debug, Clone, Default)]
pub struct Menus {
    items: Vec<Item>,
}

/// The id an extension gives, as text (a number is its decimal).
fn id_of(value: &Value) -> Option<String> {
    match value {
        Value::String(text) if !text.is_empty() => Some(text.clone()),
        Value::Number(number) => Some(number.to_string()),
        _ => None,
    }
}

fn texts(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|list| {
            list.iter()
                .filter_map(Value::as_str)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

const CONTEXTS: [&str; 13] = [
    "all",
    "page",
    "frame",
    "selection",
    "link",
    "editable",
    "image",
    "video",
    "audio",
    "launcher",
    "browser_action",
    "page_action",
    "action",
];

const KINDS: [&str; 4] = ["normal", "checkbox", "radio", "separator"];

impl Menus {
    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    /// `contextMenus.create`: the entry `properties` describes.
    pub fn create(&mut self, properties: &Value) -> Result<(), String> {
        if self.items.len() >= MOST_ITEMS {
            return Err(format!(
                "An extension may have {MOST_ITEMS} menu items at most."
            ));
        }
        let id = properties
            .get("id")
            .and_then(id_of)
            .ok_or("The id of a menu item is needed.")?;
        if self.items.iter().any(|item| item.id == id) {
            return Err(format!("Cannot create item with duplicate id {id}"));
        }
        let item = Self::read(&id, properties, None)?;
        if let Some(parent) = &item.parent {
            if !self.items.iter().any(|each| &each.id == parent) {
                return Err(format!("Cannot find menu item with id {parent}"));
            }
        }
        self.items.push(item);
        Ok(())
    }

    fn read(id: &str, properties: &Value, now: Option<&Item>) -> Result<Item, String> {
        let kind = match properties.get("type").and_then(Value::as_str) {
            Some(kind) if KINDS.contains(&kind) => kind.to_string(),
            Some(_) => return Err("Invalid value for argument 1. Property 'type': Value must be one of: [normal, checkbox, radio, separator].".into()),
            None => now.map_or("normal".to_string(), |item| item.kind.clone()),
        };
        let title = match properties.get("title") {
            Some(Value::String(title)) => title.clone(),
            Some(_) => return Err("The title must be text.".into()),
            None => now.map_or(String::new(), |item| item.title.clone()),
        };
        if title.is_empty() && kind != "separator" && now.is_none() {
            return Err("All menu items except for separators must have a title.".into());
        }
        let contexts = match properties.get("contexts") {
            Some(list) => {
                let list = texts(Some(list));
                if let Some(bad) = list.iter().find(|name| !CONTEXTS.contains(&name.as_str())) {
                    return Err(format!("Invalid value for argument 1. Property 'contexts': Value must be one of: {bad:?} is not a context."));
                }
                list
            }
            None => now.map_or(vec!["page".to_string()], |item| item.contexts.clone()),
        };
        let parent = match properties.get("parentId") {
            Some(parent) => Some(id_of(parent).ok_or("The parentId must be an id.")?),
            None => now.and_then(|item| item.parent.clone()),
        };
        if parent.as_deref() == Some(id) {
            return Err("A menu item cannot be its own parent.".into());
        }
        let flag = |name: &str, fallback: bool| {
            properties
                .get(name)
                .and_then(Value::as_bool)
                .unwrap_or_else(|| {
                    now.map_or(fallback, |item| match name {
                        "visible" => item.visible,
                        "enabled" => item.enabled,
                        _ => item.checked,
                    })
                })
        };
        let patterns = |name: &str, kept: Vec<String>| match properties.get(name) {
            Some(list) => texts(Some(list)),
            None => kept,
        };
        let document_patterns = patterns(
            "documentUrlPatterns",
            now.map(|item| item.document_patterns.clone())
                .unwrap_or_default(),
        );
        let target_patterns = patterns(
            "targetUrlPatterns",
            now.map(|item| item.target_patterns.clone())
                .unwrap_or_default(),
        );
        if document_patterns
            .iter()
            .chain(&target_patterns)
            .any(|pattern| MatchPattern::parse(pattern).is_none())
        {
            return Err("Invalid url pattern.".into());
        }
        Ok(Item {
            id: id.to_string(),
            title,
            contexts,
            parent,
            kind,
            visible: flag("visible", true),
            enabled: flag("enabled", true),
            checked: flag("checked", false),
            document_patterns,
            target_patterns,
        })
    }

    /// `contextMenus.update`.
    pub fn update(&mut self, id: &Value, properties: &Value) -> Result<(), String> {
        let id = id_of(id).ok_or("The id of a menu item is needed.")?;
        let at = self
            .items
            .iter()
            .position(|item| item.id == id)
            .ok_or_else(|| format!("Cannot find menu item with id {id}"))?;
        let item = Self::read(&id, properties, Some(&self.items[at]))?;
        if let Some(parent) = &item.parent {
            if !self.items.iter().any(|each| &each.id == parent) {
                return Err(format!("Cannot find menu item with id {parent}"));
            }
        }
        self.items[at] = item;
        Ok(())
    }

    /// `contextMenus.remove`: the entry and its children.
    pub fn remove(&mut self, id: &Value) -> Result<(), String> {
        let id = id_of(id).ok_or("The id of a menu item is needed.")?;
        if !self.items.iter().any(|item| item.id == id) {
            return Err(format!("Cannot find menu item with id {id}"));
        }
        let mut gone = vec![id];
        loop {
            let more: Vec<String> = self
                .items
                .iter()
                .filter(|item| {
                    item.parent
                        .as_ref()
                        .is_some_and(|parent| gone.contains(parent))
                        && !gone.contains(&item.id)
                })
                .map(|item| item.id.clone())
                .collect();
            if more.is_empty() {
                break;
            }
            gone.extend(more);
        }
        self.items.retain(|item| !gone.contains(&item.id));
        Ok(())
    }

    pub fn remove_all(&mut self) {
        self.items.clear();
    }

    /// Is `item` shown for `target`?
    fn applies(item: &Item, target: &Target) -> bool {
        if !item.visible || item.kind == "separator" {
            return false;
        }
        if !item.contexts.iter().any(|context| target.is(context)) {
            return false;
        }
        let matches = |patterns: &[String], address: &str| {
            let Ok(address) = url::Url::parse(address) else {
                return false;
            };
            patterns
                .iter()
                .filter_map(|pattern| MatchPattern::parse(pattern))
                .any(|pattern| pattern.matches(&address))
        };
        if !item.document_patterns.is_empty() && !matches(&item.document_patterns, &target.page_url)
        {
            return false;
        }
        if !item.target_patterns.is_empty() {
            let what = target
                .link_url
                .as_deref()
                .or(target.source_url.as_deref())
                .unwrap_or("");
            if !matches(&item.target_patterns, what) {
                return false;
            }
        }
        true
    }

    /// The entries the menu for `target` shows, in order, worded as
    /// they are shown. `%s` in a title is the selection.
    pub fn shown(&self, target: &Target) -> Vec<Shown> {
        let by_id: BTreeMap<&str, &Item> = self
            .items
            .iter()
            .map(|item| (item.id.as_str(), item))
            .collect();
        let selection: String = target
            .selection
            .as_deref()
            .unwrap_or("")
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let selection: String = selection.chars().take(40).collect();
        let has_children = |id: &str| {
            self.items
                .iter()
                .any(|child| child.parent.as_deref() == Some(id) && Self::applies(child, target))
        };
        let mut out = Vec::new();
        for item in &self.items {
            if !Self::applies(item, target) || has_children(&item.id) {
                continue;
            }
            // Its parents' titles lead the label; a parent that is not
            // shown hides what is under it.
            let mut label = item.title.replace("%s", &selection);
            let mut parent = item.parent.as_deref();
            let mut hidden = false;
            let mut depth = 0;
            while let Some(id) = parent {
                let Some(above) = by_id.get(id) else {
                    hidden = true;
                    break;
                };
                if !above.visible {
                    hidden = true;
                    break;
                }
                label = format!("{} › {label}", above.title.replace("%s", &selection));
                parent = above.parent.as_deref();
                depth += 1;
                if depth > 8 {
                    hidden = true;
                    break;
                }
            }
            if hidden {
                continue;
            }
            out.push(Shown {
                id: item.id.clone(),
                label,
                enabled: item.enabled,
                checked: matches!(item.kind.as_str(), "checkbox" | "radio").then_some(item.checked),
            });
        }
        out
    }

    /// The user chose entry `id`: a checkbox flips, a radio is chosen (and
    /// its group's others are not); returns what `onClicked` is told, or
    /// None if there is no such entry.
    pub fn clicked(&mut self, id: &str, target: &Target) -> Option<Value> {
        let at = self.items.iter().position(|item| item.id == id)?;
        let (kind, was) = (self.items[at].kind.clone(), self.items[at].checked);
        let parent = self.items[at].parent.clone();
        match kind.as_str() {
            "checkbox" => self.items[at].checked = !was,
            "radio" => {
                for item in self
                    .items
                    .iter_mut()
                    .filter(|item| item.kind == "radio" && item.parent == parent)
                {
                    item.checked = false;
                }
                self.items[at].checked = true;
            }
            _ => {}
        }
        let mut info = Map::new();
        info.insert("menuItemId".into(), id_value(id));
        if let Some(parent) = &parent {
            info.insert("parentMenuItemId".into(), id_value(parent));
        }
        info.insert("pageUrl".into(), json!(target.page_url));
        if let Some(link) = &target.link_url {
            info.insert("linkUrl".into(), json!(link));
        }
        if let Some(source) = target.source_url.as_ref().filter(|_| target.is_image) {
            info.insert("srcUrl".into(), json!(source));
            info.insert("mediaType".into(), json!("image"));
        }
        if let Some(selection) = &target.selection {
            info.insert("selectionText".into(), json!(selection));
        }
        info.insert("editable".into(), json!(target.is_editable));
        info.insert("frameId".into(), json!(0));
        if matches!(kind.as_str(), "checkbox" | "radio") {
            info.insert("wasChecked".into(), json!(was));
            info.insert("checked".into(), json!(self.items[at].checked));
        }
        Some(Value::Object(info))
    }
}

/// An id back as the extension gave it: a number if it was one.
fn id_value(id: &str) -> Value {
    match id.parse::<i64>() {
        Ok(number) if number.to_string() == id => json!(number),
        _ => json!(id),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn target() -> Target {
        Target {
            page_url: "https://news.example/a".into(),
            ..Target::default()
        }
    }

    #[test]
    fn entries_are_made_changed_and_removed_with_their_children() {
        let mut menus = Menus::default();
        menus
            .create(&json!({"id": "root", "title": "Tools", "contexts": ["all"]}))
            .unwrap();
        menus
            .create(&json!({"id": 2, "title": "Sub", "parentId": "root", "contexts": ["all"]}))
            .unwrap();
        assert!(menus
            .create(&json!({"id": "root", "title": "Again"}))
            .is_err());
        assert!(menus.create(&json!({"id": "x", "title": ""})).is_err());
        assert!(menus
            .create(&json!({"id": "y", "title": "Y", "parentId": "none"}))
            .is_err());
        assert!(menus
            .create(&json!({"id": "z", "title": "Z", "contexts": ["nowhere"]}))
            .is_err());
        // A parent with entries of its own shows through them.
        let shown = menus.shown(&target());
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].label, "Tools › Sub");
        menus
            .update(&json!("root"), &json!({"title": "Kit"}))
            .unwrap();
        assert_eq!(menus.shown(&target())[0].label, "Kit › Sub");
        menus.remove(&json!("root")).unwrap();
        assert!(menus.is_empty());
        assert!(menus.remove(&json!("root")).is_err());
    }

    #[test]
    fn contexts_and_patterns_decide_what_a_click_shows() {
        let mut menus = Menus::default();
        menus.create(&json!({"id": "p", "title": "Page"})).unwrap();
        menus
            .create(&json!({"id": "s", "title": "Look up %s", "contexts": ["selection"]}))
            .unwrap();
        menus
            .create(&json!({"id": "l", "title": "Link", "contexts": ["link"],
                            "targetUrlPatterns": ["https://*.example/*"]}))
            .unwrap();
        menus
            .create(&json!({"id": "i", "title": "Image", "contexts": ["image"],
                            "documentUrlPatterns": ["https://other.example/*"]}))
            .unwrap();
        let ids = |target: &Target| -> Vec<String> {
            menus
                .shown(target)
                .into_iter()
                .map(|shown| shown.id)
                .collect()
        };
        assert_eq!(ids(&target()), ["p"]);
        let selected = Target {
            selection: Some("  two   words ".into()),
            ..target()
        };
        // The page is not what was clicked once there is a selection.
        assert_eq!(ids(&selected), ["s"]);
        assert_eq!(menus.shown(&selected)[0].label, "Look up two words");
        // A text field is not the page either: the entry for it shows there.
        menus
            .create(&json!({"id": "e", "title": "Fill", "contexts": ["editable"]}))
            .unwrap();
        let ids = |target: &Target| -> Vec<String> {
            menus
                .shown(target)
                .into_iter()
                .map(|shown| shown.id)
                .collect()
        };
        let field = Target {
            is_editable: true,
            ..target()
        };
        assert_eq!(ids(&field), ["e"]);
        assert_eq!(ids(&target()), ["p"]);
        assert_eq!(
            menus.clone().clicked("e", &field).unwrap()["editable"],
            true
        );
        let link = Target {
            link_url: Some("https://a.example/x".into()),
            ..target()
        };
        assert_eq!(ids(&link), ["l"]);
        let elsewhere = Target {
            link_url: Some("https://a.other/x".into()),
            ..target()
        };
        assert!(ids(&elsewhere).is_empty());
        // The image entry is for another document.
        let image = Target {
            source_url: Some("https://a.example/i.png".into()),
            is_image: true,
            ..target()
        };
        assert!(ids(&image).is_empty());
    }

    #[test]
    fn a_click_is_worded_and_flips_a_checkbox() {
        let mut menus = Menus::default();
        menus
            .create(&json!({"id": "c", "title": "On", "type": "checkbox", "contexts": ["link"]}))
            .unwrap();
        let link = Target {
            link_url: Some("https://a.example/x".into()),
            ..target()
        };
        let first = menus.clicked("c", &link).unwrap();
        assert_eq!(first["menuItemId"], "c");
        assert_eq!(first["linkUrl"], "https://a.example/x");
        assert_eq!(first["wasChecked"], false);
        assert_eq!(first["checked"], true);
        assert_eq!(menus.shown(&link)[0].checked, Some(true));
        assert_eq!(menus.clicked("c", &link).unwrap()["checked"], false);
        assert!(menus.clicked("none", &link).is_none());
        // A number given as an id comes back a number.
        menus
            .create(&json!({"id": 7, "title": "N", "contexts": ["link"]}))
            .unwrap();
        assert_eq!(menus.clicked("7", &link).unwrap()["menuItemId"], 7);
    }
}
