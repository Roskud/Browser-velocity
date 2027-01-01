//! Stable engine commands. Adapters only decode platform flags and
//! execute the selected ID. Page actions remain in context_menu.
use crate::webview::events::ContextMenuItem;

#[derive(Default, Clone, Copy)]
pub struct MenuFacts<'a> {
    pub source_url: &'a str,
    pub selected: bool,
    pub link: bool,
    pub image: bool,
    pub back: bool,
    pub forward: bool,
    pub editable: bool,
    pub undo: bool,
    pub redo: bool,
    pub cut: bool,
    pub copy: bool,
    pub paste: bool,
    pub delete: bool,
    pub select_all: bool,
    pub edit_richly: bool,
}

pub fn items(target: MenuFacts<'_>) -> Vec<ContextMenuItem> {
    let item = |id: i32, name: &str, label: &str, enabled: bool| ContextMenuItem {
        id,
        name: name.into(),
        label: label.into(),
        kind: "command".into(),
        enabled,
        checked: false,
        shortcut: String::new(),
    };
    let mut items = Vec::with_capacity(if target.editable { 10 } else { 5 });
    if target.editable {
        for (id, name, key, flag, shortcut) in [
            (MENU_UNDO, "undo", "page_menu.undo", target.undo, "Ctrl+Z"),
            (MENU_REDO, "redo", "page_menu.redo", target.redo, "Ctrl+Y"),
            (MENU_CUT, "cut", "page_menu.cut", target.cut, "Ctrl+X"),
            (MENU_COPY, "copy", "page_menu.copy", target.copy, "Ctrl+C"),
            (
                MENU_PASTE,
                "paste",
                "page_menu.paste",
                target.paste,
                "Ctrl+V",
            ),
            (
                MENU_PASTE_PLAIN,
                "pasteAndMatchStyle",
                "page_menu.paste_plain",
                target.paste,
                "Ctrl+Shift+V",
            ),
            (
                MENU_DELETE,
                "delete",
                "page_menu.delete",
                target.delete,
                "Del",
            ),
            (
                MENU_SELECT_ALL,
                "selectAll",
                "page_menu.select_all",
                target.select_all,
                "Ctrl+A",
            ),
        ] {
            if id == MENU_PASTE_PLAIN && !target.edit_richly {
                continue;
            }
            let mut row = item(id, name, key, flag);
            row.shortcut = shortcut.into();
            items.push(row);
        }
    } else if target.selected {
        items.push(item(MENU_COPY, "copy", "page_menu.copy", true));
    }
    if target.link {
        items.push(item(
            MENU_COPY_LINK,
            "copyLinkLocation",
            "page_menu.copy_link_address",
            true,
        ));
    }
    if target.image {
        items.push(item(
            MENU_COPY_IMAGE_LINK,
            "copyImageLocation",
            "page_menu.copy_image_address",
            true,
        ));
    }
    if !target.image && crate::browser::context_menu::is_web_url(target.source_url) {
        items.push(item(
            MENU_COPY_IMAGE_LINK,
            "copyMediaLocation",
            "page_menu.copy_media_address",
            true,
        ));
    }
    if items.is_empty() {
        items.push(item(MENU_BACK, "back", "page_menu.back", target.back));
        items.push(item(
            MENU_FORWARD,
            "forward",
            "page_menu.forward",
            target.forward,
        ));
        items.push(item(MENU_RELOAD, "reload", "page_menu.reload", true));
        items.push(item(MENU_PRINT, "print", "page_menu.print", true));
    }
    items.push(item(
        MENU_INSPECT,
        "inspectElement",
        "page_menu.inspect",
        true,
    ));
    items
}

pub(crate) const MENU_BACK: i32 = 1;
pub(crate) const MENU_FORWARD: i32 = 2;
pub(crate) const MENU_RELOAD: i32 = 3;
pub(crate) const MENU_PRINT: i32 = 4;
pub(crate) const MENU_CUT: i32 = 10;
pub(crate) const MENU_COPY: i32 = 11;
pub(crate) const MENU_PASTE: i32 = 12;
pub(crate) const MENU_SELECT_ALL: i32 = 13;
pub(crate) const MENU_UNDO: i32 = 14;
pub(crate) const MENU_REDO: i32 = 15;
pub(crate) const MENU_DELETE: i32 = 16;
pub(crate) const MENU_PASTE_PLAIN: i32 = 17;
pub(crate) const MENU_COPY_LINK: i32 = 20;
pub(crate) const MENU_COPY_IMAGE_LINK: i32 = 21;
pub(crate) const MENU_INSPECT: i32 = 30;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edit_actions_reflect_each_capability_and_rich_paste() {
        let mut facts = MenuFacts {
            editable: true,
            copy: true,
            paste: true,
            ..Default::default()
        };
        let plain = items(facts);
        assert!(plain.iter().any(|r| r.id == MENU_COPY && r.enabled));
        assert!(plain.iter().any(|r| r.id == MENU_CUT && !r.enabled));
        assert!(!plain.iter().any(|r| r.id == MENU_PASTE_PLAIN));
        facts.edit_richly = true;
        assert!(items(facts)
            .iter()
            .any(|r| r.id == MENU_PASTE_PLAIN && r.enabled));
    }

    #[test]
    fn a_link_and_image_get_copy_actions_without_page_navigation() {
        let rows = items(MenuFacts {
            link: true,
            image: true,
            source_url: "https://example.com/a.png",
            ..Default::default()
        });
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["copyLinkLocation", "copyImageLocation", "inspectElement"]
        );
        let blank = items(MenuFacts {
            back: true,
            source_url: "data:,test",
            ..Default::default()
        });
        assert_eq!(
            blank.iter().map(|r| r.id).collect::<Vec<_>>(),
            [
                MENU_BACK,
                MENU_FORWARD,
                MENU_RELOAD,
                MENU_PRINT,
                MENU_INSPECT
            ]
        );
        assert!(blank[0].enabled && !blank[1].enabled);
    }
}
