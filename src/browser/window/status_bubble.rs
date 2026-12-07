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
            BeginPaint, CreateFontW, CreateRoundRectRgn, CreateSolidBrush, DeleteObject, DrawTextW,
            EndPaint, FillRect, GetDC, InvalidateRect, ReleaseDC, SelectObject, SetBkMode,
            SetTextColor, SetWindowRgn, CLEARTYPE_QUALITY, DT_CALCRECT, DT_END_ELLIPSIS,
            DT_NOPREFIX, DT_SINGLELINE, DT_VCENTER, FW_NORMAL, HFONT, HGDIOBJ, PAINTSTRUCT,
            TRANSPARENT,
        },
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::{
                CreateWindowExW, DefWindowProcW, DestroyWindow, GetWindowLongPtrW, RegisterClassW,
                SetLayeredWindowAttributes, SetWindowLongPtrW, SetWindowPos, ShowWindow,
                GWLP_USERDATA, HTTRANSPARENT, HWND_TOP, HWND_TOPMOST, LWA_ALPHA, SWP_NOACTIVATE,
                SW_HIDE, SW_SHOWNA, WINDOW_EX_STYLE, WINDOW_STYLE, WM_NCHITTEST, WM_PAINT,
                WNDCLASSW, WS_CHILD, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE,
                WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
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
}

/// The status line of one browser window.
pub struct StatusBubble {
    hwnd: HWND,
    shown: bool,
    /// A window over the whole screen (the card of a dragged tab), not a
    /// child of the browser's.
    floating: bool,
}

/// Width of the card of a dragged tab, in DIPs.
const CARD_WIDTH_DIP: i32 = 220;
const CARD_HEIGHT_DIP: i32 = 32;

impl StatusBubble {
    /// Makes the (hidden) line in the window `parent`.
    pub fn new(parent: isize) -> Option<StatusBubble> {
        Self::make(parent, false)
    }

    /// Makes the (hidden) card of a tab dragged out of the window `owner`:
    /// it follows the pointer over the whole screen, above every window, and
    /// lets the pointer through.
    pub fn new_floating(owner: isize) -> Option<StatusBubble> {
        Self::make(owner, true)
    }

    fn make(parent: isize, floating: bool) -> Option<StatusBubble> {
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
            let (ex_style, style): (WINDOW_EX_STYLE, WINDOW_STYLE) = if floating {
                (
                    WS_EX_NOACTIVATE
                        | WS_EX_TOOLWINDOW
                        | WS_EX_TOPMOST
                        | WS_EX_LAYERED
                        | WS_EX_TRANSPARENT,
                    WS_POPUP,
                )
            } else {
                (WS_EX_NOACTIVATE, WS_CHILD | WS_CLIPSIBLINGS)
            };
            let hwnd = CreateWindowExW(
                ex_style,
                CLASS,
                PCWSTR::null(),
                style,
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
            });
            SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(painted) as isize);
            if floating {
                let _ = SetLayeredWindowAttributes(hwnd, COLORREF(0), 235, LWA_ALPHA);
            }
            Some(StatusBubble {
                hwnd,
                shown: false,
                floating,
            })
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
            painted.text = text.encode_utf16().collect();
            painted.dark = dark;
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let px = |dip: i32| dip * dpi as i32 / 96;
            ensure_font(painted, dpi);
            // As wide as the text, at most half the tab.
            let dc = GetDC(Some(self.hwnd));
            let old = SelectObject(dc, HGDIOBJ(painted.font.0));
            let mut measured = RECT::default();
            DrawTextW(
                dc,
                &mut painted.text.clone(),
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
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOP),
                left,
                top,
                line_width,
                line_height,
                SWP_NOACTIVATE,
            );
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
            let _ = InvalidateRect(Some(self.hwnd), None, true);
            if !self.shown {
                let _ = ShowWindow(self.hwnd, SW_SHOWNA);
                self.shown = true;
            }
        }
    }

    /// Shows the card of a dragged tab titled `text` centered on the screen
    /// point `at` (physical pixels), where the toolbar's copy of the tab is.
    pub fn show_at(&mut self, text: &str, at: (i32, i32), dark: bool) {
        if !self.floating {
            return;
        }
        // SAFETY: as in `show`.
        unsafe {
            let painted = &mut *(GetWindowLongPtrW(self.hwnd, GWLP_USERDATA) as *mut Painted);
            let text: Vec<u16> = text.encode_utf16().collect();
            let changed = painted.text != text || painted.dark != dark;
            painted.text = text;
            painted.dark = dark;
            let dpi = GetDpiForWindow(self.hwnd).max(96);
            let px = |dip: i32| dip * dpi as i32 / 96;
            ensure_font(painted, dpi);
            let (width, height) = (px(CARD_WIDTH_DIP), px(CARD_HEIGHT_DIP));
            let _ = SetWindowPos(
                self.hwnd,
                Some(HWND_TOPMOST),
                at.0 - width / 2,
                at.1 - height / 2,
                width,
                height,
                SWP_NOACTIVATE,
            );
            if !self.shown || changed {
                let region = CreateRoundRectRgn(
                    0,
                    0,
                    width + 1,
                    height + 1,
                    px(RADIUS_DIP) * 2,
                    px(RADIUS_DIP) * 2,
                );
                if SetWindowRgn(self.hwnd, Some(region), true) == 0 {
                    let _ = DeleteObject(HGDIOBJ(region.0));
                }
                let _ = InvalidateRect(Some(self.hwnd), None, true);
            }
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

/// The theme's colors (`ui/css/tokens.css`: `--bg-2` and `--text-2`), dark
/// or light.
fn colors(dark: bool) -> (COLORREF, COLORREF) {
    let rgb = |r: u32, g: u32, b: u32| COLORREF(r | (g << 8) | (b << 16));
    if dark {
        (rgb(0x1a, 0x1d, 0x25), rgb(0xa8, 0xae, 0xc0))
    } else {
        (rgb(0xff, 0xff, 0xff), rgb(0x4d, 0x54, 0x66))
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
                let (back, fore) = colors(painted.dark);
                let brush = CreateSolidBrush(back);
                let mut whole = RECT::default();
                let _ = windows::Win32::UI::WindowsAndMessaging::GetClientRect(hwnd, &mut whole);
                FillRect(dc, &whole, brush);
                let _ = DeleteObject(HGDIOBJ(brush.0));
                let dpi = GetDpiForWindow(hwnd).max(96) as i32;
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
                    &mut painted.text.clone(),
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
