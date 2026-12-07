//! What the browser asks of Windows about its views and processes,
//! whatever the engine.

/// What the engine has of the settings of an extension's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopupSettings {
    /// What it paints behind a page that paints no background.
    pub background: (u8, u8, u8, u8),
    /// Its page may declare drag regions of the window.
    pub drag_regions: bool,
    pub general_autofill: bool,
    pub password_autosave: bool,
}

/// Where a view is: its rectangle `(x, y, width, height)` in its parent's
/// client area, and whether it is the topmost of the parent's child windows
/// at its middle (nothing of the browser's covers it there), in physical
/// pixels.
pub type Placement = ((i32, i32, i32, i32), bool);

/// A view's outer rectangle `(x, y, width, height)` and its parent's client
/// size `(width, height)`, in physical pixels.
pub type Geometry = ((i32, i32, i32, i32), (i32, i32));

/// Ends a process at once. The self-test's stand-in for the engine's browser
/// process crashing.
pub fn terminate_process(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE},
    };
    // SAFETY: the handle is opened, used and closed here.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ended = TerminateProcess(handle, 1).is_ok();
        let _ = CloseHandle(handle);
        ended
    }
}
