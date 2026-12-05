//! Small platform services: opening files, message boxes, relaunching.

use std::{io, path::Path, process::Command, time::Duration};

/// Opens a file or a folder with its default application, and tells `done`
/// whether the system did - from the shell's own thread, once it has
/// answered (see [`on_shell_thread`]): the caller does not wait.
///
/// Only called for finished downloads after the download open policy has
/// approved the file (see `downloads::open_decision`), and for the folder
/// downloads are saved to.
pub fn open_path(path: &Path, done: impl FnOnce(io::Result<()>) + Send + 'static) {
    let path = path.to_path_buf();
    on_shell_thread(move || open_now(&path), done);
}

/// How long the browser waits, before it exits, for the shell to start the
/// browser that shows a web address (see [`open_external_url`]): long enough
/// for a slow shell, short enough that one that hangs does not keep a
/// process without a window alive for long. A limit chosen, not measured.
const EXTERNAL_OPEN_LIMIT: Duration = Duration::from_secs(10);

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
/// WebView2 Runtime download page when the runtime is missing). Returns once
/// the shell has started what shows the page, or after
/// [`EXTERNAL_OPEN_LIMIT`] at the latest: the process exits right after,
/// and a shell still at work would end with it, the page never shown.
pub fn open_external_url(url: &str) -> io::Result<()> {
    if !url.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "only https URLs are opened externally",
        ));
    }
    let url = url.to_string();
    wait_for_shell(move || open_url_now(&url), EXTERNAL_OPEN_LIMIT)
}

/// Starts the application registered for the scheme of `url` (`tg:`,
/// `opengate:` ...), on the shell's own thread, and tells `done` whether the
/// system did. Only called after the user agreed (or agreed for the site
/// before) and the external-protocol policy let the address through.
pub fn launch_protocol(url: &str, done: impl FnOnce(io::Result<()>) + Send + 'static) {
    let url = url.to_string();
    on_shell_thread(move || open_url_now(&url), done);
}

/// Closes the applications that hold any of `files` open, through the
/// Windows Restart Manager - the way installers ask running programs to let
/// go of their files. Each is asked to close as at the end of a Windows
/// session (a browser saves its tabs then); one that does not answer in
/// time is ended. Returns the names of the applications that were closed.
/// Called only when the user pressed the button that says so.
#[cfg(windows)]
pub fn close_file_holders(files: &[std::path::PathBuf]) -> io::Result<Vec<String>> {
    use windows::{
        core::{PCWSTR, PWSTR},
        Win32::{
            Foundation::{ERROR_MORE_DATA, ERROR_SUCCESS},
            System::RestartManager::{
                RmEndSession, RmForceShutdown, RmGetList, RmRegisterResources, RmShutdown,
                RmStartSession, CCH_RM_SESSION_KEY, RM_PROCESS_INFO, RM_UNIQUE_PROCESS,
            },
        },
    };
    let fail = |what: &str, code: u32| io::Error::other(format!("{what} failed ({code})"));
    let wide: Vec<Vec<u16>> = files
        .iter()
        .filter(|path| path.exists())
        .map(|path| {
            use std::os::windows::ffi::OsStrExt;
            path.as_os_str().encode_wide().chain(Some(0)).collect()
        })
        .collect();
    if wide.is_empty() {
        return Ok(Vec::new());
    }
    let names: Vec<PCWSTR> = wide.iter().map(|w| PCWSTR(w.as_ptr())).collect();
    let mut session = 0u32;
    let mut key = [0u16; CCH_RM_SESSION_KEY as usize + 1];
    // SAFETY: the key buffer has the documented size; the session is ended
    // below on every path.
    let started = unsafe { RmStartSession(&mut session, None, PWSTR(key.as_mut_ptr())) };
    if started != ERROR_SUCCESS {
        return Err(fail("RmStartSession", started.0));
    }
    let result = (|| {
        // SAFETY: the names point into `wide`, which outlives the call.
        let registered = unsafe { RmRegisterResources(session, Some(&names), None, None) };
        if registered != ERROR_SUCCESS {
            return Err(fail("RmRegisterResources", registered.0));
        }
        let mut needed = 0u32;
        let mut count = 0u32;
        let mut reasons = 0u32;
        let mut list: Vec<RM_PROCESS_INFO> = Vec::new();
        for _ in 0..3 {
            list.resize(count.max(needed) as usize, RM_PROCESS_INFO::default());
            count = list.len() as u32;
            // SAFETY: `list` holds `count` entries for the call to fill.
            let listed = unsafe {
                RmGetList(
                    session,
                    &mut needed,
                    &mut count,
                    (!list.is_empty()).then_some(list.as_mut_ptr()),
                    &mut reasons,
                )
            };
            if listed == ERROR_SUCCESS {
                list.truncate(count as usize);
                break;
            }
            if listed != ERROR_MORE_DATA {
                return Err(fail("RmGetList", listed.0));
            }
        }
        let mut apps: Vec<String> = list
            .iter()
            .map(|info| {
                let end = info
                    .strAppName
                    .iter()
                    .position(|&c| c == 0)
                    .unwrap_or(info.strAppName.len());
                String::from_utf16_lossy(&info.strAppName[..end])
            })
            .filter(|name| !name.is_empty())
            .collect();
        apps.sort();
        apps.dedup();
        if list.is_empty() {
            return Ok(apps);
        }
        // The file is often held by a helper process of the browser (its
        // network service). Ending only that one would not help - the
        // browser starts it again - so the browser itself, the topmost
        // process of the same program above it, is closed as well.
        let table = crate::performance::engine::process_table();
        let exe_of = |pid: u32| table.iter().find(|(p, _, _)| *p == pid);
        let mut roots: Vec<u32> = Vec::new();
        for info in &list {
            let mut pid = info.Process.dwProcessId;
            for _ in 0..16 {
                let Some((_, parent, exe)) = exe_of(pid) else {
                    break;
                };
                match exe_of(*parent) {
                    Some((_, _, parent_exe)) if parent_exe.eq_ignore_ascii_case(exe) => {
                        pid = *parent
                    }
                    _ => break,
                }
            }
            if !roots.contains(&pid) && !list.iter().any(|i| i.Process.dwProcessId == pid) {
                roots.push(pid);
            }
        }
        let extra: Vec<RM_UNIQUE_PROCESS> =
            roots.into_iter().filter_map(process_identity).collect();
        if !extra.is_empty() {
            // SAFETY: `extra` outlives the call.
            let _ = unsafe { RmRegisterResources(session, None, Some(&extra), None) };
        }
        // SAFETY: a session of this thread, no progress callback.
        let shut = unsafe { RmShutdown(session, RmForceShutdown.0 as u32, None) };
        if shut != ERROR_SUCCESS {
            return Err(fail("RmShutdown", shut.0));
        }
        Ok(apps)
    })();
    // SAFETY: the session started above.
    unsafe {
        let _ = RmEndSession(session);
    }
    result
}

/// What the Restart Manager knows a running process by: its id and when it
/// started (an id alone may have been reused).
#[cfg(windows)]
fn process_identity(pid: u32) -> Option<windows::Win32::System::RestartManager::RM_UNIQUE_PROCESS> {
    use windows::Win32::{
        Foundation::{CloseHandle, FILETIME},
        System::{
            RestartManager::RM_UNIQUE_PROCESS,
            Threading::{GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    // SAFETY: the handle is closed before returning; the times are written
    // into locals.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let (mut created, mut exited, mut kernel, mut user) = (
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
            FILETIME::default(),
        );
        let times = GetProcessTimes(handle, &mut created, &mut exited, &mut kernel, &mut user);
        let _ = CloseHandle(handle);
        times.ok()?;
        Some(RM_UNIQUE_PROCESS {
            dwProcessId: pid,
            ProcessStartTime: created,
        })
    }
}

#[cfg(not(windows))]
pub fn close_file_holders(_files: &[std::path::PathBuf]) -> io::Result<Vec<String>> {
    Ok(Vec::new())
}

/// Registers this copy of the browser as one Windows can make the default
/// (see `app::default_browser`), then opens the page of Windows Settings
/// where the user does that - an application cannot do it itself. Tells
/// `done`, from the shell's own thread (see [`on_shell_thread`]), whether
/// both worked: the caller does not wait.
pub fn make_default_browser(done: impl FnOnce(io::Result<()>) + Send + 'static) {
    on_shell_thread(
        || {
            crate::app::default_browser::register()?;
            open_url_now(crate::app::default_browser::SETTINGS_URI)
        },
        done,
    );
}

/// Asks Windows whether Velocity is the default browser (see
/// `app::default_browser::is_default`) on the shell's own thread, prepared
/// for COM as the shell's association functions want, and hands the answer
/// to `done` there. `None` when that cannot be told.
pub fn ask_default_browser(done: impl FnOnce(Option<bool>) + Send + 'static) {
    let answer = std::sync::Arc::new(std::sync::Mutex::new(None));
    let found = answer.clone();
    on_shell_thread(
        move || {
            let is_default = crate::app::default_browser::is_default();
            if let Ok(mut slot) = found.lock() {
                *slot = is_default;
            }
            Ok(())
        },
        move |_| done(answer.lock().ok().and_then(|slot| *slot)),
    );
}

/// Runs `work` on a thread of its own and hands its outcome to `done` there.
/// The shell returns only once its own windows for a file (a security
/// warning for a file from the internet, a choice of application) are
/// answered, so no thread anything else waits for may be the one to call
/// it; on Windows the thread is prepared for COM, as the shell wants. When
/// no thread can be started, `done` is told so at once.
fn on_shell_thread(
    work: impl FnOnce() -> io::Result<()> + Send + 'static,
    done: impl FnOnce(io::Result<()>) + Send + 'static,
) {
    // The thread is given its work once it runs: if it cannot be started,
    // `done` is still here to be told.
    let (give, take) = std::sync::mpsc::channel::<Box<dyn FnOnce() + Send>>();
    let started = std::thread::Builder::new()
        .name("velocity-shell-open".into())
        .spawn(move || {
            if let Ok(job) = take.recv() {
                with_com(job);
            }
        });
    match started {
        Ok(_) => {
            if give.send(Box::new(move || done(work()))).is_err() {
                tracing::warn!("the shell's thread ended before it was given its work");
            }
        }
        Err(err) => done(Err(err)),
    }
}

/// Runs `work` on the shell's thread (see [`on_shell_thread`]) and waits for
/// its outcome, `limit` at the most.
fn wait_for_shell(
    work: impl FnOnce() -> io::Result<()> + Send + 'static,
    limit: Duration,
) -> io::Result<()> {
    let (tell, told) = std::sync::mpsc::channel();
    on_shell_thread(work, move |outcome| {
        let _ = tell.send(outcome);
    });
    match told.recv_timeout(limit) {
        Ok(outcome) => outcome,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(io::Error::new(
            io::ErrorKind::TimedOut,
            "the shell did not answer in time",
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => Err(io::Error::other(
            "the shell's thread ended without an answer",
        )),
    }
}

/// Runs `job` with COM prepared for the thread, and released after.
#[cfg(windows)]
fn with_com(job: Box<dyn FnOnce() + Send>) {
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    // SAFETY: COM is prepared for this thread and released by it.
    let prepared =
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }.is_ok();
    job();
    if prepared {
        // SAFETY: pairs the successful CoInitializeEx above.
        unsafe { CoUninitialize() };
    }
}

#[cfg(not(windows))]
fn with_com(job: Box<dyn FnOnce() + Send>) {
    job();
}

/// Turns what `ShellExecuteW` returned into a result: it reports success
/// with a value greater than 32, and what went wrong with one of 32 or
/// less - 2 and 3 are a file and a folder that are not there (the page says
/// so in its own words).
#[cfg_attr(not(windows), allow(dead_code))]
fn shell_execute_outcome(code: isize) -> io::Result<()> {
    match code {
        code if code > 32 => Ok(()),
        code @ (2 | 3) => Err(io::Error::new(
            io::ErrorKind::NotFound,
            format!("ShellExecute found nothing to open ({code})"),
        )),
        code => Err(io::Error::other(format!("ShellExecute failed ({code})"))),
    }
}

/// Hands a file or folder to the shell, on a thread prepared for COM.
#[cfg(windows)]
fn open_now(target: &Path) -> io::Result<()> {
    use windows::{
        core::{HSTRING, PCWSTR},
        Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWNORMAL},
    };
    let target = HSTRING::from(target.as_os_str());
    // SAFETY: all strings are valid, NUL-terminated wide strings that outlive
    // the call.
    let result = unsafe {
        ShellExecuteW(
            None,
            &HSTRING::from("open"),
            &target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    shell_execute_outcome(result.0 as isize)
}

#[cfg(not(windows))]
fn open_now(target: &Path) -> io::Result<()> {
    xdg_open(target.as_os_str())
}

/// Hands a web address to the shell, on a thread prepared for COM, and
/// waits until the shell has done all it does for it
/// (`SEE_MASK_NOASYNC`): the way documented for a caller that exits right
/// after. The shell shows no message of its own (`SEE_MASK_FLAG_NO_UI`):
/// the process may end while one is open; the caller says what went wrong.
#[cfg(windows)]
fn open_url_now(url: &str) -> io::Result<()> {
    use windows::{
        core::{w, HSTRING, PCWSTR},
        Win32::UI::{
            Shell::{ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    };
    let file = HSTRING::from(url);
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        lpVerb: w!("open"),
        lpFile: PCWSTR(file.as_ptr()),
        nShow: SW_SHOWNORMAL.0,
        ..Default::default()
    };
    // SAFETY: the structure is initialized with its size, and the strings it
    // points to outlive the call.
    unsafe { ShellExecuteExW(&mut info) }.map_err(|err| io::Error::other(err.to_string()))
}

#[cfg(not(windows))]
fn open_url_now(url: &str) -> io::Result<()> {
    xdg_open(std::ffi::OsStr::new(url))
}

/// Starts `xdg-open` for a file, folder or address (it does the rest in the
/// background, and reports nothing back).
#[cfg(not(windows))]
fn xdg_open(target: &std::ffi::OsStr) -> io::Result<()> {
    Command::new("xdg-open")
        .arg(target)
        .spawn()
        .map(|_| ())
        // Not "not found": that would say the file is missing.
        .map_err(|err| io::Error::other(format!("cannot start xdg-open: {err}")))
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

/// Does the operating system ask applications for a dark look?
///
/// Windows keeps the user's choice ("choose your app mode") in the registry;
/// a missing value means the light look every Windows before that setting
/// had. Elsewhere the browser's own dark default stands in.
#[cfg(windows)]
pub fn system_prefers_dark() -> bool {
    use windows::{
        core::w,
        Win32::System::Registry::{RegGetValueW, HKEY_CURRENT_USER, RRF_RT_REG_DWORD},
    };
    let mut light: u32 = 1;
    let mut size = std::mem::size_of::<u32>() as u32;
    // SAFETY: `light` and `size` outlive the call and describe a buffer of
    // exactly the size passed.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!("Software\\Microsoft\\Windows\\CurrentVersion\\Themes\\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some(std::ptr::from_mut(&mut light).cast()),
            Some(&mut size),
        )
    };
    status.is_ok() && light == 0
}

/// Does the desktop ask applications for a dark look?
///
/// The desktop's own choice, as the XDG desktop portal gives it (the
/// `color-scheme` setting GNOME, KDE and others keep); without a portal
/// that answers, a GTK theme that is dark. Neither saying so means light.
#[cfg(not(windows))]
pub fn system_prefers_dark() -> bool {
    portal_prefers_dark().unwrap_or_else(gtk_theme_is_dark)
}

/// `Some(true)` for "prefer dark", `Some(false)` for "prefer light", `None`
/// when the portal is not there or has no preference.
#[cfg(not(windows))]
fn portal_prefers_dark() -> Option<bool> {
    use gtk::{
        gio,
        glib::{self, prelude::*},
    };
    let bus = gio::bus_get_sync(gio::BusType::Session, gio::Cancellable::NONE).ok()?;
    let reply = bus
        .call_sync(
            Some("org.freedesktop.portal.Desktop"),
            "/org/freedesktop/portal/desktop",
            "org.freedesktop.portal.Settings",
            "Read",
            Some(&("org.freedesktop.appearance", "color-scheme").to_variant()),
            None,
            gio::DBusCallFlags::NONE,
            500,
            gio::Cancellable::NONE,
        )
        .ok()?;
    // The value comes wrapped in a variant, and older portals wrap it twice.
    let mut value: glib::Variant = reply.child_value(0);
    while let Some(inner) = value.as_variant() {
        value = inner;
    }
    match value.get::<u32>()? {
        1 => Some(true),
        2 => Some(false),
        _ => None,
    }
}

#[cfg(not(windows))]
fn gtk_theme_is_dark() -> bool {
    use gtk::prelude::*;
    gtk::Settings::default().is_some_and(|settings| {
        settings.is_gtk_application_prefer_dark_theme()
            || settings
                .gtk_theme_name()
                .is_some_and(|name| name.to_lowercase().contains("dark"))
    })
}

/// Which marketing name a build number is shown under. The application
/// manifest declares Windows 10/11 support, so the real version is always
/// one of these two, never an older or a future one.
#[cfg_attr(not(windows), allow(dead_code))]
fn windows_name_for_build(build: u32) -> &'static str {
    if build >= 22000 {
        "Windows 11"
    } else {
        "Windows 10"
    }
}

/// The operating system: its name and, where known, its build number. The
/// About page puts the two together in the words of its language.
pub fn os_version() -> (String, Option<u32>) {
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
            (
                windows_name_for_build(info.dwBuildNumber).to_string(),
                Some(info.dwBuildNumber),
            )
        } else {
            ("Windows".to_string(), None)
        }
    }
    #[cfg(not(windows))]
    {
        (std::env::consts::OS.to_string(), None)
    }
}

/// Operating system description for diagnostics (English, for the log).
pub fn os_description() -> String {
    let (name, build) = os_version();
    let shell = if cfg!(windows) {
        ""
    } else {
        " (development shell)"
    };
    match build {
        Some(build) => format!("{name} (build {build}){shell}"),
        None => format!("{name}{shell}"),
    }
}

/// Whether a folder picker is open: one at a time is enough, and a second
/// request (a double click before the first one shows) is refused.
#[cfg(windows)]
static FOLDER_PICKER_OPEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Asks the user for a folder in the system's folder picker, which starts in
/// `start` and belongs to the window `owner` (it stays in front of it, and
/// the window cannot be used meanwhile, as with any dialog of the window).
///
/// The picker runs on a thread of its own, prepared for COM as the shell
/// wants: the window's thread goes on handling its messages and never waits
/// for the user. `done` gets the folder chosen - `None` when the picker was
/// closed without one - on that thread. Elsewhere than on Windows there is no
/// picker: the error is of kind `Unsupported`, and a picker already open
/// gives one of kind `WouldBlock`.
pub fn pick_folder(
    owner: isize,
    start: &Path,
    done: impl FnOnce(io::Result<Option<std::path::PathBuf>>) + Send + 'static,
) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::sync::atomic::Ordering;
        if FOLDER_PICKER_OPEN.swap(true, Ordering::SeqCst) {
            return Err(io::Error::from(io::ErrorKind::WouldBlock));
        }
        let start = start.to_path_buf();
        let spawned = std::thread::Builder::new()
            .name("velocity-folder-picker".into())
            .spawn(move || {
                use windows::Win32::System::Com::{
                    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
                    COINIT_DISABLE_OLE1DDE,
                };
                // SAFETY: COM is prepared for this thread and released by it.
                let prepared = unsafe {
                    CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                }
                .is_ok();
                let picked = pick_folder_now(owner, &start);
                if prepared {
                    // SAFETY: pairs the successful CoInitializeEx above.
                    unsafe { CoUninitialize() };
                }
                FOLDER_PICKER_OPEN.store(false, Ordering::SeqCst);
                done(picked);
            });
        if let Err(err) = spawned {
            FOLDER_PICKER_OPEN.store(false, Ordering::SeqCst);
            return Err(err);
        }
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, start, done);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// The picker itself, on a thread prepared for COM (single-threaded).
#[cfg(windows)]
fn pick_folder_now(owner: isize, start: &Path) -> io::Result<Option<std::path::PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        core::HSTRING,
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
            UI::Shell::{
                FileOpenDialog, IFileOpenDialog, IShellItem, SHCreateItemFromParsingName,
                FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, FOS_PICKFOLDERS, SIGDN_FILESYSPATH,
            },
        },
    };
    let failed = |err: windows::core::Error| io::Error::other(err.to_string());
    // SAFETY: COM objects are used on the thread that created them, which
    // has COM prepared; the string the shell allocates is freed once copied.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
        let options = dialog.GetOptions().map_err(failed)?;
        // Folders only, and only those of the file system: "This PC" or a
        // library has no path to save into.
        dialog
            .SetOptions(options | FOS_PICKFOLDERS | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST)
            .map_err(failed)?;
        // Open where the downloads go now, when that folder is there.
        if let Ok(folder) =
            SHCreateItemFromParsingName::<_, _, IShellItem>(&HSTRING::from(start.as_os_str()), None)
        {
            let _ = dialog.SetFolder(&folder);
        }
        let owner = (owner != 0).then_some(HWND(owner as _));
        match dialog.Show(owner) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(failed(err)),
        }
        let item = dialog.GetResult().map_err(failed)?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(failed)?;
        let path = std::ffi::OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(Some(std::path::PathBuf::from(path)))
    }
}

/// Asks the user where to save a download, in the system's "Save as"
/// dialog of the window `owner`, starting at `suggested` (its folder and
/// file name). Like [`pick_folder`], the dialog runs on a thread of its own
/// and `done` gets the answer there: the path chosen, or `None` when the
/// dialog was closed without one. The dialog itself asks before replacing
/// an existing file. Elsewhere than on Windows the error is of kind
/// `Unsupported`.
pub fn pick_save_path(
    owner: isize,
    suggested: &Path,
    done: impl FnOnce(io::Result<Option<std::path::PathBuf>>) + Send + 'static,
) -> io::Result<()> {
    #[cfg(windows)]
    {
        let suggested = suggested.to_path_buf();
        std::thread::Builder::new()
            .name("velocity-save-dialog".into())
            .spawn(move || {
                use windows::Win32::System::Com::{
                    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
                    COINIT_DISABLE_OLE1DDE,
                };
                // SAFETY: COM is prepared for this thread and released by it.
                let prepared = unsafe {
                    CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                }
                .is_ok();
                let picked = pick_save_path_now(owner, &suggested);
                if prepared {
                    // SAFETY: pairs the successful CoInitializeEx above.
                    unsafe { CoUninitialize() };
                }
                done(picked);
            })?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, suggested, done);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// The "Save as" dialog itself, on a thread prepared for COM.
#[cfg(windows)]
fn pick_save_path_now(owner: isize, suggested: &Path) -> io::Result<Option<std::path::PathBuf>> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        core::HSTRING,
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
            UI::Shell::{
                FileSaveDialog, IFileSaveDialog, IShellItem, SHCreateItemFromParsingName,
                FOS_FORCEFILESYSTEM, FOS_OVERWRITEPROMPT, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
            },
        },
    };
    let failed = |err: windows::core::Error| io::Error::other(err.to_string());
    // SAFETY: COM objects are used on the thread that created them, which
    // has COM prepared; the string the shell allocates is freed once copied.
    unsafe {
        let dialog: IFileSaveDialog =
            CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
        let options = dialog.GetOptions().map_err(failed)?;
        dialog
            .SetOptions(options | FOS_FORCEFILESYSTEM | FOS_PATHMUSTEXIST | FOS_OVERWRITEPROMPT)
            .map_err(failed)?;
        if let Some(folder) = suggested.parent() {
            let _ = std::fs::create_dir_all(folder);
            if let Ok(item) = SHCreateItemFromParsingName::<_, _, IShellItem>(
                &HSTRING::from(folder.as_os_str()),
                None,
            ) {
                let _ = dialog.SetFolder(&item);
            }
        }
        if let Some(name) = suggested.file_name() {
            let _ = dialog.SetFileName(&HSTRING::from(name));
        }
        let owner = (owner != 0).then_some(HWND(owner as _));
        match dialog.Show(owner) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(failed(err)),
        }
        let item = dialog.GetResult().map_err(failed)?;
        let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(failed)?;
        let path = std::ffi::OsString::from_wide(name.as_wide());
        CoTaskMemFree(Some(name.0 as *const _));
        Ok(Some(std::path::PathBuf::from(path)))
    }
}

/// The pattern of the system's open dialog for the file types a page
/// accepts (`<input type=file accept>`), given as extensions without their
/// dot: `["png", "jpg"]` becomes `*.png;*.jpg`. What is not a plain
/// extension (letters, digits, `-`, `_`, `+`) is left out, and an empty
/// list - or one with nothing left - means no filter (`None`).
pub fn open_dialog_pattern<S: AsRef<str>>(extensions: &[S]) -> Option<String> {
    let mut seen: Vec<String> = Vec::new();
    for ext in extensions {
        let ext = ext
            .as_ref()
            .trim()
            .trim_start_matches('.')
            .to_ascii_lowercase();
        let plain = !ext.is_empty()
            && ext
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '+'));
        if plain && !seen.contains(&ext) {
            seen.push(ext);
        }
    }
    (!seen.is_empty()).then(|| {
        seen.iter()
            .map(|ext| format!("*.{ext}"))
            .collect::<Vec<_>>()
            .join(";")
    })
}

/// The self-test's stand-in for the user at the "Open" dialog: while set,
/// [`pick_open_files`] shows nothing and answers with these files, and
/// keeps what each request asked for.
struct OpenDialogStandIn {
    files: Vec<std::path::PathBuf>,
    asked: Vec<(Option<String>, bool)>,
}

static OPEN_DIALOG_STAND_IN: std::sync::Mutex<Option<OpenDialogStandIn>> =
    std::sync::Mutex::new(None);

/// The self-test answers the "Open" dialog with `files` from now on, or,
/// with `None`, leaves it to the user again. Returns what the dialog was
/// asked for (its pattern and whether several files could be chosen) while
/// the stand-in was there, oldest first.
pub fn answer_open_dialogs_with(
    files: Option<Vec<std::path::PathBuf>>,
) -> Vec<(Option<String>, bool)> {
    let mut stand_in = OPEN_DIALOG_STAND_IN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let asked = stand_in
        .take()
        .map(|stand_in| stand_in.asked)
        .unwrap_or_default();
    *stand_in = files.map(|files| OpenDialogStandIn {
        files,
        asked: Vec::new(),
    });
    asked
}

/// What the "Open" dialog was asked for since the self-test's stand-in was
/// set, oldest first; the stand-in stays.
pub fn open_dialogs_asked() -> Vec<(Option<String>, bool)> {
    OPEN_DIALOG_STAND_IN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|stand_in| stand_in.asked.clone())
        .unwrap_or_default()
}

/// Asks the user for files to give a page (`<input type=file>`), in the
/// system's "Open" dialog of the window `owner`: one file, or several when
/// `multiple`. `pattern` ([`open_dialog_pattern`]) is offered first, with
/// "all files" beside it, as the page's `accept` is only a hint. Like
/// [`pick_save_path`], the dialog runs on a thread of its own and `done`
/// gets the answer there: the files chosen, or `None` when the dialog was
/// closed without any. Elsewhere than on Windows the error is of kind
/// `Unsupported`.
pub fn pick_open_files(
    owner: isize,
    pattern: Option<String>,
    multiple: bool,
    done: impl FnOnce(io::Result<Option<Vec<std::path::PathBuf>>>) + Send + 'static,
) -> io::Result<()> {
    {
        let mut stand_in = OPEN_DIALOG_STAND_IN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(stand_in) = stand_in.as_mut() {
            stand_in.asked.push((pattern, multiple));
            let files = stand_in.files.clone();
            std::thread::Builder::new()
                .name("velocity-open-dialog".into())
                .spawn(move || done(Ok(Some(files))))?;
            return Ok(());
        }
    }
    #[cfg(windows)]
    {
        std::thread::Builder::new()
            .name("velocity-open-dialog".into())
            .spawn(move || {
                use windows::Win32::System::Com::{
                    CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED,
                    COINIT_DISABLE_OLE1DDE,
                };
                // SAFETY: COM is prepared for this thread and released by it.
                let prepared = unsafe {
                    CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
                }
                .is_ok();
                let picked = pick_open_files_now(owner, pattern.as_deref(), multiple);
                if prepared {
                    // SAFETY: pairs the successful CoInitializeEx above.
                    unsafe { CoUninitialize() };
                }
                done(picked);
            })?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, pattern, multiple, done);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// The "Open" dialog itself, on a thread prepared for COM.
#[cfg(windows)]
fn pick_open_files_now(
    owner: isize,
    pattern: Option<&str>,
    multiple: bool,
) -> io::Result<Option<Vec<std::path::PathBuf>>> {
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        core::{HSTRING, PCWSTR},
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
            UI::Shell::{
                Common::COMDLG_FILTERSPEC, FileOpenDialog, IFileOpenDialog, FOS_ALLOWMULTISELECT,
                FOS_FILEMUSTEXIST, FOS_FORCEFILESYSTEM, FOS_PATHMUSTEXIST, SIGDN_FILESYSPATH,
            },
        },
    };
    let failed = |err: windows::core::Error| io::Error::other(err.to_string());
    // SAFETY: COM objects are used on the thread that created them, which
    // has COM prepared; the filter's strings outlive the call that reads
    // them, and the strings the shell allocates are freed once copied.
    unsafe {
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER).map_err(failed)?;
        let mut options = dialog.GetOptions().map_err(failed)?
            | FOS_FORCEFILESYSTEM
            | FOS_PATHMUSTEXIST
            | FOS_FILEMUSTEXIST;
        if multiple {
            options |= FOS_ALLOWMULTISELECT;
        }
        dialog.SetOptions(options).map_err(failed)?;
        if let Some(pattern) = pattern {
            let accepted = HSTRING::from(pattern);
            let all = HSTRING::from("*.*");
            let specs = [
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(accepted.as_ptr()),
                    pszSpec: PCWSTR(accepted.as_ptr()),
                },
                COMDLG_FILTERSPEC {
                    pszName: PCWSTR(all.as_ptr()),
                    pszSpec: PCWSTR(all.as_ptr()),
                },
            ];
            dialog.SetFileTypes(&specs).map_err(failed)?;
            dialog.SetFileTypeIndex(1).map_err(failed)?;
        }
        let owner = (owner != 0).then_some(HWND(owner as _));
        match dialog.Show(owner) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(failed(err)),
        }
        let items = dialog.GetResults().map_err(failed)?;
        let mut paths = Vec::new();
        for index in 0..items.GetCount().map_err(failed)? {
            let item = items.GetItemAt(index).map_err(failed)?;
            let name = item.GetDisplayName(SIGDN_FILESYSPATH).map_err(failed)?;
            paths.push(std::path::PathBuf::from(std::ffi::OsString::from_wide(
                name.as_wide(),
            )));
            CoTaskMemFree(Some(name.0 as *const _));
        }
        Ok((!paths.is_empty()).then_some(paths))
    }
}

/// A color as red, green and blue.
pub type Rgb = (u8, u8, u8);

/// The self-test's stand-in for the user at the color dialog: while set,
/// [`pick_color`] shows nothing and answers with its color, and keeps the
/// color each request started from.
struct ColorDialogStandIn {
    answer: Rgb,
    asked: Vec<Option<Rgb>>,
}

static COLOR_DIALOG_STAND_IN: std::sync::Mutex<Option<ColorDialogStandIn>> =
    std::sync::Mutex::new(None);

/// The self-test answers the color dialog with `answer` from now on, or,
/// with `None`, leaves it to the user again. Returns the colors the dialog
/// was opened with while the stand-in was there, oldest first.
pub fn answer_color_dialogs_with(answer: Option<Rgb>) -> Vec<Option<Rgb>> {
    let mut stand_in = COLOR_DIALOG_STAND_IN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let asked = stand_in
        .take()
        .map(|stand_in| stand_in.asked)
        .unwrap_or_default();
    *stand_in = answer.map(|answer| ColorDialogStandIn {
        answer,
        asked: Vec::new(),
    });
    asked
}

/// The colors the color dialog was opened with since the self-test's
/// stand-in was set, oldest first; the stand-in stays.
pub fn color_dialogs_asked() -> Vec<Option<Rgb>> {
    COLOR_DIALOG_STAND_IN
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .as_ref()
        .map(|stand_in| stand_in.asked.clone())
        .unwrap_or_default()
}

/// Asks the user for a color for a page (`<input type=color>`), in the
/// system's color dialog of the window `owner`, starting at `current`. Like
/// [`pick_open_files`], the dialog runs on a thread of its own and `done`
/// gets the answer there: the color chosen, or `None` when the dialog was
/// closed without one. Elsewhere than on Windows the error is of kind
/// `Unsupported`.
pub fn pick_color(
    owner: isize,
    current: Option<Rgb>,
    done: impl FnOnce(io::Result<Option<Rgb>>) + Send + 'static,
) -> io::Result<()> {
    {
        let mut stand_in = COLOR_DIALOG_STAND_IN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(stand_in) = stand_in.as_mut() {
            stand_in.asked.push(current);
            let answer = stand_in.answer;
            std::thread::Builder::new()
                .name("velocity-color-dialog".into())
                .spawn(move || done(Ok(Some(answer))))?;
            return Ok(());
        }
    }
    #[cfg(windows)]
    {
        std::thread::Builder::new()
            .name("velocity-color-dialog".into())
            .spawn(move || done(Ok(pick_color_now(owner, current))))?;
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, current, done);
        Err(io::Error::from(io::ErrorKind::Unsupported))
    }
}

/// The colors the user keeps in the color dialog's own row ("custom
/// colors"), for as long as the browser runs, as `COLORREF`s.
#[cfg(windows)]
static CUSTOM_COLORS: std::sync::Mutex<[u32; 16]> = std::sync::Mutex::new([0x00FF_FFFF; 16]);

/// A color as Windows writes it (`COLORREF`: 0x00BBGGRR), and back.
#[cfg(any(windows, test))]
fn colorref((red, green, blue): Rgb) -> u32 {
    u32::from(red) | (u32::from(green) << 8) | (u32::from(blue) << 16)
}

#[cfg(any(windows, test))]
fn rgb_of_colorref(value: u32) -> Rgb {
    (
        (value & 0xFF) as u8,
        ((value >> 8) & 0xFF) as u8,
        ((value >> 16) & 0xFF) as u8,
    )
}

/// The color dialog itself.
#[cfg(windows)]
fn pick_color_now(owner: isize, current: Option<Rgb>) -> Option<Rgb> {
    use windows::Win32::{
        Foundation::{COLORREF, HWND},
        UI::Controls::Dialogs::{ChooseColorW, CC_FULLOPEN, CC_RGBINIT, CHOOSECOLORW},
    };
    let mut custom = *CUSTOM_COLORS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let mut custom_refs: [COLORREF; 16] = custom.map(COLORREF);
    let mut choose = CHOOSECOLORW {
        lStructSize: std::mem::size_of::<CHOOSECOLORW>() as u32,
        hwndOwner: HWND(owner as _),
        rgbResult: COLORREF(colorref(current.unwrap_or((0, 0, 0)))),
        lpCustColors: custom_refs.as_mut_ptr(),
        Flags: CC_RGBINIT | CC_FULLOPEN,
        ..Default::default()
    };
    // SAFETY: the structure and the custom colors it points to live until
    // the dialog, which is modal, returns.
    let chosen = unsafe { ChooseColorW(&mut choose) }.as_bool();
    for (kept, value) in custom.iter_mut().zip(custom_refs) {
        *kept = value.0;
    }
    *CUSTOM_COLORS
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = custom;
    chosen.then(|| rgb_of_colorref(choose.rgbResult.0))
}

/// Puts the input method's windows (what is being composed, and the
/// candidates) at the text field being written in: the field's area in the
/// window `owner`, in physical pixels of its client area. The composition
/// starts at the field's top left; the candidates go below the field and
/// never over it. Without it the system puts them at the window's corner.
/// Does nothing elsewhere than on Windows, or when the window has no input
/// context (no input method in use).
pub fn place_input_method(owner: isize, x: i32, y: i32, width: i32, height: i32) {
    #[cfg(windows)]
    {
        use windows::Win32::{
            Foundation::{HWND, POINT, RECT},
            UI::Input::Ime::{
                ImmGetContext, ImmReleaseContext, ImmSetCandidateWindow, ImmSetCompositionWindow,
                CANDIDATEFORM, CFS_EXCLUDE, CFS_POINT, COMPOSITIONFORM,
            },
        };
        if owner == 0 {
            return;
        }
        let window = HWND(owner as _);
        let field = RECT {
            left: x,
            top: y,
            right: x.saturating_add(width.max(1)),
            bottom: y.saturating_add(height.max(1)),
        };
        // SAFETY: called on the window's own thread; the input context is
        // released as it was got, and the structures outlive the calls.
        unsafe {
            let context = ImmGetContext(window);
            if context.is_invalid() {
                return;
            }
            let composition = COMPOSITIONFORM {
                dwStyle: CFS_POINT,
                ptCurrentPos: POINT { x, y },
                rcArea: field,
            };
            let _ = ImmSetCompositionWindow(context, &composition);
            let candidates = CANDIDATEFORM {
                dwIndex: 0,
                dwStyle: CFS_EXCLUDE,
                ptCurrentPos: POINT { x, y: field.bottom },
                rcArea: field,
            };
            let _ = ImmSetCandidateWindow(context, &candidates);
            let _ = ImmReleaseContext(window, context);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = (owner, x, y, width, height);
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

/// Whether the window the user is in (the system's foreground window)
/// belongs to this browser: focus is given back within the browser only,
/// never taken from another program.
#[cfg(windows)]
pub fn foreground_is_ours() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, GetWindowThreadProcessId};
    // SAFETY: plain queries; the process id is written to a local.
    unsafe {
        let window = GetForegroundWindow();
        if window.0.is_null() {
            return false;
        }
        let mut pid = 0u32;
        GetWindowThreadProcessId(window, Some(&mut pid));
        pid == std::process::id()
    }
}

#[cfg(not(windows))]
pub fn foreground_is_ours() -> bool {
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        sync::{
            atomic::{AtomicBool, Ordering},
            mpsc, Arc,
        },
        time::Instant,
    };

    #[test]
    fn open_dialog_pattern_takes_plain_extensions_once() {
        assert_eq!(
            open_dialog_pattern(&["png", ".JPG", "png", "tar.gz", "*", "c++", ""]),
            Some("*.png;*.jpg;*.c++".to_string())
        );
        assert_eq!(open_dialog_pattern::<&str>(&[]), None);
        assert_eq!(open_dialog_pattern(&["a;b", "x/y", "..", "*.*"]), None);
    }

    #[test]
    fn open_dialog_stand_in_answers_and_keeps_what_was_asked() {
        let file = std::path::PathBuf::from("chosen.txt");
        answer_open_dialogs_with(Some(vec![file.clone()]));
        let (send, receive) = mpsc::channel();
        pick_open_files(0, Some("*.txt".into()), true, move |picked| {
            let _ = send.send(picked.ok().flatten());
        })
        .unwrap();
        let picked = receive.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(
            open_dialogs_asked(),
            vec![(Some("*.txt".to_string()), true)]
        );
        let asked = answer_open_dialogs_with(None);
        assert_eq!(picked, Ok(Some(vec![file])));
        assert_eq!(asked, vec![(Some("*.txt".to_string()), true)]);
        #[cfg(not(windows))]
        {
            // Without the stand-in there is no dialog here.
            let err = pick_open_files(0, None, false, |_| {}).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Unsupported);
        }
    }

    #[test]
    fn colorref_is_red_first_and_comes_back() {
        assert_eq!(colorref((0x12, 0x34, 0x56)), 0x0056_3412);
        assert_eq!(rgb_of_colorref(0x0056_3412), (0x12, 0x34, 0x56));
        assert_eq!(rgb_of_colorref(colorref((255, 0, 128))), (255, 0, 128));
    }

    #[test]
    fn color_dialog_stand_in_answers_and_keeps_what_was_asked() {
        answer_color_dialogs_with(Some((1, 2, 3)));
        let (send, receive) = mpsc::channel();
        pick_color(0, Some((9, 9, 9)), move |picked| {
            let _ = send.send(picked.ok().flatten());
        })
        .unwrap();
        let picked = receive.recv_timeout(std::time::Duration::from_secs(5));
        assert_eq!(color_dialogs_asked(), vec![Some((9, 9, 9))]);
        assert_eq!(answer_color_dialogs_with(None), vec![Some((9, 9, 9))]);
        assert_eq!(picked, Ok(Some((1, 2, 3))));
    }

    #[test]
    fn shell_execute_outcome_boundaries() {
        assert!(shell_execute_outcome(33).is_ok());
        assert!(shell_execute_outcome(isize::MAX).is_ok());
        for not_found in [2, 3] {
            let err = shell_execute_outcome(not_found).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::NotFound);
        }
        for other_failure in [0, 1, 4, 32] {
            let err = shell_execute_outcome(other_failure).unwrap_err();
            assert_ne!(err.kind(), io::ErrorKind::NotFound);
        }
    }

    #[test]
    fn windows_name_for_build_boundary() {
        assert_eq!(windows_name_for_build(0), "Windows 10");
        assert_eq!(windows_name_for_build(21999), "Windows 10");
        assert_eq!(windows_name_for_build(22000), "Windows 11");
        assert_eq!(windows_name_for_build(u32::MAX), "Windows 11");
    }

    #[test]
    fn the_shell_answers_from_a_thread_of_its_own_and_what_went_wrong_comes_back() {
        let (release, released) = mpsc::channel::<()>();
        let (tell, told) = mpsc::channel();
        on_shell_thread(
            move || {
                // Still at work when the caller has gone on.
                released.recv().unwrap();
                Err(io::Error::new(io::ErrorKind::NotFound, "nothing there"))
            },
            move |outcome| {
                let thread = std::thread::current().name().map(str::to_string);
                let _ = tell.send((thread, outcome));
            },
        );
        assert!(told.try_recv().is_err());
        release.send(()).unwrap();
        let (thread, outcome) = told.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(thread.as_deref(), Some("velocity-shell-open"));
        assert_eq!(outcome.unwrap_err().kind(), io::ErrorKind::NotFound);
    }

    #[test]
    fn the_exit_waits_for_the_shell_but_not_for_ever() {
        // The wait lasts until the shell is done...
        let opened = Arc::new(AtomicBool::new(false));
        let flag = opened.clone();
        let started = Instant::now();
        let outcome = wait_for_shell(
            move || {
                std::thread::sleep(Duration::from_millis(150));
                flag.store(true, Ordering::SeqCst);
                Ok(())
            },
            Duration::from_secs(5),
        );
        assert!(outcome.is_ok());
        assert!(opened.load(Ordering::SeqCst));
        assert!(started.elapsed() >= Duration::from_millis(150));
        // ...says what went wrong...
        let refused = wait_for_shell(|| Err(io::Error::other("refused")), Duration::from_secs(5));
        assert_eq!(refused.unwrap_err().to_string(), "refused");
        // ...and gives up on a shell that does not answer.
        let started = Instant::now();
        let late = wait_for_shell(
            || {
                std::thread::sleep(Duration::from_secs(2));
                Ok(())
            },
            Duration::from_millis(100),
        );
        assert_eq!(late.unwrap_err().kind(), io::ErrorKind::TimedOut);
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[test]
    fn only_https_addresses_are_handed_to_the_shell() {
        for url in [
            "http://example.com/",
            "file:///C:/Windows/notepad.exe",
            "ms-settings:",
        ] {
            let refused = open_external_url(url).unwrap_err();
            assert_eq!(refused.kind(), io::ErrorKind::InvalidInput, "{url}");
        }
    }
}
