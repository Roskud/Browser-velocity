//! Link Peek and Smart Selection: what the page script of every web page
//! reports (`page_tools.js`), and where the browser shows what follows.
//!
//! As with the password helper (`passwords::assist`), web pages cannot talk
//! to the browser; the one way in is this module's messages, read here with
//! strict limits. A page that sends one of its own can at most have one of
//! its own links previewed - and only while the user really holds the key
//! (`BrowserWindow::on_page_tool` asks the system) - or the bar of actions
//! shown over its own text. Nothing a message says is acted on beyond that:
//! what the bar then does, the user does in the browser's own popup.

use crate::browser::layout::Rect;
use crate::settings::Settings;

/// The largest message accepted, in bytes.
pub const MAX_MESSAGE_BYTES: usize = 16 * 1024;
/// The most text of a selection kept.
pub const MAX_SELECTION_CHARS: usize = 2000;
/// The longest address previewed.
pub const MAX_URL_BYTES: usize = 4096;
/// The popup kind of the selection bar, and of the preview's header.
pub const SELECTION_POPUP: &str = "selection";
pub const PEEK_POPUP: &str = "peek";
/// The height of the preview's header (the popup above its page).
pub const PEEK_HEADER: f64 = 44.0;

const MESSAGE_KEY: &str = "velocity_tools";

/// What the page script reports.
#[derive(Clone, Debug, PartialEq)]
pub enum PageTool {
    /// A link was held under the pointer with the preview key.
    Peek { url: String },
    /// Text was selected: the text, and where it is in the page's viewport
    /// (CSS pixels: x, y, width, height).
    Select { text: String, rect: [f64; 4] },
    /// The selection is gone, or the page scrolled.
    Unselect,
}

/// The page script, with the settings that concern it. `None` when both
/// tools are off: no script at all then.
pub fn page_script(settings: &Settings) -> Option<String> {
    if !settings.link_peek && !settings.smart_selection {
        return None;
    }
    let peek_key = match settings.link_peek_key {
        crate::settings::PeekKey::Shift => "\"shift\"",
        crate::settings::PeekKey::Alt => "\"alt\"",
    };
    Some(
        SCRIPT
            .replace("__PEEK__", bool_js(settings.link_peek))
            .replace("__PEEK_KEY__", peek_key)
            .replace("__SELECT__", bool_js(settings.smart_selection)),
    )
}

const SCRIPT: &str = include_str!("page_tools.js");

fn bool_js(value: bool) -> &'static str {
    if value {
        "true"
    } else {
        "false"
    }
}

/// Is `body` one of the page script's messages? Anything else stays dropped.
pub fn is_tool_message(body: &str) -> bool {
    body.len() <= MAX_MESSAGE_BYTES && body.starts_with("{\"velocity_tools\":")
}

/// Reads a message of the page script; `None` for anything out of shape.
pub fn parse(body: &str) -> Option<PageTool> {
    if !is_tool_message(body) {
        return None;
    }
    let value: serde_json::Value = serde_json::from_str(body).ok()?;
    let message = value.get(MESSAGE_KEY)?;
    match message.get("kind")?.as_str()? {
        "peek" => {
            let url = message.get("url")?.as_str()?;
            if url.len() > MAX_URL_BYTES
                || url.chars().any(char::is_control)
                || !crate::navigation::is_web_url(url)
            {
                return None;
            }
            let parsed = url::Url::parse(url).ok()?;
            Some(PageTool::Peek {
                url: parsed.to_string(),
            })
        }
        "select" => {
            let text = message.get("text")?.as_str()?.trim();
            if text.is_empty() {
                return None;
            }
            let text: String = text.chars().take(MAX_SELECTION_CHARS).collect();
            let rect = message.get("rect")?.as_array()?;
            if rect.len() != 4 {
                return None;
            }
            let mut out = [0.0; 4];
            for (slot, value) in out.iter_mut().zip(rect) {
                let number = value.as_f64()?;
                if !number.is_finite() || number.abs() > 1.0e6 {
                    return None;
                }
                *slot = number;
            }
            if out[2] < 0.0 || out[3] < 0.0 {
                return None;
            }
            Some(PageTool::Select { text, rect: out })
        }
        "unselect" => Some(PageTool::Unselect),
        _ => None,
    }
}

/// Where a selection is in the window: its rect in the page (CSS pixels of
/// a page at `zoom`), placed in the tab's `content` area, and kept inside it.
pub fn selection_anchor(content: Rect, zoom: f64, rect: [f64; 4]) -> Rect {
    let zoom = if zoom.is_finite() && zoom > 0.0 {
        zoom
    } else {
        1.0
    };
    let x = (content.x + rect[0] * zoom).clamp(content.x, content.x + content.width);
    let y = (content.y + rect[1] * zoom).clamp(content.y, content.y + content.height);
    let right = (content.x + (rect[0] + rect[2]) * zoom).clamp(x, content.x + content.width);
    let bottom = (content.y + (rect[1] + rect[3]) * zoom).clamp(y, content.y + content.height);
    Rect::new(x, y, right - x, bottom - y)
}

/// The preview over a tab's `content` area: its header (the popup) and its
/// page below it, centered, most of the area but never all of it, so that
/// the page behind shows around it and a click there closes the preview.
pub fn peek_bounds(content: Rect) -> (Rect, Rect) {
    peek_bounds_sized(content, false)
}

/// The preview's place, normal or expanded (most of the tab: a margin
/// around it still shows the page behind, which a click closes it by).
pub fn peek_bounds_sized(content: Rect, expanded: bool) -> (Rect, Rect) {
    let (share_w, share_h, max_w, max_h) = if expanded {
        (0.94, 0.94, f64::MAX, f64::MAX)
    } else {
        (0.72, 0.82, 1100.0, 900.0)
    };
    let width = (content.width * share_w).clamp(content.width.min(320.0), max_w);
    let height = (content.height * share_h).clamp(content.height.min(240.0), max_h);
    let x = content.x + ((content.width - width) / 2.0).max(0.0);
    let y = content.y + ((content.height - height) / 2.0).max(0.0);
    let header = Rect::new(x, y, width, PEEK_HEADER.min(height));
    let page = Rect::new(
        x,
        y + header.height,
        width,
        (height - header.height).max(0.0),
    );
    (header, page)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_script_carries_the_settings_and_nothing_when_both_are_off() {
        let mut settings = Settings::default();
        let script = page_script(&settings).unwrap();
        assert!(script.contains("const PEEK = true;"));
        assert!(script.contains("const PEEK_KEY = \"shift\";"));
        assert!(script.contains("const SELECT = true;"));
        for placeholder in ["__PEEK__", "__PEEK_KEY__", "__SELECT__"] {
            assert!(!script.contains(placeholder), "{placeholder} is put in");
        }
        settings.link_peek_key = crate::settings::PeekKey::Alt;
        settings.smart_selection = false;
        let script = page_script(&settings).unwrap();
        assert!(script.contains("const PEEK_KEY = \"alt\";"));
        assert!(script.contains("const SELECT = false;"));
        settings.link_peek = false;
        assert_eq!(page_script(&settings), None);
    }

    #[test]
    fn a_peek_is_of_a_web_address_only() {
        assert_eq!(
            parse(r#"{"velocity_tools":{"kind":"peek","url":"https://a.example/x?y=1"}}"#),
            Some(PageTool::Peek {
                url: "https://a.example/x?y=1".into()
            })
        );
        for url in [
            "javascript:alert(1)",
            "file:///c:/windows",
            "velocity://settings",
            "data:text/html,x",
            "",
        ] {
            let body = format!(
                r#"{{"velocity_tools":{{"kind":"peek","url":{}}}}}"#,
                serde_json::to_string(url).unwrap()
            );
            assert_eq!(parse(&body), None, "{url}");
        }
        let long = format!("https://a.example/{}", "x".repeat(MAX_URL_BYTES));
        let body = format!(r#"{{"velocity_tools":{{"kind":"peek","url":"{long}"}}}}"#);
        assert_eq!(parse(&body), None);
    }

    #[test]
    fn a_selection_is_read_within_limits() {
        assert_eq!(
            parse(
                r#"{"velocity_tools":{"kind":"select","text":"  125 * 4 ","rect":[10,20.5,30,12]}}"#
            ),
            Some(PageTool::Select {
                text: "125 * 4".into(),
                rect: [10.0, 20.5, 30.0, 12.0]
            })
        );
        let long = "я".repeat(MAX_SELECTION_CHARS + 10);
        let Some(PageTool::Select { text, .. }) = parse(&format!(
            r#"{{"velocity_tools":{{"kind":"select","text":"{long}","rect":[0,0,1,1]}}}}"#
        )) else {
            panic!("a long selection is cut, not refused");
        };
        assert_eq!(text.chars().count(), MAX_SELECTION_CHARS);
        for bad in [
            r#"{"velocity_tools":{"kind":"select","text":"","rect":[0,0,1,1]}}"#,
            r#"{"velocity_tools":{"kind":"select","text":"x","rect":[0,0,1]}}"#,
            r#"{"velocity_tools":{"kind":"select","text":"x","rect":[0,0,-1,1]}}"#,
            r#"{"velocity_tools":{"kind":"select","text":"x","rect":[0,0,"1",1]}}"#,
            r#"{"velocity_tools":{"kind":"select","text":"x","rect":[1e9,0,1,1]}}"#,
            r#"{"velocity_tools":{"kind":"select","text":"x"}}"#,
        ] {
            assert_eq!(parse(bad), None, "{bad}");
        }
    }

    #[test]
    fn only_the_scripts_messages_are_read() {
        assert_eq!(
            parse(r#"{"velocity_tools":{"kind":"unselect"}}"#),
            Some(PageTool::Unselect)
        );
        assert!(!is_tool_message(r#"{"velocity_login":{"kind":"form"}}"#));
        assert!(!is_tool_message(
            r#" {"velocity_tools":{"kind":"unselect"}}"#
        ));
        assert_eq!(
            parse(r#"{"velocity_tools":{"kind":"open","url":"https://a.example"}}"#),
            None
        );
        assert_eq!(parse(r#"{"velocity_tools":"#), None);
        let huge = format!(
            r#"{{"velocity_tools":{{"kind":"unselect","pad":"{}"}}}}"#,
            "x".repeat(MAX_MESSAGE_BYTES)
        );
        assert_eq!(parse(&huge), None);
    }

    #[test]
    fn a_selection_is_placed_in_the_tab_at_its_zoom_and_kept_inside() {
        let content = Rect::new(0.0, 80.0, 1000.0, 600.0);
        assert_eq!(
            selection_anchor(content, 1.0, [100.0, 50.0, 200.0, 20.0]),
            Rect::new(100.0, 130.0, 200.0, 20.0)
        );
        assert_eq!(
            selection_anchor(content, 1.5, [100.0, 50.0, 200.0, 20.0]),
            Rect::new(150.0, 155.0, 300.0, 30.0)
        );
        // Running off the tab: cut to it.
        let anchor = selection_anchor(content, 1.0, [900.0, 590.0, 500.0, 100.0]);
        assert_eq!(anchor, Rect::new(900.0, 670.0, 100.0, 10.0));
        // A zoom that is not one is taken as 100%.
        assert_eq!(
            selection_anchor(content, f64::NAN, [1.0, 1.0, 1.0, 1.0]),
            Rect::new(1.0, 81.0, 1.0, 1.0)
        );
    }

    #[test]
    fn an_expanded_preview_takes_most_of_the_tab_and_still_leaves_a_margin() {
        let content = Rect::new(0.0, 80.0, 4000.0, 2000.0);
        let (header, page) = peek_bounds_sized(content, true);
        assert_eq!(header.width, 3760.0);
        assert!(header.x > 0.0 && header.y > content.y);
        assert!(page.y + page.height < content.y + content.height);
        assert!(header.width > peek_bounds(content).0.width);
    }

    #[test]
    fn the_preview_is_centered_in_the_tab_and_leaves_room_around_it() {
        let content = Rect::new(0.0, 80.0, 1000.0, 600.0);
        let (header, page) = peek_bounds(content);
        assert_eq!(header.width, 720.0);
        assert_eq!(header.x, 140.0);
        assert_eq!(header.height, PEEK_HEADER);
        assert_eq!(page.y, header.y + PEEK_HEADER);
        assert!(header.y > content.y);
        assert!(page.y + page.height < content.y + content.height);
        // Very wide windows: not wider than 1100.
        let (wide, _) = peek_bounds(Rect::new(0.0, 0.0, 4000.0, 2000.0));
        assert_eq!(wide.width, 1100.0);
        // A small window: it fits.
        let small = Rect::new(0.0, 0.0, 300.0, 200.0);
        let (header, page) = peek_bounds(small);
        assert!(header.x >= 0.0 && header.x + header.width <= 300.0);
        assert!(page.y + page.height <= 200.0);
        assert!(SCRIPT.contains("e.composedPath"));
    }

    #[test]
    fn peek_rejects_control_chars_and_selection_anchor_handles_zero_zoom() {
        assert_eq!(
            parse("{\"velocity_tools\":{\"kind\":\"peek\",\"url\":\"https://a.example/\\npath\"}}"),
            None
        );
        let content = Rect::new(10.0, 20.0, 100.0, 80.0);
        // rect [-5..15, -10..20] relative to content clamps to [0..15, 0..20] (zoom 0.0 -> 1.0).
        assert_eq!(
            selection_anchor(content, 0.0, [-5.0, -10.0, 20.0, 30.0]),
            Rect::new(10.0, 20.0, 15.0, 20.0)
        );
    }
}
