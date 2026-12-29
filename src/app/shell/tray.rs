//! The browser's icon in the notification area (the "tray").
//!
//! Shown while "Keep running in the tray" is on (see
//! `Settings::minimize_to_tray`). Closing the last window then hides it
//! instead of ending the browser, so the proxy service and downloads keep
//! running; a left click on the icon brings the window back, and its
//! right-click menu offers "Open" and "Exit".
//!
//! Windows only: everywhere else [`Tray::create`] gives `None`, and closing
//! the last window ends the browser as before.

/// What the user asked of the icon.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    /// Bring the browser's window back.
    Show,
    /// End the browser (through the same path as every other exit).
    Quit,
    /// The OS session is ending (`WM_ENDSESSION`): exit without interactive prompts.
    Shutdown,
}

/// The items of the icon's menu in the browser's language ("ru", "uk",
/// "en"): Open, Exit.
pub fn labels(language: &str) -> (&'static str, &'static str) {
    match language {
        "ru" => ("Открыть Velocity", "Выйти"),
        "uk" => ("Відкрити Velocity", "Вийти"),
        _ => ("Open Velocity", "Exit"),
    }
}

/// Copies UTF-16 code units from `text` into a NUL-terminated fixed buffer
/// without splitting surrogate pairs across the end boundary.
#[cfg_attr(not(windows), allow(dead_code))]
fn copy_tooltip_utf16(dst: &mut [u16; 128], text: &str) {
    let max_units = dst.len() - 1;
    let mut pos = 0usize;
    let mut buf = [0u16; 2];
    for ch in text.chars() {
        let encoded = ch.encode_utf16(&mut buf);
        if pos + encoded.len() > max_units {
            break;
        }
        dst[pos..pos + encoded.len()].copy_from_slice(encoded);
        pos += encoded.len();
    }
    dst[pos] = 0;
}

#[cfg(windows)]
pub use imp::Tray;

#[cfg(windows)]
mod imp {
    use super::TrayCommand;
    use std::{cell::RefCell, marker::PhantomData, rc::Rc};
    use windows::{
        core::{w, HSTRING, PCWSTR},
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Shell::{
                    Shell_NotifyIconW, NIF_ICON, NIF_MESSAGE, NIF_TIP, NIM_ADD, NIM_DELETE,
                    NOTIFYICONDATAW,
                },
                WindowsAndMessaging::{
                    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
                    DestroyMenu, DestroyWindow, GetCursorPos, GetSystemMetrics, LoadImageW,
                    PostMessageW, RegisterClassW, RegisterWindowMessageW, SetForegroundWindow,
                    SetMenuDefaultItem, TrackPopupMenu, HICON, IMAGE_ICON, LR_DEFAULTCOLOR,
                    MF_SEPARATOR, MF_STRING, SM_CXSMICON, SM_CYSMICON, TPM_BOTTOMALIGN,
                    TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON, WM_APP, WM_ENDSESSION,
                    WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASSW, WS_EX_TOOLWINDOW, WS_POPUP,
                },
            },
        },
    };

    /// The message the icon's clicks arrive with.
    const CALLBACK: u32 = WM_APP + 41;
    const ICON_ID: u32 = 1;
    const ITEM_OPEN: usize = 1;
    const ITEM_EXIT: usize = 2;

    struct State {
        hwnd: HWND,
        icon: HICON,
        tooltip: String,
        open: String,
        exit: String,
        /// Sent to every top-level window when Explorer (re)starts: the
        /// icon is added again then, or it would be gone for good.
        taskbar_created: u32,
        notify: Rc<dyn Fn(TrayCommand)>,
    }

    thread_local! {
        // The window procedure is called on the UI thread, which owns the
        // icon: what it needs is kept here.
        static STATE: RefCell<Option<State>> = const { RefCell::new(None) };
    }

    /// The icon, while it is shown. Removed when dropped.
    pub struct Tray {
        // Owned by the UI thread that made it.
        _thread: PhantomData<*const ()>,
    }

    impl Tray {
        /// Shows the icon; `notify` is told what the user asks of it (on the
        /// UI thread, from within the message loop: it should only post).
        /// `None` when the system has no notification area to show it in.
        pub fn create(
            tooltip: &str,
            (open, exit): (&str, &str),
            notify: impl Fn(TrayCommand) + 'static,
        ) -> Option<Tray> {
            if STATE.with(|state| state.borrow().is_some()) {
                return None;
            }
            // SAFETY: plain Win32 calls with valid arguments; the window
            // class names a procedure that lives as long as the program.
            unsafe {
                let module = GetModuleHandleW(None).ok()?;
                let instance = HINSTANCE(module.0);
                let class = w!("VelocityTrayWindow");
                let wc = WNDCLASSW {
                    lpfnWndProc: Some(wndproc),
                    hInstance: instance,
                    lpszClassName: class,
                    ..Default::default()
                };
                // 0 when the class is there already (the icon was turned
                // off and on again): that one is the same.
                RegisterClassW(&wc);
                // A window of its own, never shown, to receive the clicks:
                // not a message-only one, which would miss TaskbarCreated.
                let hwnd = CreateWindowExW(
                    WS_EX_TOOLWINDOW,
                    class,
                    w!("Velocity"),
                    WS_POPUP,
                    0,
                    0,
                    0,
                    0,
                    None,
                    None,
                    Some(instance),
                    None,
                )
                .ok()?;
                // The program's own icon (resource 1, as the windows use).
                let icon = LoadImageW(
                    Some(instance),
                    PCWSTR(1 as _),
                    IMAGE_ICON,
                    GetSystemMetrics(SM_CXSMICON),
                    GetSystemMetrics(SM_CYSMICON),
                    LR_DEFAULTCOLOR,
                )
                .map(|handle| HICON(handle.0))
                .unwrap_or_default();
                let taskbar_created = RegisterWindowMessageW(w!("TaskbarCreated"));
                STATE.with(|state| {
                    *state.borrow_mut() = Some(State {
                        hwnd,
                        icon,
                        tooltip: tooltip.to_string(),
                        open: open.to_string(),
                        exit: exit.to_string(),
                        taskbar_created,
                        notify: Rc::new(notify),
                    })
                });
                let tray = Tray {
                    _thread: PhantomData,
                };
                if !add_icon() {
                    // Dropping it removes the window and the state.
                    tracing::warn!("the notification area did not take the icon");
                    return None;
                }
                Some(tray)
            }
        }

        /// The menu's items in another language.
        pub fn set_labels(&self, (open, exit): (&str, &str)) {
            STATE.with(|state| {
                if let Some(state) = state.borrow_mut().as_mut() {
                    if state.open != open {
                        state.open.clear();
                        state.open.push_str(open);
                    }
                    if state.exit != exit {
                        state.exit.clear();
                        state.exit.push_str(exit);
                    }
                }
            });
        }
    }

    impl Drop for Tray {
        fn drop(&mut self) {
            // Taken out first: destroying the window calls its procedure.
            let Some(state) = STATE.with(|state| state.borrow_mut().take()) else {
                return;
            };
            let data = icon_data(&state);
            // SAFETY: the window and the icon were made by `create` and are
            // released once, here.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &data);
                let _ = DestroyWindow(state.hwnd);
                if !state.icon.is_invalid() {
                    let _ = DestroyIcon(state.icon);
                }
            }
        }
    }

    fn icon_data(state: &State) -> NOTIFYICONDATAW {
        let mut data = NOTIFYICONDATAW {
            cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: state.hwnd,
            uID: ICON_ID,
            uFlags: NIF_ICON | NIF_MESSAGE | NIF_TIP,
            uCallbackMessage: CALLBACK,
            hIcon: state.icon,
            ..Default::default()
        };
        super::copy_tooltip_utf16(&mut data.szTip, &state.tooltip);
        data
    }

    fn add_icon() -> bool {
        let Some(data) = STATE.with(|state| state.borrow().as_ref().map(icon_data)) else {
            return false;
        };
        // SAFETY: `data` is a complete NOTIFYICONDATAW for our window.
        unsafe { Shell_NotifyIconW(NIM_ADD, &data).as_bool() }
    }

    fn notify(command: TrayCommand) {
        // Called without the state borrowed: what it does may drop the icon.
        let notify = STATE.with(|state| state.borrow().as_ref().map(|s| s.notify.clone()));
        if let Some(notify) = notify {
            notify(command);
        }
    }

    fn show_menu(hwnd: HWND) {
        let Some((open, exit)) = STATE.with(|state| {
            state.borrow().as_ref().map(|s| {
                (
                    HSTRING::from(s.open.as_str()),
                    HSTRING::from(s.exit.as_str()),
                )
            })
        }) else {
            return;
        };
        // SAFETY: a menu made, shown and destroyed here, for our window.
        let chosen = unsafe {
            let Ok(menu) = CreatePopupMenu() else {
                return;
            };
            let _ = AppendMenuW(menu, MF_STRING, ITEM_OPEN, &open);
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_STRING, ITEM_EXIT, &exit);
            let _ = SetMenuDefaultItem(menu, ITEM_OPEN as u32, 0);
            let mut point = POINT::default();
            let _ = GetCursorPos(&mut point);
            // Without it the menu does not close when clicked away from.
            let _ = SetForegroundWindow(hwnd);
            let chosen = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON | TPM_BOTTOMALIGN,
                point.x,
                point.y,
                None,
                hwnd,
                None,
            );
            let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            let _ = DestroyMenu(menu);
            chosen.0 as usize
        };
        match chosen {
            ITEM_OPEN => notify(TrayCommand::Show),
            ITEM_EXIT => notify(TrayCommand::Quit),
            _ => {}
        }
    }

    unsafe extern "system" fn wndproc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_ENDSESSION && wparam.0 != 0 {
            notify(TrayCommand::Shutdown);
            return LRESULT(0);
        }
        if msg == CALLBACK {
            match lparam.0 as u32 {
                WM_LBUTTONUP => notify(TrayCommand::Show),
                WM_RBUTTONUP => show_menu(hwnd),
                _ => {}
            }
            return LRESULT(0);
        }
        let restarted = msg != 0
            && STATE.with(|state| {
                state
                    .borrow()
                    .as_ref()
                    .is_some_and(|s| s.taskbar_created == msg)
            });
        if restarted {
            add_icon();
            return LRESULT(0);
        }
        // SAFETY: the default procedure for our own window.
        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }
}

/// Without a notification area to use, there is no icon.
#[cfg(not(windows))]
pub struct Tray;

#[cfg(not(windows))]
impl Tray {
    pub fn create(
        _tooltip: &str,
        _labels: (&str, &str),
        _notify: impl Fn(TrayCommand) + 'static,
    ) -> Option<Tray> {
        None
    }

    pub fn set_labels(&self, _labels: (&str, &str)) {}
}

#[cfg(test)]
mod tests {
    use super::{copy_tooltip_utf16, labels};

    #[test]
    fn the_menu_speaks_the_browser_language() {
        assert_eq!(labels("ru"), ("Открыть Velocity", "Выйти"));
        assert_eq!(labels("uk"), ("Відкрити Velocity", "Вийти"));
        assert_eq!(labels("en"), ("Open Velocity", "Exit"));
        // Anything else is English, as the browser's own pages are.
        assert_eq!(labels("de"), labels("en"));
    }

    #[test]
    fn tooltip_copy_never_splits_utf16_surrogate_pairs() {
        let mut buf = [1u16; 128];
        // 126 ASCII units + 1 emoji (2 UTF-16 units) would exceed 127; emoji must be omitted.
        let text = format!("{}😀", "a".repeat(126));
        copy_tooltip_utf16(&mut buf, &text);
        assert_eq!(&buf[..126], &[b'a' as u16; 126]);
        assert_eq!(buf[126], 0);
        // 125 ASCII units + 1 emoji fits exactly in 127 units + NUL.
        let exact = format!("{}😀", "b".repeat(125));
        copy_tooltip_utf16(&mut buf, &exact);
        assert_eq!(buf[127], 0);
        assert_eq!(String::from_utf16(&buf[..127]).unwrap(), exact);
    }

    #[test]
    fn tooltip_copy_handles_empty_cyrillic_and_all_emoji_boundaries() {
        let mut buf = [0xFFFFu16; 128];
        copy_tooltip_utf16(&mut buf, "");
        assert_eq!(buf[0], 0);

        let cyr = "ж".repeat(130);
        copy_tooltip_utf16(&mut buf, &cyr);
        assert_eq!(buf[127], 0);
        assert_eq!(String::from_utf16(&buf[..127]).unwrap(), "ж".repeat(127));

        let emojis = "🚀".repeat(80);
        copy_tooltip_utf16(&mut buf, &emojis);
        assert_eq!(buf[126], 0);
        assert_eq!(String::from_utf16(&buf[..126]).unwrap(), "🚀".repeat(63));

        assert_eq!(labels(""), labels("en"));
        assert_eq!(labels("RU"), labels("en"));
    }
}
