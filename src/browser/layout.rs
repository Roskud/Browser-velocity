//! Window layout: where the toolbar WebView, the tab content and popups go.
//! All coordinates are logical pixels relative to the window's client area.

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Default)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Rect {
        Rect {
            x,
            y,
            width,
            height,
        }
    }

    pub fn right(&self) -> f64 {
        self.x + self.width
    }

    pub fn bottom(&self) -> f64 {
        self.y + self.height
    }

    pub fn is_finite(&self) -> bool {
        self.x.is_finite()
            && self.y.is_finite()
            && self.width.is_finite()
            && self.height.is_finite()
    }
}

/// Height of the tab strip plus the toolbar.
pub const CHROME_BASE_HEIGHT: f64 = 84.0;
/// Extra height of the bookmarks bar.
pub const BOOKMARKS_BAR_HEIGHT: f64 = 32.0;
/// The toolbar may grow (find bar, info bars) but never beyond this.
pub const CHROME_MAX_HEIGHT: f64 = 400.0;
/// Smallest window the browser lays out sensibly.
pub const MIN_WINDOW_WIDTH: f64 = 480.0;
pub const MIN_WINDOW_HEIGHT: f64 = 320.0;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct WindowLayout {
    pub width: f64,
    pub height: f64,
    /// Height the toolbar document reports for itself.
    pub chrome_height: f64,
    /// Fullscreen hides the toolbar entirely.
    pub fullscreen: bool,
}

impl WindowLayout {
    fn effective_chrome_height(&self) -> f64 {
        if self.fullscreen {
            0.0
        } else {
            self.chrome_height
                .clamp(0.0, CHROME_MAX_HEIGHT)
                .min(self.height.max(0.0))
        }
    }

    /// Bounds of the toolbar WebView.
    pub fn chrome(&self) -> Rect {
        Rect::new(
            0.0,
            0.0,
            self.width.max(0.0),
            self.effective_chrome_height(),
        )
    }

    /// Bounds of the active tab's WebView.
    pub fn content(&self) -> Rect {
        let top = self.effective_chrome_height();
        Rect::new(0.0, top, self.width.max(0.0), (self.height - top).max(0.0))
    }
}

/// Horizontal alignment of a popup relative to its anchor.
#[derive(Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PopupAlign {
    /// Left edges aligned.
    #[default]
    Start,
    /// Right edges aligned.
    End,
    Center,
    /// The popup covers the anchor (address-bar palette).
    Cover,
}

/// Room a popup keeps from the edges of the window.
const POPUP_MARGIN: f64 = 6.0;
/// Space between a popup and the anchor it opens below.
const POPUP_GAP: f64 = 4.0;

/// Where the popup's top edge goes, before any move above the anchor.
fn popup_top(anchor: Rect, align: PopupAlign) -> f64 {
    match align {
        PopupAlign::Cover => anchor.y,
        _ => anchor.bottom() + POPUP_GAP,
    }
}

/// The height a popup at `anchor` can have where [`popup_rect`] puts it.
/// The popup is told this before it lays itself out, so that one taller
/// than the window allows scrolls instead of being cut off at the bottom.
pub fn popup_room(window_height: f64, anchor: Rect, align: PopupAlign) -> f64 {
    (window_height.max(0.0) - popup_top(anchor, align) - POPUP_MARGIN).max(0.0)
}

/// Computes where a popup of `size` goes for an anchor rectangle, keeping it
/// inside the window with a small margin.
pub fn popup_rect(window: (f64, f64), anchor: Rect, size: (f64, f64), align: PopupAlign) -> Rect {
    const MARGIN: f64 = POPUP_MARGIN;
    const GAP: f64 = POPUP_GAP;
    let (window_width, window_height) = (window.0.max(0.0), window.1.max(0.0));
    let width = size.0.clamp(1.0, (window_width - 2.0 * MARGIN).max(1.0));
    let mut x = match align {
        PopupAlign::Start | PopupAlign::Cover => anchor.x,
        PopupAlign::End => anchor.right() - width,
        PopupAlign::Center => anchor.x + (anchor.width - width) / 2.0,
    };
    let mut y = popup_top(anchor, align);
    x = x.clamp(
        MARGIN.min(window_width),
        (window_width - width - MARGIN).max(MARGIN.min(window_width)),
    );
    let max_height = popup_room(window_height, anchor, align);
    let mut height = size.1.max(1.0);
    if height > max_height {
        // Not enough room below: move up if that helps, otherwise shrink.
        let above = (anchor.y - GAP - MARGIN).max(0.0);
        if align != PopupAlign::Cover && above > max_height && size.1 <= above {
            y = anchor.y - GAP - size.1;
        } else {
            height = max_height.max(1.0);
        }
    }
    Rect::new(x.round(), y.max(0.0).round(), width.round(), height.round())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normal_layout_splits_window() {
        let layout = WindowLayout {
            width: 1280.0,
            height: 800.0,
            chrome_height: 84.0,
            fullscreen: false,
        };
        assert_eq!(layout.chrome(), Rect::new(0.0, 0.0, 1280.0, 84.0));
        assert_eq!(layout.content(), Rect::new(0.0, 84.0, 1280.0, 716.0));
    }

    #[test]
    fn fullscreen_gives_content_everything() {
        let layout = WindowLayout {
            width: 1920.0,
            height: 1080.0,
            chrome_height: 84.0,
            fullscreen: true,
        };
        assert_eq!(layout.chrome().height, 0.0);
        assert_eq!(layout.content(), Rect::new(0.0, 0.0, 1920.0, 1080.0));
    }

    #[test]
    fn hostile_or_broken_chrome_height_is_clamped() {
        for reported in [f64::MAX, 1e9, -50.0, 5000.0] {
            let layout = WindowLayout {
                width: 800.0,
                height: 600.0,
                chrome_height: reported,
                fullscreen: false,
            };
            let chrome = layout.chrome();
            let content = layout.content();
            assert!(chrome.height >= 0.0 && chrome.height <= CHROME_MAX_HEIGHT);
            assert!(content.height >= 0.0);
            assert_eq!(chrome.height + content.height, 600.0);
        }
    }

    #[test]
    fn tiny_windows_never_produce_negative_sizes() {
        let layout = WindowLayout {
            width: 0.0,
            height: 10.0,
            chrome_height: 84.0,
            fullscreen: false,
        };
        assert_eq!(layout.chrome().height, 10.0);
        assert_eq!(layout.content().height, 0.0);
        assert_eq!(layout.content().width, 0.0);
    }

    #[test]
    fn popup_below_anchor() {
        let anchor = Rect::new(1200.0, 44.0, 32.0, 32.0);
        let rect = popup_rect((1280.0, 800.0), anchor, (280.0, 400.0), PopupAlign::End);
        assert_eq!(rect.right(), 1232.0);
        assert_eq!(rect.y, 80.0);
        assert_eq!((rect.width, rect.height), (280.0, 400.0));
    }

    #[test]
    fn popup_is_kept_inside_window() {
        let window = (800.0, 600.0);
        // Too far right.
        let rect = popup_rect(
            window,
            Rect::new(780.0, 40.0, 20.0, 20.0),
            (300.0, 200.0),
            PopupAlign::Start,
        );
        assert!(rect.right() <= 800.0 - 6.0);
        // Too far left.
        let rect = popup_rect(
            window,
            Rect::new(0.0, 40.0, 20.0, 20.0),
            (300.0, 200.0),
            PopupAlign::End,
        );
        assert!(rect.x >= 6.0);
        // Taller than the window: shrinks.
        let rect = popup_rect(
            window,
            Rect::new(100.0, 40.0, 20.0, 20.0),
            (300.0, 2000.0),
            PopupAlign::Start,
        );
        assert!(rect.bottom() <= 600.0 - 6.0 + 0.5);
        // Wider than the window: shrinks.
        let rect = popup_rect(
            window,
            Rect::new(100.0, 40.0, 20.0, 20.0),
            (5000.0, 100.0),
            PopupAlign::Start,
        );
        assert!(rect.width <= 800.0 - 12.0);
        assert!(rect.x >= 6.0);
    }

    #[test]
    fn popup_flips_above_when_no_room_below() {
        let window = (800.0, 600.0);
        let anchor = Rect::new(100.0, 560.0, 100.0, 24.0);
        let rect = popup_rect(window, anchor, (200.0, 300.0), PopupAlign::Start);
        assert_eq!(rect.bottom(), 556.0);
        assert_eq!(rect.height, 300.0);
    }

    #[test]
    fn a_popup_is_told_exactly_the_room_it_gets() {
        // A maximized window on a 1366x768 screen: the menu button, the
        // address bar (covered by its palette) and a context menu.
        let window = (1366.0, 720.0);
        for (anchor, align) in [
            (Rect::new(1326.0, 46.0, 32.0, 32.0), PopupAlign::End),
            (Rect::new(120.0, 46.0, 700.0, 32.0), PopupAlign::Cover),
            (Rect::new(400.0, 300.0, 0.0, 0.0), PopupAlign::Start),
        ] {
            let room = popup_room(window.1, anchor, align);
            // A popup that tall is shown whole...
            let rect = popup_rect(window, anchor, (300.0, room), align);
            assert_eq!(rect.height, room.round(), "{align:?}");
            // ...and that is all a taller one gets: telling it more would
            // have it cut off instead of scrolling.
            let tall = popup_rect(window, anchor, (300.0, 5000.0), align);
            assert_eq!(tall.height, room.round(), "{align:?}");
        }
        // Below the menu button: the window less the button, the gap and
        // the margin.
        let button = Rect::new(1326.0, 46.0, 32.0, 32.0);
        assert_eq!(popup_room(720.0, button, PopupAlign::End), 632.0);
    }

    #[test]
    fn cover_alignment_sits_on_the_anchor() {
        let anchor = Rect::new(120.0, 46.0, 700.0, 32.0);
        let rect = popup_rect((1280.0, 800.0), anchor, (700.0, 360.0), PopupAlign::Cover);
        assert_eq!((rect.x, rect.y), (120.0, 46.0));
        assert_eq!(rect.width, 700.0);
    }

    #[test]
    fn degenerate_inputs() {
        let rect = popup_rect((0.0, 0.0), Rect::default(), (0.0, 0.0), PopupAlign::Center);
        assert!(rect.is_finite());
        assert!(rect.width >= 1.0 && rect.height >= 1.0);
    }
}
