//! The browser's own entries in a page's context menu.
//!
//! The web engine shows its menu (copy, save, print, inspect...). What it
//! cannot know about is added here: tabs, private windows, proxies and the
//! configured search engine. Which entries are offered is decided in this
//! module so that it can be tested without an engine; the engine integration
//! only turns the result into menu items.
//!
//! Everything in [`ContextTarget`] comes from the page that was clicked and
//! is untrusted: addresses are offered only if they are plain web addresses
//! of a sane length, and text is cut before it is shown or searched for.

/// What the user chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextAction {
    /// Open the address in a new tab next to the current one.
    OpenInNewTab(String),
    /// Open the address in the current tab.
    OpenLink(String),
    /// Open the address in a new normal window.
    OpenInNewWindow(String),
    /// Open the address in a new private window.
    OpenInPrivateWindow(String),
    /// Open the address in a new tab bound to this proxy.
    OpenThroughProxy { url: String, proxy: i64 },
    /// Copy plain text (such as a link's visible label) via the popup UI.
    CopyText(String),
    /// Search the web for this text with the configured engine.
    Search(String),
    /// A screenshot of the page as it is shown (Ctrl+Shift+S).
    CapturePage,
    /// An entry an extension added (`chrome.contextMenus`).
    Extension(Box<ExtensionChoice>),
}

/// An extension's entry and what the menu was opened on, for the click it
/// hears.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionChoice {
    pub extension: String,
    pub item: String,
    pub target: crate::extensions::runtime::context_menus::Target,
}

/// An extension's entries for one menu (`MenuConfig::extensions`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExtensionMenu {
    pub extension: String,
    /// Its name, which heads its entries.
    pub name: String,
    pub target: crate::extensions::runtime::context_menus::Target,
    pub entries: Vec<crate::extensions::runtime::context_menus::Shown>,
}

/// What was right-clicked, as the engine reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextTarget {
    pub link_url: Option<String>,
    /// Visible label of the clicked link, when present.
    pub link_text: Option<String>,
    /// Address of the image (or other media) under the pointer.
    pub source_url: Option<String>,
    pub is_image: bool,
    pub selection: Option<String>,
    /// The menu is a page's list to choose from (a `<select>`, for an
    /// engine that has the browser show it): its entries are all there is.
    pub choice_list: bool,
    /// The click was on a text the user can type in.
    pub is_editable: bool,
}

/// What the menu depends on besides the target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuConfig {
    /// Name of the configured search engine.
    pub search_engine: String,
    /// Proxies a link can be opened through: (id, name).
    pub proxies: Vec<(i64, String)>,
    /// Whether "open link in private window" is offered. Not from a tab
    /// that is bound to a proxy: a private window takes the profile's
    /// default route, so the link would leave the proxy the tab is tied to
    /// - quietly, by a click on something that sounds *more* private.
    pub private_window: bool,
    /// Whether "open link in new window" is offered. Not from a tab bound
    /// to a proxy either, for the same reason: a new window starts on the
    /// default route. (From a private window it opens a private one.)
    pub new_window: bool,
    /// Whether the page is a web page (not one of the browser's own):
    /// only then is its screenshot offered.
    pub web_page: bool,
    /// What extensions add for this menu.
    pub extensions: Vec<ExtensionMenu>,
}

/// One entry to add to the menu. An entry with children is a submenu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    /// An `ui/i18n/*.js` key, resolved where the menu is shown - this
    /// module has no document language of its own to translate into (see
    /// `LabelParams`).
    pub label: String,
    /// `{name}` placeholders `label`'s translation still needs filled in.
    pub label_params: Option<LabelParams>,
    pub action: Option<ContextAction>,
    pub children: Vec<MenuEntry>,
}

/// `{engine}`/`{text}` for the one translated label that needs them (see
/// ui/js/lib/i18n.js's own `t(key, params)`, which this feeds).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct LabelParams {
    pub engine: String,
    pub text: String,
}

/// Longest address a menu entry will act on.
pub const MAX_URL_LEN: usize = 8192;
/// Most proxies listed in the submenu.
pub const MAX_PROXIES: usize = 12;
/// Longest selection handed to the search engine.
pub const MAX_QUERY_CHARS: usize = 1000;
const LABEL_EXCERPT_CHARS: usize = 32;
const PROXY_NAME_CHARS: usize = 40;

/// Is this an address the menu may offer to open: an ordinary web address
/// (never one of the browser's own documents, whose address a page can put
/// in a link like any other), without control characters, not absurdly long?
pub fn is_web_url(url: &str) -> bool {
    url.len() <= MAX_URL_LEN
        && !url.chars().any(char::is_control)
        && crate::navigation::is_web_url(url)
}

fn excerpt(text: &str, max_chars: usize) -> String {
    let mut out: String = text.chars().take(max_chars).collect();
    if text.chars().count() > max_chars {
        out.push('…');
    }
    out
}

/// Collapses whitespace (a selection can span lines) and trims.
fn single_line(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// `ui/i18n/*.js` keys for the menu's own entries (as opposed to the
/// engine's, which arrive already translated - see `MenuEntry::label`).
mod label_key {
    pub const NEW_TAB: &str = "page_menu.new_tab";
    pub const OPEN_LINK: &str = "page_menu.open_link";
    pub const NEW_WINDOW: &str = "page_menu.new_window";
    pub const PRIVATE_WINDOW: &str = "page_menu.private_window";
    pub const THROUGH_PROXY: &str = "page_menu.through_proxy";
    pub const COPY_LINK_TEXT: &str = "page_menu.copy_link_text";
    pub const IMAGE_NEW_TAB: &str = "page_menu.image_new_tab";
    pub const SEARCH: &str = "page_menu.search";
    pub const CAPTURE_PAGE: &str = "page_menu.capture_page";
}

fn entry(label: impl Into<String>, action: ContextAction) -> MenuEntry {
    MenuEntry {
        label: label.into(),
        label_params: None,
        action: Some(action),
        children: Vec::new(),
    }
}

/// The entries to put at the top of the engine's menu for this target, in
/// order. Empty when the browser has nothing to add.
pub fn entries(target: &ContextTarget, config: &MenuConfig) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    if let Some(url) = target.link_url.as_deref().filter(|url| is_web_url(url)) {
        // In the order people know from other browsers' menus (and asked
        // for): here, in a new tab, in a new window, in a private one.
        out.push(entry(
            label_key::OPEN_LINK,
            ContextAction::OpenLink(url.into()),
        ));
        out.push(entry(
            label_key::NEW_TAB,
            ContextAction::OpenInNewTab(url.into()),
        ));
        if config.new_window {
            out.push(entry(
                label_key::NEW_WINDOW,
                ContextAction::OpenInNewWindow(url.into()),
            ));
        }
        if config.private_window {
            out.push(entry(
                label_key::PRIVATE_WINDOW,
                ContextAction::OpenInPrivateWindow(url.into()),
            ));
        }
        let proxies: Vec<MenuEntry> = config
            .proxies
            .iter()
            .take(MAX_PROXIES)
            .map(|(id, name)| {
                entry(
                    excerpt(&single_line(name), PROXY_NAME_CHARS),
                    ContextAction::OpenThroughProxy {
                        url: url.into(),
                        proxy: *id,
                    },
                )
            })
            .collect();
        if !proxies.is_empty() {
            out.push(MenuEntry {
                label: label_key::THROUGH_PROXY.into(),
                label_params: None,
                action: None,
                children: proxies,
            });
        }
        if let Some(link_text) = target.link_text.as_deref() {
            let clean = single_line(link_text);
            if !clean.is_empty() {
                out.push(entry(
                    label_key::COPY_LINK_TEXT,
                    ContextAction::CopyText(clean.chars().take(MAX_QUERY_CHARS).collect()),
                ));
            }
        }
    }
    if target.is_image {
        // A linked image offers its link above; the image itself as well.
        if let Some(url) = target.source_url.as_deref().filter(|url| is_web_url(url)) {
            out.push(entry(
                label_key::IMAGE_NEW_TAB,
                ContextAction::OpenInNewTab(url.into()),
            ));
        }
    }
    if let Some(selection) = target.selection.as_deref() {
        let query = single_line(selection);
        if !query.is_empty() {
            let query: String = query.chars().take(MAX_QUERY_CHARS).collect();
            let mut search = entry(label_key::SEARCH, ContextAction::Search(query.clone()));
            search.label_params = Some(LabelParams {
                engine: single_line(&config.search_engine),
                text: excerpt(&query, LABEL_EXCERPT_CHARS),
            });
            out.push(search);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The whole menu: the browser's entries and the engine's
// ---------------------------------------------------------------------------

use crate::webview::events::ContextMenuItem;

/// One row of the page menu as the browser's popup shows it.
#[derive(serde::Serialize, Clone, Debug, PartialEq)]
pub struct MenuRow {
    /// "item", "separator" or "title".
    pub kind: &'static str,
    /// An `ui/i18n/*.js` key for one of the browser's own rows (see
    /// `MenuEntry::label`), or already-translated text straight from the
    /// engine for one of its own.
    pub label: String,
    /// `{name}` placeholders `label`'s translation still needs filled in -
    /// never present on one of the engine's own rows.
    pub label_params: Option<LabelParams>,
    pub icon: &'static str,
    /// Keyboard shortcut shown next to the label.
    pub hint: String,
    pub enabled: bool,
    /// Present for entries that are switched on and off.
    pub checked: Option<bool>,
    /// The engine command this row selects, or...
    pub id: Option<i32>,
    /// ...the index of one of the browser's own actions.
    pub custom: Option<usize>,
    /// Text to place onto the clipboard when chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_text: Option<String>,
}

impl MenuRow {
    fn separator() -> MenuRow {
        MenuRow {
            kind: "separator",
            label: String::new(),
            label_params: None,
            icon: "",
            hint: String::new(),
            enabled: false,
            checked: None,
            id: None,
            custom: None,
            copy_text: None,
        }
    }

    fn title(label: String) -> MenuRow {
        MenuRow {
            kind: "title",
            label,
            ..MenuRow::separator()
        }
    }
}

/// The menu to show and the actions its `custom` rows stand for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageMenu {
    pub rows: Vec<MenuRow>,
    pub actions: Vec<ContextAction>,
}

/// Engine entries that are not shown: the browser has its own way of
/// opening a link elsewhere, and the rest are features of another product
/// (sharing, screenshots, QR codes) that would lead outside this browser.
const HIDDEN_ENGINE_ITEMS: &[&str] = &[
    "openLinkInNewWindow",
    "share",
    "webCapture",
    "createQrCode",
    "emoji",
    "other",
];

/// The engine's "Copy link address" (by its stable name).
const COPY_LINK_ENGINE_ITEM: &str = "copyLinkLocation";

/// Should an entry of the engine's menu (by its stable name) be shown?
pub fn keep_engine_item(name: &str) -> bool {
    !HIDDEN_ENGINE_ITEMS.contains(&name)
}

/// Icon (from the UI's icon set) for an engine entry.
pub fn engine_item_icon(name: &str) -> &'static str {
    match name {
        "back" => "back",
        "forward" => "forward",
        "reload" => "reload",
        "saveAs" | "saveLinkAs" | "saveImageAs" | "saveMediaAs" => "download",
        "print" => "printer",
        "copy" | "cut" | "paste" | "pasteAndMatchStyle" | "copyImage" | "copyVideoFrame" => "copy",
        "copyLinkLocation" | "copyImageLocation" | "copyMediaLocation" => "link",
        "inspectElement" => "code",
        // No icon: the column stays empty, as in other browsers' menus (a
        // check mark would read as a checked item).
        _ => "",
    }
}

/// Removes the keyboard-mnemonic marker from a native menu label
/// ("&Back" -> "Back", "Save && close" -> "Save & close").
pub fn strip_mnemonic(label: &str) -> String {
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                out.push('&');
            }
            continue;
        }
        out.push(c);
    }
    // Some locales put the mnemonic in parentheses at the end: "戻る(B)".
    out.trim().to_string()
}

fn action_icon(action: &ContextAction) -> &'static str {
    match action {
        ContextAction::OpenInNewTab(_) => "tab",
        ContextAction::OpenLink(_) => "external",
        ContextAction::OpenInNewWindow(_) => "window",
        ContextAction::OpenInPrivateWindow(_) => "private",
        ContextAction::OpenThroughProxy { .. } => "proxy",
        ContextAction::CopyText(_) => "copy",
        ContextAction::Search(_) => "search",
        ContextAction::CapturePage => "monitor",
        ContextAction::Extension(_) => "",
    }
}

/// Builds the page menu: the browser's entries for this target first, then
/// what the engine offers (without the entries the browser replaces).
pub fn build(target: &ContextTarget, config: &MenuConfig, engine: &[ContextMenuItem]) -> PageMenu {
    let mut menu = PageMenu::default();
    // A page's list to choose from: its choices, nothing of the browser's.
    let no_target = ContextTarget::default();
    let (target, config) = if target.choice_list {
        (&no_target, &MenuConfig::default())
    } else {
        (target, config)
    };
    let add_action = |menu: &mut PageMenu,
                      label: String,
                      label_params: Option<LabelParams>,
                      action: ContextAction| {
        let copy_text = match &action {
            ContextAction::CopyText(text) => Some(text.clone()),
            _ => None,
        };
        menu.rows.push(MenuRow {
            kind: "item",
            label,
            label_params,
            icon: action_icon(&action),
            hint: String::new(),
            enabled: true,
            checked: None,
            id: None,
            custom: Some(menu.actions.len()),
            copy_text,
        });
        menu.actions.push(action);
    };
    // "Copy link text" goes right under the engine's own "Copy link
    // address", where it is looked for; without that entry, with the
    // browser's other entries.
    let (copy_texts, own_entries): (Vec<MenuEntry>, Vec<MenuEntry>) = entries(target, config)
        .into_iter()
        .partition(|entry| matches!(entry.action, Some(ContextAction::CopyText(_))));
    let mut copy_texts = Some(copy_texts);
    let engine_copies_links = engine.iter().any(|item| {
        item.name == COPY_LINK_ENGINE_ITEM && item.kind == "command" && keep_engine_item(&item.name)
    });
    for entry in own_entries {
        match entry.action {
            Some(action) => add_action(&mut menu, entry.label, entry.label_params, action),
            None => {
                // A group: its title, then its entries.
                menu.rows.push(MenuRow::title(entry.label));
                for child in entry.children {
                    if let Some(action) = child.action {
                        add_action(&mut menu, child.label, child.label_params, action);
                    }
                }
            }
        }
    }
    if !engine_copies_links {
        for entry in copy_texts.take().unwrap_or_default() {
            if let Some(action) = entry.action {
                add_action(&mut menu, entry.label, entry.label_params, action);
            }
        }
    }
    let own = menu.rows.len();
    let mut pending_separator = own > 0;
    for item in engine {
        match item.kind.as_str() {
            "separator" => pending_separator = !menu.rows.is_empty(),
            "command" | "check" | "radio" if keep_engine_item(&item.name) => {
                if pending_separator && !menu.rows.is_empty() {
                    menu.rows.push(MenuRow::separator());
                }
                pending_separator = false;
                menu.rows.push(MenuRow {
                    kind: "item",
                    label: strip_mnemonic(&item.label),
                    label_params: None,
                    icon: engine_item_icon(&item.name),
                    hint: item.shortcut.clone(),
                    enabled: item.enabled,
                    checked: (item.kind != "command").then_some(item.checked),
                    id: Some(item.id),
                    custom: None,
                    copy_text: None,
                });
                if item.name == COPY_LINK_ENGINE_ITEM {
                    for entry in copy_texts.take().unwrap_or_default() {
                        if let Some(action) = entry.action {
                            add_action(&mut menu, entry.label, entry.label_params, action);
                        }
                    }
                }
            }
            // Submenus and hidden entries are left out.
            _ => {}
        }
    }
    // What extensions add: each under its name.
    if !target.choice_list {
        for group in &config.extensions {
            if group.entries.is_empty() {
                continue;
            }
            if !menu.rows.is_empty() {
                menu.rows.push(MenuRow::separator());
            }
            menu.rows.push(MenuRow::title(excerpt(
                &single_line(&group.name),
                PROXY_NAME_CHARS,
            )));
            for shown in &group.entries {
                add_action(
                    &mut menu,
                    excerpt(&single_line(&shown.label), 60),
                    None,
                    ContextAction::Extension(Box::new(ExtensionChoice {
                        extension: group.extension.clone(),
                        item: shown.id.clone(),
                        target: group.target.clone(),
                    })),
                );
                if let Some(row) = menu.rows.last_mut() {
                    row.enabled = shown.enabled;
                    row.checked = shown.checked;
                }
            }
        }
    }
    // The page itself (not a link, an image or a selection): its
    // screenshot, last, as other browsers have it.
    let on_page = target.link_url.is_none()
        && !target.is_image
        && target.selection.is_none()
        && !target.choice_list;
    if on_page && config.web_page {
        if !menu.rows.is_empty() {
            menu.rows.push(MenuRow::separator());
        }
        add_action(
            &mut menu,
            label_key::CAPTURE_PAGE.into(),
            None,
            ContextAction::CapturePage,
        );
        if let Some(row) = menu.rows.last_mut() {
            row.hint = "Ctrl+Shift+S".into();
        }
    }
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_list_to_choose_from_shows_its_choices_only() {
        let choice = |id: i32, label: &str, checked: bool| ContextMenuItem {
            id,
            name: "selectOption".into(),
            label: label.into(),
            kind: "radio".into(),
            enabled: true,
            checked,
            shortcut: String::new(),
        };
        let target = ContextTarget {
            choice_list: true,
            ..ContextTarget::default()
        };
        let config = MenuConfig {
            web_page: true,
            ..MenuConfig::default()
        };
        let menu = build(
            &target,
            &config,
            &[choice(0, "Apple", false), choice(1, "Banana", true)],
        );
        let labels: Vec<&str> = menu.rows.iter().map(|row| row.label.as_str()).collect();
        assert_eq!(labels, ["Apple", "Banana"]);
        assert_eq!(menu.rows[1].checked, Some(true));
        assert!(menu.actions.is_empty());
    }

    fn engine_item(name: &str, label: &str, id: i32, kind: &str) -> ContextMenuItem {
        ContextMenuItem {
            id,
            name: name.into(),
            label: label.into(),
            kind: kind.into(),
            enabled: true,
            checked: false,
            shortcut: String::new(),
        }
    }

    #[test]
    fn the_menu_puts_the_browsers_entries_before_the_engines() {
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        let engine = [
            engine_item(
                "openLinkInNewWindow",
                "Open link in new &window",
                1,
                "command",
            ),
            engine_item("", "", 0, "separator"),
            engine_item("saveLinkAs", "Save lin&k as", 2, "command"),
            engine_item("copyLinkLocation", "C&opy link", 3, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("share", "Share", 4, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("inspectElement", "I&nspect", 5, "command"),
        ];
        let menu = build(&target, &config(), &engine);
        let shape: Vec<String> = menu
            .rows
            .iter()
            .map(|row| match row.kind {
                "separator" => "---".to_string(),
                "title" => format!("[{}]", row.label),
                _ => row.label.clone(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                label_key::OPEN_LINK.to_string(),
                label_key::NEW_TAB.to_string(),
                label_key::NEW_WINDOW.to_string(),
                label_key::PRIVATE_WINDOW.to_string(),
                format!("[{}]", label_key::THROUGH_PROXY),
                "Frankfurt 1".to_string(),
                "Amsterdam".to_string(),
                "---".to_string(),
                "Save link as".to_string(),
                "Copy link".to_string(),
                "---".to_string(),
                "Inspect".to_string(),
            ]
        );
        // The browser's rows refer to actions, the engine's to command ids.
        assert_eq!(menu.actions.len(), 6);
        assert_eq!(menu.rows[0].custom, Some(0));
        assert_eq!(menu.rows[6].custom, Some(5));
        assert_eq!(
            menu.actions[5],
            ContextAction::OpenThroughProxy {
                url: "https://example.com/".into(),
                proxy: 8
            }
        );
        let save = menu
            .rows
            .iter()
            .find(|r| r.label == "Save link as")
            .unwrap();
        assert_eq!(
            (save.id, save.custom, save.icon),
            (Some(2), None, "download")
        );
    }

    #[test]
    fn a_plain_page_shows_the_engines_menu_without_stray_separators() {
        let engine = [
            engine_item("", "", 0, "separator"),
            engine_item("back", "&Back", 10, "command"),
            engine_item("reload", "&Refresh", 11, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("", "", 0, "separator"),
            engine_item("webCapture", "Screenshot", 12, "command"),
            engine_item("spellcheck", "Check spelling", 13, "check"),
            engine_item("moreTools", "More", 14, "submenu"),
            engine_item("", "", 0, "separator"),
        ];
        let menu = build(&ContextTarget::default(), &config(), &engine);
        let kinds: Vec<&str> = menu.rows.iter().map(|row| row.kind).collect();
        assert_eq!(kinds, ["item", "item", "separator", "item"]);
        assert!(menu.actions.is_empty());
        assert_eq!(menu.rows[0].label, "Back");
        assert_eq!(menu.rows[0].icon, "back");
        // A toggle reports its state; a command has none.
        assert_eq!(menu.rows[3].checked, Some(false));
        assert_eq!(menu.rows[0].checked, None);
        // An entry without an icon of its own gets none: no bullet, and no
        // check mark that would read as a checked item.
        assert_eq!(menu.rows[3].icon, "");
        assert_eq!(engine_item_icon("selectAll"), "");
    }

    #[test]
    fn mnemonic_markers_are_removed_from_labels() {
        assert_eq!(strip_mnemonic("&Back"), "Back");
        assert_eq!(strip_mnemonic("Save lin&k as"), "Save link as");
        assert_eq!(strip_mnemonic("Cut && paste"), "Cut & paste");
        assert_eq!(strip_mnemonic("Назад"), "Назад");
        assert_eq!(strip_mnemonic(""), "");
    }

    fn config() -> MenuConfig {
        MenuConfig {
            search_engine: "DuckDuckGo".into(),
            proxies: vec![(7, "Frankfurt 1".into()), (8, "Amsterdam".into())],
            private_window: true,
            new_window: true,
            web_page: false,
            extensions: Vec::new(),
        }
    }

    #[test]
    fn an_extension_s_entries_are_listed_under_its_name_and_choose_its_click() {
        use crate::extensions::runtime::context_menus::{Shown, Target};
        let target = Target {
            page_url: "https://news.example/a".into(),
            selection: Some("words".into()),
            ..Target::default()
        };
        let web = MenuConfig {
            web_page: true,
            extensions: vec![ExtensionMenu {
                extension: "abc".into(),
                name: "Dark Tool".into(),
                target: target.clone(),
                entries: vec![
                    Shown {
                        id: "go".into(),
                        label: "Look up words".into(),
                        enabled: true,
                        checked: None,
                    },
                    Shown {
                        id: "on".into(),
                        label: "Switch".into(),
                        enabled: false,
                        checked: Some(true),
                    },
                ],
            }],
            ..config()
        };
        let selected = ContextTarget {
            selection: Some("words".into()),
            ..ContextTarget::default()
        };
        let menu = build(&selected, &web, &[]);
        let labels: Vec<&str> = menu.rows.iter().map(|row| row.label.as_str()).collect();
        let at = labels
            .iter()
            .position(|label| *label == "Dark Tool")
            .unwrap();
        assert_eq!(menu.rows[at].kind, "title");
        assert_eq!(&labels[at + 1..at + 3], ["Look up words", "Switch"]);
        assert!(!menu.rows[at + 2].enabled);
        assert_eq!(menu.rows[at + 2].checked, Some(true));
        let index = menu.rows[at + 1].custom.unwrap();
        assert_eq!(
            menu.actions[index],
            ContextAction::Extension(Box::new(ExtensionChoice {
                extension: "abc".into(),
                item: "go".into(),
                target,
            }))
        );
        // A page's list to choose from has nothing of theirs.
        let choice = ContextTarget {
            choice_list: true,
            ..ContextTarget::default()
        };
        assert!(build(&choice, &web, &[]).rows.is_empty());
    }

    #[test]
    fn a_web_page_offers_its_screenshot_last_and_only_the_page_itself() {
        let page = ContextTarget::default();
        let web = MenuConfig {
            web_page: true,
            ..config()
        };
        let menu = build(&page, &web, &[]);
        assert_eq!(
            menu.rows.last().map(|row| row.label.as_str()),
            Some(label_key::CAPTURE_PAGE)
        );
        assert_eq!(menu.actions.last(), Some(&ContextAction::CapturePage));
        // Not over a link, nor on one of the browser's own pages.
        let link = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        assert!(!build(&link, &web, &[])
            .actions
            .contains(&ContextAction::CapturePage));
        assert!(!build(&page, &config(), &[])
            .actions
            .contains(&ContextAction::CapturePage));
    }

    #[test]
    fn a_tab_bound_to_a_proxy_does_not_offer_a_private_window() {
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        let ordinary = entries(&target, &config());
        assert!(ordinary
            .iter()
            .any(|entry| matches!(entry.action, Some(ContextAction::OpenInPrivateWindow(_)))));
        // A private window uses the default route; the link would leave the
        // proxy this tab is tied to.
        // A new window too: it starts on the default route as well.
        let bound = entries(
            &target,
            &MenuConfig {
                private_window: false,
                new_window: false,
                ..config()
            },
        );
        assert!(!bound.iter().any(|entry| matches!(
            entry.action,
            Some(ContextAction::OpenInPrivateWindow(_) | ContextAction::OpenInNewWindow(_))
        )));
        // Everything else stays: here, in a new tab (of the same context),
        // through a proxy.
        assert_eq!(bound.len(), ordinary.len() - 2);
        assert!(matches!(bound[0].action, Some(ContextAction::OpenLink(_))));
        assert!(matches!(
            bound[1].action,
            Some(ContextAction::OpenInNewTab(_))
        ));
    }

    #[test]
    fn the_link_text_is_copied_from_beside_the_link_address() {
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            link_text: Some("Example".into()),
            ..ContextTarget::default()
        };
        let engine = [
            engine_item("saveLinkAs", "Save link as", 2, "command"),
            engine_item("copyLinkLocation", "Copy link address", 3, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("inspectElement", "Inspect", 5, "command"),
        ];
        let mut config = config();
        config.proxies.clear();
        let labels: Vec<String> = build(&target, &config, &engine)
            .rows
            .iter()
            .map(|row| row.label.clone())
            .collect();
        let address = labels
            .iter()
            .position(|l| l == "Copy link address")
            .unwrap();
        assert_eq!(labels[address + 1], label_key::COPY_LINK_TEXT);
        let menu = build(&target, &config, &engine);
        let row = &menu.rows[address + 1];
        assert_eq!(row.copy_text.as_deref(), Some("Example"));
        assert_eq!(
            menu.actions[row.custom.unwrap()],
            ContextAction::CopyText("Example".into())
        );
        // An engine without "copy link address": with the browser's own.
        let alone = build(&target, &config, &engine[3..]);
        let labels: Vec<&str> = alone.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                label_key::OPEN_LINK,
                label_key::NEW_TAB,
                label_key::NEW_WINDOW,
                label_key::PRIVATE_WINDOW,
                label_key::COPY_LINK_TEXT,
                // (a separator has no label)
                "",
                "Inspect",
            ]
        );
    }

    fn labels_of(entries: &[MenuEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.label.as_str()).collect()
    }

    #[test]
    fn nothing_is_added_to_a_plain_page_menu() {
        assert!(entries(&ContextTarget::default(), &config()).is_empty());
    }

    #[test]
    fn a_link_can_be_opened_in_a_tab_a_private_window_or_through_a_proxy() {
        let target = ContextTarget {
            link_url: Some("https://example.com/a?b=1".into()),
            link_text: Some("  Click   here  ".into()),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config());
        assert_eq!(
            labels_of(&menu),
            [
                label_key::OPEN_LINK,
                label_key::NEW_TAB,
                label_key::NEW_WINDOW,
                label_key::PRIVATE_WINDOW,
                label_key::THROUGH_PROXY,
                label_key::COPY_LINK_TEXT,
            ]
        );
        assert_eq!(
            menu[0].action,
            Some(ContextAction::OpenLink("https://example.com/a?b=1".into()))
        );
        assert_eq!(
            menu[1].action,
            Some(ContextAction::OpenInNewTab(
                "https://example.com/a?b=1".into()
            ))
        );
        assert_eq!(
            menu[2].action,
            Some(ContextAction::OpenInNewWindow(
                "https://example.com/a?b=1".into()
            ))
        );
        assert_eq!(
            menu[3].action,
            Some(ContextAction::OpenInPrivateWindow(
                "https://example.com/a?b=1".into()
            ))
        );
        // The submenu itself does nothing; its entries name the proxies.
        assert_eq!(menu[4].action, None);
        assert_eq!(labels_of(&menu[4].children), ["Frankfurt 1", "Amsterdam"]);
        assert_eq!(
            menu[4].children[1].action,
            Some(ContextAction::OpenThroughProxy {
                url: "https://example.com/a?b=1".into(),
                proxy: 8
            })
        );
        assert_eq!(
            menu[5].action,
            Some(ContextAction::CopyText("Click here".into()))
        );
    }

    #[test]
    fn without_proxies_there_is_no_proxy_submenu() {
        let target = ContextTarget {
            link_url: Some("http://example.com/".into()),
            ..ContextTarget::default()
        };
        let mut config = config();
        config.proxies.clear();
        assert_eq!(entries(&target, &config).len(), 4);
    }

    #[test]
    fn only_web_addresses_are_offered() {
        for url in [
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "data:text/html,<script>1</script>",
            "velocity://settings",
            "https://velocity-internal.localhost\u{0}/",
            // A page can put the address of one of the browser's own
            // documents into a link; "open in a new tab" must not load it.
            "https://velocity-internal.localhost/pages/error.html?url=data:x",
            "https://velocity-internal.localhost./pages/settings.html",
            "https://user@velocity-internal.localhost/pages/settings.html",
            "https://velocity-ui.localhost/chrome.html",
            "velocity-internal://localhost/pages/settings.html",
            "about:blank",
            "mailto:someone@example.com",
            "ms-settings:privacy",
            "https://",
            "not a url",
            "",
        ] {
            let target = ContextTarget {
                link_url: Some(url.into()),
                source_url: Some(url.into()),
                is_image: true,
                ..ContextTarget::default()
            };
            assert!(entries(&target, &config()).is_empty(), "{url:?}");
            assert!(!is_web_url(url), "{url:?}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        assert!(!is_web_url(&long));
        assert!(is_web_url("https://пример.рф/страница"));
    }

    #[test]
    fn an_image_offers_itself_and_a_linked_image_also_its_link() {
        let image = ContextTarget {
            source_url: Some("https://cdn.example/pic.png".into()),
            is_image: true,
            ..ContextTarget::default()
        };
        let menu = entries(&image, &config());
        assert_eq!(labels_of(&menu), [label_key::IMAGE_NEW_TAB]);
        assert_eq!(
            menu[0].action,
            Some(ContextAction::OpenInNewTab(
                "https://cdn.example/pic.png".into()
            ))
        );
        let linked = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..image.clone()
        };
        assert_eq!(entries(&linked, &config()).len(), 6);
        // A media address that is not an image is left to the engine's menu.
        let video = ContextTarget {
            is_image: false,
            ..image
        };
        assert!(entries(&video, &config()).is_empty());
    }

    #[test]
    fn a_selection_is_searched_with_the_configured_engine() {
        let target = ContextTarget {
            selection: Some("  rust   borrow\nchecker ".into()),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config());
        assert_eq!(labels_of(&menu), [label_key::SEARCH]);
        assert_eq!(
            menu[0].label_params,
            Some(LabelParams {
                engine: "DuckDuckGo".into(),
                text: "rust borrow checker".into(),
            })
        );
        assert_eq!(
            menu[0].action,
            Some(ContextAction::Search("rust borrow checker".into()))
        );
        // Blank selections add nothing.
        let blank = ContextTarget {
            selection: Some(" \n\t ".into()),
            ..ContextTarget::default()
        };
        assert!(entries(&blank, &config()).is_empty());
    }

    #[test]
    fn long_text_is_cut_in_the_label_and_bounded_in_the_query() {
        let target = ContextTarget {
            selection: Some("слово ".repeat(600)),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config());
        let params = menu[0].label_params.as_ref().unwrap();
        assert!(params.text.ends_with('…'), "{}", params.text);
        assert!(params.text.chars().count() <= LABEL_EXCERPT_CHARS + 1);
        let Some(ContextAction::Search(query)) = &menu[0].action else {
            panic!("a search entry");
        };
        assert_eq!(query.chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn the_proxy_list_is_bounded_and_names_are_single_line() {
        let mut config = config();
        config.proxies = (1..=30)
            .map(|id| (id, format!("proxy\n{id} {}", "x".repeat(80))))
            .collect();
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config);
        let proxies = &menu
            .iter()
            .find(|e| e.label == label_key::THROUGH_PROXY)
            .unwrap()
            .children;
        assert_eq!(proxies.len(), MAX_PROXIES);
        assert!(proxies
            .iter()
            .all(|p| !p.label.contains('\n') && p.label.chars().count() <= PROXY_NAME_CHARS + 1));
    }

    #[test]
    fn entries_carry_an_i18n_key_not_literal_text() {
        // Must match the keys added to ui/i18n/en.js and ui/i18n/ru.js
        // exactly - this module has no document language of its own to
        // translate into (see MenuEntry::label); the document that shows
        // the menu resolves these the same way it does any other text.
        assert_eq!(label_key::NEW_TAB, "page_menu.new_tab");
        assert_eq!(label_key::OPEN_LINK, "page_menu.open_link");
        assert_eq!(label_key::NEW_WINDOW, "page_menu.new_window");
        assert_eq!(label_key::PRIVATE_WINDOW, "page_menu.private_window");
        assert_eq!(label_key::THROUGH_PROXY, "page_menu.through_proxy");
        assert_eq!(label_key::COPY_LINK_TEXT, "page_menu.copy_link_text");
        assert_eq!(label_key::IMAGE_NEW_TAB, "page_menu.image_new_tab");
        assert_eq!(label_key::SEARCH, "page_menu.search");

        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        // Only the search entry (not built from this target) ever needs
        // placeholders filled in.
        assert!(entries(&target, &config())
            .iter()
            .all(|e| e.label_params.is_none()));
    }
}
