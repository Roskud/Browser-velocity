extern crate webview2_com_sys;
pub use webview2_com_sys::Microsoft;

#[macro_use]
extern crate webview2_com_macros;

mod callback;
mod options;
mod pwstr;

use std::{
    fmt,
    sync::mpsc,
    time::{Duration, Instant},
};

use windows::{
    core::HRESULT,
    Win32::UI::WindowsAndMessaging::{self, MSG},
};

pub use callback::*;
pub use options::*;
pub use pwstr::*;

#[derive(Debug)]
pub enum Error {
    WindowsError(windows::core::Error),
    CallbackError(String),
    TaskCanceled,
    SendError,
}

impl std::error::Error for Error {}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter) -> fmt::Result {
        write!(f, "{self:?}")
    }
}

impl From<windows::core::Error> for Error {
    fn from(err: windows::core::Error) -> Self {
        Self::WindowsError(err)
    }
}

impl From<HRESULT> for Error {
    fn from(err: HRESULT) -> Self {
        Self::WindowsError(windows::core::Error::from(err))
    }
}

pub type Result<T> = std::result::Result<T, Error>;

/// The WebView2 threading model runs everything on the UI thread, including callbacks which it triggers
/// with `PostMessage`, and we're using this here because it's waiting for some async operations in WebView2
/// to finish before starting the main message loop. As long as there are no pending results in `rx`, it
/// will pump Window messages and check for a result after each message is dispatched.
///
/// Results sent from another thread are seen within `POLL` even without a message to wake the loop.
///
/// Velocity's change (see VELOCITY.md): the published loop waited in `GetMessageA` with no limit.
/// `WM_TIMER` is only made when nothing else is waiting, and while a visible window keeps asking to be
/// painted (tao does that while it buffers events, which it does during this very wait) such a loop never
/// gets one, so work WebView2 runs off timers waited as long as the painting went on. This loop takes timer
/// messages first on every round, dispatches the rest in bounded batches, and gives up after `WAIT_LIMIT`.
pub fn wait_with_pump<T>(rx: mpsc::Receiver<T>) -> Result<T> {
    let deadline = Instant::now() + WAIT_LIMIT;
    let mut msg = MSG::default();

    loop {
        if let Ok(result) = rx.try_recv() {
            return Ok(result);
        }
        let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
            // HRESULT_FROM_WIN32(ERROR_TIMEOUT): the caller fails as it would on any other error.
            return Err(Error::WindowsError(windows::core::Error::from(HRESULT(
                0x8007_05B4_u32 as i32,
            ))));
        };
        let wait_ms = remaining.min(POLL).as_millis() as u32;

        unsafe {
            let _ = WindowsAndMessaging::MsgWaitForMultipleObjectsEx(
                None,
                wait_ms,
                WindowsAndMessaging::QS_ALLINPUT,
                WindowsAndMessaging::MWMO_INPUTAVAILABLE,
            );
            while WindowsAndMessaging::PeekMessageW(
                &mut msg,
                None,
                WindowsAndMessaging::WM_TIMER,
                WindowsAndMessaging::WM_TIMER,
                WindowsAndMessaging::PM_REMOVE,
            )
            .as_bool()
            {
                WindowsAndMessaging::DispatchMessageW(&msg);
            }
            // A bounded batch, so a stream of paint requests cannot keep the loop from looking at the
            // result, the timers and the deadline again.
            for _ in 0..BATCH {
                if !WindowsAndMessaging::PeekMessageW(
                    &mut msg,
                    None,
                    0,
                    0,
                    WindowsAndMessaging::PM_REMOVE,
                )
                .as_bool()
                {
                    break;
                }
                if msg.message == WindowsAndMessaging::WM_QUIT {
                    // Not this loop's to swallow: the main loop has to see it too.
                    WindowsAndMessaging::PostQuitMessage(msg.wParam.0 as i32);
                    return Err(Error::TaskCanceled);
                }
                let _ = WindowsAndMessaging::TranslateMessage(&msg);
                WindowsAndMessaging::DispatchMessageW(&msg);
            }
        }
    }
}

/// How long `wait_with_pump` waits for WebView2 before it gives up. A cold start of the engine on a slow
/// disk takes seconds; this is far beyond it.
const WAIT_LIMIT: Duration = Duration::from_secs(60);
/// How long one round waits for a message before it looks at the result again.
const POLL: Duration = Duration::from_millis(50);
/// Messages dispatched in one round.
const BATCH: usize = 64;
