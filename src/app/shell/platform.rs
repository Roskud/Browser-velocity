//! Small platform services: opening files, message boxes, relaunching.

use std::{io, path::Path, process::Command};

/// Opens a file with its default application.
///
/// Only called for finished downloads after the download open policy has
/// approved the file (see `downloads::open_decision`).
pub fn open_path(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        shell_execute(path, None)
    }
    #[cfg(not(windows))]
    {
        Command::new("xdg-open").arg(path).spawn().map(|_| ())
    }
}

/// Opens the folder containing `path` with the file selected.
pub fn show_in_folder(path: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        // `explorer /select,<path>`: the path is passed as one argument, so a
        // crafted file name cannot add switches.
        let mut argument = std::ffi::OsString::from("/select,");
        argument.push(path.as_os_str());
        Command::new("explorer.exe")
            .arg(argument)
            .spawn()
            .map(|_| ())
    }
    #[cfg(not(windows))]
    {
        let folder = path.parent().unwrap_or(path);
        Command::new("xdg-open").arg(folder).spawn().map(|_| ())
    }
}

/// Opens a web address in the system's default browser (used only for the
/// WebView2 Runtime download page when the runtime is missing).
pub fn open_external_url(url: &str) -> io::Result<()> {
    if !url.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only https URLs are opened externally",
        ));
    }
    #[cfg(windows)]
    {
        shell_execute(Path::new(url), None)
    }
    #[cfg(not(windows))]
    {
        Command::new("xdg-open").arg(url).spawn().map(|_| ())
    }
}

#[cfg(windows)]
fn shell_execute(target: &Path, parameters: Option<&str>) -> io::Result<()> {
    use windows::{
        core::{HSTRING, PCWSTR},
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    let target = HSTRING::from(target.as_os_str());
    let parameters = parameters.map(HSTRING::from);
    // SAFETY: all strings are valid, NUL-terminated wide strings that outlive
    // the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &target,
            parameters
                .as_ref()
                .map(|p| PCWSTR(p.as_ptr()))
                .unwrap_or(PCWSTR::null()),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    // ShellExecute reports success with a value greater than 32.
    if result.0 as isize > 32 {
        Ok(())
    } else {
        Err(io::Error::other(format!(
            "ShellExecute failed ({})",
            result.0 as isize
        )))
    }
}

/// Shows a blocking message box (start-up failures, before any window exists).
pub fn message_box(title: &str, text: &str, ask: bool) -> bool {
    #[cfg(windows)]
    {
        use windows::{
            core::HSTRING,
            Win32::UI::WindowsAndMessaging::{
                MessageBoxW, IDYES, MB_ICONERROR, MB_ICONQUESTION, MB_OK, MB_YESNO,
            },
        };
        let style = if ask {
            MB_YESNO | MB_ICONQUESTION
        } else {
            MB_OK | MB_ICONERROR
        };
        // SAFETY: both strings are valid for the duration of the call.
        let answer =
            unsafe { MessageBoxW(None, &HSTRING::from(text), &HSTRING::from(title), style) };
        answer == IDYES
    }
    #[cfg(not(windows))]
    {
        eprintln!("{title}: {text}");
        let _ = ask;
        false
    }
}

/// Starts another instance of the browser with the given arguments.
pub fn spawn_self(args: &[String]) -> io::Result<()> {
    let exe = std::env::current_exe()?;
    Command::new(exe).args(args).spawn().map(|_| ())
}

/// Waits (bounded) for a process to exit; used by a relaunched instance so it
/// does not race the instance it replaces.
pub fn wait_for_process_exit(pid: u32, timeout: std::time::Duration) {
    let deadline = std::time::Instant::now() + timeout;
    while std::time::Instant::now() < deadline {
        if !process_exists(pid) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

#[cfg(windows)]
fn process_exists(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, WAIT_TIMEOUT},
        System::Threading::{OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE},
    };
    // SAFETY: the handle is closed before returning.
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(handle) => {
                let running = WaitForSingleObject(handle, 0) == WAIT_TIMEOUT;
                let _ = CloseHandle(handle);
                running
            }
            Err(_) => false,
        }
    }
}

#[cfg(not(windows))]
fn process_exists(pid: u32) -> bool {
    Path::new(&format!("/proc/{pid}")).exists()
}

/// Operating system description for the About page.
pub fn os_description() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::System::SystemInformation::{GetVersionExW, OSVERSIONINFOW};
        let mut info = OSVERSIONINFOW {
            dwOSVersionInfoSize: std::mem::size_of::<OSVERSIONINFOW>() as u32,
            ..Default::default()
        };
        // SAFETY: the structure is initialized with its size as required.
        #[allow(deprecated)]
        let ok = unsafe { GetVersionExW(&mut info) }.is_ok();
        if ok {
            // The application manifest declares Windows 10/11 support, so the
            // real version is reported.
            let name = if info.dwBuildNumber >= 22000 {
                "Windows 11"
            } else {
                "Windows 10"
            };
            format!("{name} (build {})", info.dwBuildNumber)
        } else {
            "Windows".to_string()
        }
    }
    #[cfg(not(windows))]
    {
        format!("{} (development shell)", std::env::consts::OS)
    }
}

/// Facts about the session the process runs in, for diagnostics: whether
/// there is an interactive desktop at all decides whether a web engine can
/// show anything.
pub fn session_facts() -> serde_json::Value {
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::{CloseHandle, HANDLE},
            Security::{GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY},
            System::{
                RemoteDesktop::ProcessIdToSessionId,
                StationsAndDesktops::{
                    GetProcessWindowStation, GetUserObjectInformationW, UOI_FLAGS, USEROBJECTFLAGS,
                },
                Threading::{GetCurrentProcess, GetCurrentProcessId, OpenProcessToken},
            },
        };
        let mut session = u32::MAX;
        // SAFETY: out-parameter is a valid u32.
        let has_session =
            unsafe { ProcessIdToSessionId(GetCurrentProcessId(), &mut session) }.is_ok();
        // WSF_VISIBLE: the window station has visible display surfaces.
        let mut flags = USEROBJECTFLAGS::default();
        // SAFETY: the buffer is a correctly sized USEROBJECTFLAGS.
        let interactive = unsafe {
            GetProcessWindowStation().ok().and_then(|station| {
                GetUserObjectInformationW(
                    HANDLE(station.0),
                    UOI_FLAGS,
                    Some(&mut flags as *mut _ as *mut _),
                    std::mem::size_of::<USEROBJECTFLAGS>() as u32,
                    None,
                )
                .ok()
            })
        }
        .map(|()| flags.dwFlags & 0x0001 != 0);
        let mut elevated = None;
        // SAFETY: the token handle is closed after use; the buffer is a
        // correctly sized TOKEN_ELEVATION.
        unsafe {
            let mut token = HANDLE::default();
            if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token).is_ok() {
                let mut elevation = TOKEN_ELEVATION::default();
                let mut returned = 0u32;
                if GetTokenInformation(
                    token,
                    TokenElevation,
                    Some(&mut elevation as *mut _ as *mut _),
                    std::mem::size_of::<TOKEN_ELEVATION>() as u32,
                    &mut returned,
                )
                .is_ok()
                {
                    elevated = Some(elevation.TokenIsElevated != 0);
                }
                let _ = CloseHandle(token);
            }
        }
        serde_json::json!({
            "session_id": has_session.then_some(session),
            "interactive_window_station": interactive,
            "elevated": elevated,
        })
    }
    #[cfg(not(windows))]
    {
        serde_json::json!({
            "display": std::env::var("DISPLAY").ok(),
            "wayland_display": std::env::var("WAYLAND_DISPLAY").ok(),
        })
    }
}
