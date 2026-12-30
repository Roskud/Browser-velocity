//! The status line of a window: the address of the link under the pointer,
//! in the bottom left corner of the tab, as browsers show it.
//!
//! A small window of Windows' own, drawn in the theme's colors: no page of
//! its own (an engine's view for a line of text would cost a renderer), it
//! takes no click (the pointer goes through to the page) and never the
//! focus. Only on Windows; the engine tells the text (`ViewEvent::StatusText`).

use std::sync::Once;

use windows::{
    core::{w, PCWSTR},
    Win32::{
        Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::{
            BeginPaint, CreateFontW, CreatePen, CreateRoundRectRgn, CreateSolidBrush, DeleteObject,
            DrawTextW, EndPaint, FillRect, GetDC, InvalidateRect, ReleaseDC, RoundRect,
            SelectObject, SetBkMode, SetTextColor, SetWindowRgn, CLEARTYPE_QUALITY, DT_CALCRECT,
            DT_END_ELLIPSIS, DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, HFONT, HGDIOBJ,
            PAINTSTRUCT, PS_SOLID, TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, RegisterClassW,
                SetWindowLongPtrW, SetWindowPos, ShowWindow, GWLP_USERDATA, HTTRANSPARENT,
                HWND_TOP, SWP_NOACTIVATE, SW_HIDE, SW_SHOWNA, WM_NCHITTEST, WM_PAINT, WNDCLASSW,
                WS_CHILD, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE,
            },
        },
    },
};

const CLASS: PCWSTR = w!("VelocityStatusLine");
/// Height of the line and the space around its text, in DIPs.
const HEIGHT_DIP: i32 = 24;
const PADDING_DIP: i32 = 9;
const RADIUS_DIP: i32 = 7;

/// What the window paints.
struct Painted {
    text: Vec<u16>,
    dark: bool,
    font: HFONT,
    font_dpi: u32,
    last_area: (i32, i32, i32, i32),
    last_rect: (i32, i32, i32, i32),
    last_dpi: u32,
}

/// The status line of one browser window.
pub struct StatusBubble {
    hwnd: HWND,
    shown: bool,
}

impl StatusBubble {
    /// Makes the (hidden) line in the window `parent`.
    pub fn new(parent: isize) -> Option<StatusBubble> {
        static REGISTER: Once = Once::new();
        // SAFETY: a window class of this module and a child window of the
        // browser's, made and used on the window thread.
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            REGISTER.call_once(|| {
                let class = WNDCLASSW {
                    lpfnWndProc: Some(procedure),
                    hInstance: instance,
                    lpszClassName: CLASS,
                    ..Default::default()
                };
                RegisterClassW(&class);
            });
            let hwnd = CreateWindowExW(
                WS_EX_NOACTIVATE,
                CLASS,
                PCWSTR::null(),
                WS_CHILD | WS_CLIPSIBLINGS,
                0,
                0,
                0,
                0,
                Some(HWND(parent as *mut _)),
                None,
                Some(instance),
                None,
            )
            .ok()?;
            let painted = Box::new(Painted {
                text: Vec::new(),
                dark: true,
                font: HFONT::default(),
                font_dpi: 0,
                last_area: (0, 0, 0, 0),
                last_rect: (0, 0, 0, 0),
                last_dpi: 0,
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(painted) as isize);
            Some(StatusBubble { hwnd, shown: false })
        }
    }

    /// Shows `text` in the bottom left corner of `area` (the tab's, in the
    /// parent's pixels), or hides the line for an empty text.
    pub fn show(&mut self, text: &str, area: (i32, i32, i32, i32), dark: bool) {
        if text.is_empty() {
            self.hide();
            return;
        }
        // SAFETY: the window is this object's, alive until it drops; its
        // user data is the `Painted` put there when it was made.
        unsafe {
            let painted = &mut *(GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut Painted);
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            if self.shown
                && utf16_matches(&painted.text, text)
                && painted.last_area == area
                && painted.dark == dark
                && painted.last_dpi == dpi
            {
                return;
            }
            painted.text.clear();
            painted.text.extend(text.encode_utf16());
            painted.dark = dark;
            painted.last_area = area;
            painted.last_dpi = dpi;
            let px = |dip: i32| dip * dpi as i32 / 96;
            ensure_font(painted, dpi);
            // As wide as the text, at most half the tab.
            let dc = GetDC(Some(self.hwnd));
            let old = SelectObject(dc, HGDIOBJ(painted.font.0));
            let mut measured = RECT::default();
            DrawTextW(
                dc,
                &mut painted.text,
                &mut measured,
                DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX,
            );
            SelectObject(dc, old);
            ReleaseDC(Some(self.hwnd), dc);
            let (x, y, width, height) = area;
            let line_height = px(HEIGHT_DIP);
            let line_width = (measured.right - measured.left + 2 * px(PADDING_DIP))
                .min(width / 2)
                .max(px(40));
            let left = x + px(4);
            let top = y + height - line_height - px(4);
            let rect = (left, top, line_width, line_height);
            let (move_pos, update_rgn) = bubble_rect_update(painted.last_rect, self.shown, rect);
            painted.last_rect = rect;
            if move_pos {
                let _ = SetWindowPos(
                    self.hwnd,
                    Some(HWND_TOP),
                    left,
                    top,
                    line_width,
                    line_height,
                    SWP_NOACTIVATE,
                );
            }
            if update_rgn {
                let region = CreateRoundRectRgn(
                    0,
                    0,
                    line_width + 1,
                    line_height + 1,
                    px(RADIUS_DIP) * 2,
                    px(RADIUS_DIP) * 2,
                );
                if SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                    let _ = DeleteObject(HGDIOBJ(region.0));
                }
            }
            // WM_PAINT fills the full client rect; skip background erase to avoid flicker.
            let _ = InvalidateRect(Some(self.hwnd), None, false);
            if !self.shown {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                self.shown = true;
            }
        }
    }

    pub fn hide(&mut self) {
        if self.shown {
            // SAFETY: this object's own window.
            unsafe {
                let _ = ShowWindow(self.hwnd, SW_HIDE);
            }
            self.shown = false;
        }
    }
}

impl Drop for StatusBubble {
    fn drop(&mut self) {
        // SAFETY: the window and its `Painted` are this object's; the
        // window goes first, so nothing paints with what is freed after.
        unsafe {
            let painted = GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut Painted;
            SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
            let _ = DestroyWindow(self.hwnd);
            if !painted.is_null() {
                let painted = Box::from_raw(painted);
                if !painted.font.is_invalid() {
                    let _ = DeleteObject(HGDIOBJ(painted.font.0));
                }
            }
        }
    }
}

/// The UI's font (Segoe UI, as the toolbar's) at the window's scale.
unsafe fn ensure_font(painted: &mut Painted, dpi: u32) {
    if painted.font_dpi == dpi && !painted.font.is_invalid() {
        return;
    }
    if !painted.font.is_invalid() {
        let _ = DeleteObject(HGDIOBJ(painted.font.0));
    }
    // 12 px at 100 %: the toolbar's small text.
    let height = -(12 * dpi as i32 / 96);
    painted.font = CreateFontW(
        height,
        0,
        0,
        0,
        FW_NORMAL.0 as i32,
        0,
        0,
        0,
        Default::default(),
        Default::default(),
        Default::default(),
        CLEARTYPE_QUALITY,
        0,
        w!("Segoe UI"),
    );
    painted.font_dpi = dpi;
}

/// Returns `(update_pos, update_region)` for the status bubble.
fn bubble_rect_update(
    last_rect: (i32, i32, i32, i32),
    shown: bool,
    next_rect: (i32, i32, i32, i32),
) -> (bool, bool) {
    if !shown {
        return (true, true);
    }
    let size_changed = next_rect.2 != last_rect.2 || next_rect.3 != last_rect.3;
    let pos_changed = next_rect != last_rect;
    (pos_changed, size_changed)
}

/// Compares a cached UTF-16 buffer with a UTF-8 string without allocating.
fn utf16_matches(cached: &[u16], text: &str) -> bool {
    cached.iter().copied().eq(text.encode_utf16())
}

/// The theme's colors (`ui/css/tokens.css`: `--bg-2`, `--text-2`, and subtle border).
fn colors(dark: bool) -> (COLORREF, COLORREF, COLORREF) {
    let rgb = |r: u32, g: u32, b: u32| COLORREF(r | (g << 8) | (b << 16));
    if dark {
        (
            rgb(0x25, 0x25, 0x25),
            rgb(0xc7, 0xc7, 0xc7),
            rgb(0x39, 0x39, 0x39),
        )
    } else {
        (
            rgb(0xff, 0xff, 0xff),
            rgb(0x48, 0x48, 0x48),
            rgb(0xda, 0xda, 0xd8),
        )
    }
}

unsafe extern "system" fn procedure(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        // The pointer goes through to the page under the line.
        WM_NCHITTEST => LRESULT(HTTRANSPARENT as isize),
        WM_PAINT => {
            let painted = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut Painted;
            let mut paint = PAINTSTRUCT::default();
            let dc = BeginPaint(hwnd, &mut paint);
            if let Some(painted) = painted.as_mut() {
                let (back, fore, border) = colors(painted.dark);
                let brush = CreateSolidBrush(back);
                let mut whole = RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut whole);
                FillRect(dc, &whole, brush);
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
                let pen = CreatePen(PS_SOLID, 1, border);
                let old_pen = SelectObject(dc, HGDIOBJ(pen.0));
                let old_brush = SelectObject(dc, HGDIOBJ(brush.0));
                let rad = RADIUS_DIP * dpi / 96 * 2;
                let _ = RoundRect(
                    dc,
                    whole.left,
                    whole.top,
                    whole.right,
                    whole.bottom,
                    rad,
                    rad,
                );
                SelectObject(dc, old_brush);
                SelectObject(dc, old_pen);
                let _ = DeleteObject(HGDIOBJ(pen.0));
                let _ = DeleteObject(HGDIOBJ(brush.0));
                let pad = PADDING_DIP * dpi / 96;
                let mut text_rect = RECT {
                    left: whole.left + pad,
                    right: whole.right - pad,
                    ..whole
                };
                let old = SelectObject(dc, HGDIOBJ(painted.font.0));
                SetBkMode(dc, TRANSPARENT);
                SetTextColor(dc, fore);
                DrawTextW(
                    dc,
                    &mut painted.text,
                    &mut text_rect,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                SelectObject(dc, old);
            }
            let _ = EndPaint(hwnd, &paint);
            LRESULT(0)
        }
        _ => DefWindowProcW(hwnd, message, wparam, lparam),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn theme_colors_match_graphite_tokens() {
        let (dark_bg, dark_fg, dark_border) = colors(true);
        assert_eq!(dark_bg, COLORREF(0x25 | (0x25 << 8) | (0x25 << 16)));
        assert_eq!(dark_fg, COLORREF(0xc7 | (0xc7 << 8) | (0xc7 << 16)));
        assert_eq!(dark_border, COLORREF(0x39 | (0x39 << 8) | (0x39 << 16)));

        let (light_bg, light_fg, light_border) = colors(false);
        assert_eq!(light_bg, COLORREF(0xff | (0xff << 8) | (0xff << 16)));
        assert_eq!(light_fg, COLORREF(0x48 | (0x48 << 8) | (0x48 << 16)));
        assert_eq!(light_border, COLORREF(0xda | (0xda << 8) | (0xd8 << 16)));
    }

    #[test]
    fn utf16_matches_handles_ascii_cyrillic_and_surrogate_pairs() {
        for sample in ["", "https://example.com/", "https://пример.рф/", "ok 🚀"] {
            let encoded: Vec<u16> = sample.encode_utf16().collect();
            assert!(utf16_matches(&encoded, sample), "{sample}");
            assert!(!utf16_matches(&encoded, &format!("{sample}!")), "{sample}");
        }
    }

    #[test]
    fn bubble_rect_update_skips_redundant_pos_and_region_changes() {
        let base = (4, 500, 240, 24);
        assert_eq!(bubble_rect_update(base, false, base), (true, true));
        assert_eq!(bubble_rect_update(base, true, base), (false, false));
        assert_eq!(
            bubble_rect_update(base, true, (4, 520, 240, 24)),
            (true, false)
        );
        assert_eq!(
            bubble_rect_update(base, true, (4, 500, 300, 24)),
            (true, true)
        );
    }
}
