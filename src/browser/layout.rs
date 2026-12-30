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

fn finite_or_zero(value: f64) -> f64 {
    if value.is_finite() {
        value
    } else {
        0.0
    }
}

impl WindowLayout {
    fn effective_chrome_height(&self) -> f64 {
        if self.fullscreen {
            0.0
        } else {
            let max_h = finite_or_zero(self.height).max(0.0);
            finite_or_zero(self.chrome_height)
                .clamp(0.0, CHROME_MAX_HEIGHT)
                .min(max_h)
        }
    }

    /// Bounds of the toolbar WebView.
    pub fn chrome(&self) -> Rect {
        Rect::new(
            0.0,
            0.0,
            finite_or_zero(self.width).max(0.0),
            self.effective_chrome_height(),
        )
    }

    /// Bounds of the active tab's WebView.
    pub fn content(&self) -> Rect {
        let top = self.effective_chrome_height();
        let height = (finite_or_zero(self.height).max(0.0) - top).max(0.0);
        Rect::new(0.0, top, finite_or_zero(self.width).max(0.0), height)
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

/// Where the popup's top edge goes when it opens below its anchor (or, for
/// the address-bar palette, over it).
fn popup_top(anchor: Rect, align: PopupAlign) -> f64 {
    match align {
        PopupAlign::Cover => anchor.y,
        _ => anchor.bottom() + POPUP_GAP,
    }
}

/// The room below the anchor (from its top, for a palette that covers it).
fn room_below(window_height: f64, anchor: Rect, align: PopupAlign) -> f64 {
    (window_height.max(0.0) - popup_top(anchor, align) - POPUP_MARGIN).max(0.0)
}

/// The room above the anchor, clamped to the visible window height so an
/// off-screen bottom anchor never inflates popup room. A palette that covers
/// its anchor never moves above it.
fn room_above(window_height: f64, anchor: Rect, align: PopupAlign) -> f64 {
    match align {
        PopupAlign::Cover => 0.0,
        _ => (anchor.y.min(window_height.max(0.0)) - POPUP_GAP - POPUP_MARGIN).max(0.0),
    }
}

/// The height a popup at `anchor` can have: the larger of the room below
/// the anchor and the room above it, as [`popup_rect`] opens a popup that
/// does not fit below on the side with more room. The popup is told this
/// before it lays itself out, so that one taller than the window allows
/// scrolls instead of being cut off, and a context menu opened near the
/// bottom of the window is laid out whole, to be shown above the point it
/// was opened at, instead of squeezed into what is left below it.
pub fn popup_room(window_height: f64, anchor: Rect, align: PopupAlign) -> f64 {
    let window_height = finite_or_zero(window_height).max(0.0);
    let anchor = sanitize_rect(anchor);
    room_below(window_height, anchor, align).max(room_above(window_height, anchor, align))
}

fn sanitize_rect(rect: Rect) -> Rect {
    Rect::new(
        finite_or_zero(rect.x),
        finite_or_zero(rect.y),
        finite_or_zero(rect.width).max(0.0),
        finite_or_zero(rect.height).max(0.0),
    )
}

/// Computes where a popup of `size` goes for an anchor rectangle, keeping it
/// inside the window with a small margin: below the anchor when it fits
/// there, else above it when it fits there, else on the side with more room,
/// cut to that room (the popup was told it, so it scrolls).
pub fn popup_rect(window: (f64, f64), anchor: Rect, size: (f64, f64), align: PopupAlign) -> Rect {
    const MARGIN: f64 = POPUP_MARGIN;
    const GAP: f64 = POPUP_GAP;
    let anchor = sanitize_rect(anchor);
    let (window_width, window_height) = (
        finite_or_zero(window.0).max(0.0),
        finite_or_zero(window.1).max(0.0),
    );
    let size = (
        finite_or_zero(size.0).max(0.0),
        finite_or_zero(size.1).max(0.0),
    );
    let width = size.0.clamp(1.0, (window_width - 2.0 * MARGIN).max(1.0));
    let mut x = match align {
        PopupAlign::Start | PopupAlign::Cover => anchor.x,
        PopupAlign::End => anchor.right() - width,
        PopupAlign::Center => anchor.x + (anchor.width - width) / 2.0,
    };
    let mut y = popup_top(anchor, align);
    let margin = MARGIN.min(window_width);
    x = x.clamp(margin, (window_width - width - MARGIN).max(margin));
    let below = room_below(window_height, anchor, align);
    let above = room_above(window_height, anchor, align);
    let above_bottom = anchor.y.min(window_height) - GAP;
    let mut height = size.1.max(1.0);
    if height > below {
        if height <= above {
            // Whole, above the anchor.
            y = above_bottom - height;
        } else if above > below {
            // Too tall for either side: the side with more room.
            height = above.max(1.0);
            y = above_bottom - height;
        } else {
            height = below.max(1.0);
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
    fn a_context_menu_near_the_bottom_is_shown_whole_above_the_point() {
        // A right click 100 px above the bottom of a 1366x768 window: 90 px
        // are left below the point, 658 above it.
        let window = (1366.0, 768.0);
        let point = Rect::new(500.0, 668.0, 0.0, 0.0);
        let room = popup_room(window.1, point, PopupAlign::Start);
        // The menu is told the room above, so it lays itself out whole...
        assert_eq!(room, 658.0);
        // ...and a 270 px menu is shown whole, its bottom just above the
        // point.
        let rect = popup_rect(window, point, (373.0, 270.0), PopupAlign::Start);
        assert_eq!(rect.height, 270.0);
        assert_eq!(rect.bottom(), 664.0);
        assert_eq!(rect.y, 394.0);
    }

    #[test]
    fn a_context_menu_near_the_top_is_shown_below_the_point() {
        let window = (1366.0, 768.0);
        let point = Rect::new(500.0, 150.0, 0.0, 0.0);
        // More room below (608) than above (140): that is the room.
        assert_eq!(popup_room(window.1, point, PopupAlign::Start), 608.0);
        let rect = popup_rect(window, point, (373.0, 270.0), PopupAlign::Start);
        assert_eq!((rect.y, rect.height), (154.0, 270.0));
        // A menu that fits below stays below even when it would fit above.
        let point = Rect::new(500.0, 400.0, 0.0, 0.0);
        let rect = popup_rect(window, point, (373.0, 270.0), PopupAlign::Start);
        assert_eq!(rect.y, 404.0);
    }

    #[test]
    fn a_popup_too_tall_for_either_side_takes_the_side_with_more_room() {
        let window = (1366.0, 768.0);
        // 258 px below the point, 490 above: shown above, cut to 490 px
        // (the menu was told 490, so it scrolls).
        let point = Rect::new(500.0, 500.0, 0.0, 0.0);
        assert_eq!(popup_room(window.1, point, PopupAlign::Start), 490.0);
        let rect = popup_rect(window, point, (373.0, 2000.0), PopupAlign::Start);
        assert_eq!((rect.y, rect.height), (6.0, 490.0));
        // 558 px below, 190 above: below, cut to 558 px.
        let point = Rect::new(500.0, 200.0, 0.0, 0.0);
        let rect = popup_rect(window, point, (373.0, 2000.0), PopupAlign::Start);
        assert_eq!((rect.y, rect.height), (204.0, 558.0));
    }

    #[test]
    fn toolbar_popups_and_the_palette_are_told_the_room_below() {
        // Under a toolbar button there is far more room than above it: the
        // same room as before, below.
        let button = Rect::new(1326.0, 46.0, 32.0, 32.0);
        assert_eq!(popup_room(720.0, button, PopupAlign::End), 632.0);
        // The palette covers the address bar and never moves above it,
        // wherever the bar is.
        let bar = Rect::new(120.0, 46.0, 700.0, 32.0);
        assert_eq!(popup_room(720.0, bar, PopupAlign::Cover), 668.0);
        let low = Rect::new(120.0, 600.0, 700.0, 32.0);
        assert_eq!(popup_room(720.0, low, PopupAlign::Cover), 114.0);
        let rect = popup_rect((1366.0, 720.0), low, (700.0, 360.0), PopupAlign::Cover);
        assert_eq!((rect.y, rect.height), (600.0, 114.0));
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
        // Non-finite values (NaN / Inf) must never leak into layout rects.
        let layout = WindowLayout {
            width: f64::NAN,
            height: f64::INFINITY,
            chrome_height: f64::NAN,
            fullscreen: false,
        };
        assert!(layout.chrome().is_finite());
        assert!(layout.content().is_finite());
        let nan_rect = popup_rect(
            (f64::NAN, f64::INFINITY),
            Rect::new(f64::NAN, f64::NEG_INFINITY, f64::NAN, f64::INFINITY),
            (f64::NAN, f64::INFINITY),
            PopupAlign::Center,
        );
        assert!(nan_rect.is_finite());
        assert!(nan_rect.width >= 1.0 && nan_rect.height >= 1.0);
        // `popup_room` must also stay finite for hostile floats.
        for (h, y, anchor_h) in [
            (f64::NAN, 40.0, 20.0),
            (f64::INFINITY, 40.0, 20.0),
            (720.0, f64::NEG_INFINITY, 20.0),
            (720.0, 40.0, f64::NEG_INFINITY),
            (f64::NEG_INFINITY, f64::INFINITY, f64::NAN),
        ] {
            for align in [PopupAlign::Start, PopupAlign::End, PopupAlign::Cover] {
                let room = popup_room(h, Rect::new(0.0, y, 100.0, anchor_h), align);
                assert!(
                    room.is_finite() && room >= 0.0,
                    "{h}/{y}/{anchor_h}/{align:?} -> {room}"
                );
            }
        }
    }

    #[test]
    fn popup_clamping_handles_high_dpi_and_negative_or_offscreen_anchors() {
        // Off-screen negative anchor (e.g., dragged/clipped edge) stays inside margin.
        let left = popup_rect(
            (1280.0, 720.0),
            Rect::new(-50.0, 44.0, 20.0, 24.0),
            (260.0, 180.0),
            PopupAlign::Start,
        );
        assert_eq!(left.x, POPUP_MARGIN);
        assert!(left.right() <= 1280.0 - POPUP_MARGIN);
        // High-DPI logical window with center alignment stays centered and inside bounds.
        let centered = popup_rect(
            (1920.0 / 1.5, 1080.0 / 1.5),
            Rect::new(600.0, 44.0, 80.0, 32.0),
            (320.0, 240.0),
            PopupAlign::Center,
        );
        assert!(centered.is_finite());
        assert!(centered.x >= POPUP_MARGIN && centered.right() <= 1280.0 - POPUP_MARGIN);
        assert!(centered.bottom() <= 720.0 - POPUP_MARGIN);
    }

    #[test]
    fn tiny_window_smaller_than_double_margin_stays_finite() {
        let rect = popup_rect(
            (8.0, 8.0),
            Rect::new(4.0, 4.0, 2.0, 2.0),
            (200.0, 200.0),
            PopupAlign::Center,
        );
        assert!(rect.is_finite());
        assert_eq!(rect.width, 1.0);
        assert_eq!(rect.height, 1.0);
        assert_eq!(rect.x, POPUP_MARGIN);
    }

    #[test]
    fn offscreen_bottom_anchor_clamps_room_and_popup_inside_window() {
        let anchor = Rect::new(200.0, 5000.0, 100.0, 24.0);
        assert_eq!(popup_room(768.0, anchor, PopupAlign::Start), 758.0);
        let tall = popup_rect((1280.0, 768.0), anchor, (300.0, 2000.0), PopupAlign::Start);
        assert_eq!(tall.y, POPUP_MARGIN);
        assert_eq!(tall.height, 758.0);
        assert!(tall.bottom() <= 768.0);

        let small = popup_rect((1280.0, 768.0), anchor, (300.0, 200.0), PopupAlign::Start);
        assert_eq!(small.y, 564.0);
        assert_eq!(small.bottom(), 764.0);
    }
}
