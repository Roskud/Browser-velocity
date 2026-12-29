//! The tasks Windows shows when the browser's button on the taskbar (or its
//! entry in the Start menu) is right-clicked: "New window" and "New private
//! window", as other browsers have them. Each starts the browser's own
//! program with `--new-window` or `--private`, which the running browser
//! takes over (`app::instance`). Pinning, closing the window and the rest
//! of that menu are Windows' own.
//!
//! The list is the Windows Shell's (`ICustomDestinationList`), kept for the
//! browser's program; it is written again when the browser's language
//! changes.

// Only Windows has the tasks; the rest is used by its part and the tests.
#![cfg_attr(not(windows), allow(dead_code))]

/// The tasks' titles in the browser's language ("ru", "uk", anything else
/// English): new window, new private window.
pub fn labels(language: &str) -> (&'static str, &'static str) {
    match language {
        "ru" => ("Новое окно", "Новое приватное окно"),
        "uk" => ("Нове вікно", "Нове приватне вікно"),
        _ => ("New window", "New private window"),
    }
}

/// The arguments each task starts the browser with, after those that name
/// the profile of this run.
pub const NEW_WINDOW: &str = "--new-window";
pub const NEW_PRIVATE_WINDOW: &str = "--private";

/// The arguments that start the browser in the profile of this run: a task
/// opens its window there, not in the default profile.
pub fn profile_arguments(profile: Option<&str>, user_data_dir: Option<&std::path::Path>) -> String {
    use std::fmt::Write as _;

    let mut out = String::new();
    if let Some(dir) = user_data_dir {
        let _ = write!(out, "--user-data-dir={} ", quote(&dir.to_string_lossy()));
    }
    if let Some(profile) = profile {
        let _ = write!(out, "--profile={} ", quote(profile));
    }
    out
}

/// A command-line argument as Windows' parser reads it back whole: in
/// quotes when it has a space, a tab or a quote; a quote inside escaped,
/// backslashes before one doubled.
fn quote(value: &str) -> String {
    if !value.is_empty() && !value.contains([' ', '\t', '"']) {
        return value.to_string();
    }
    let mut out = String::with_capacity(value.len() + 2);
    out.push('"');
    let mut backslashes = 0usize;
    for c in value.chars() {
        match c {
            '\\' => backslashes += 1,
            '"' => {
                out.extend(std::iter::repeat('\\').take(backslashes * 2 + 1));
                out.push('"');
                backslashes = 0;
            }
            _ => {
                out.extend(std::iter::repeat('\\').take(backslashes));
                out.push(c);
                backslashes = 0;
            }
        }
    }
    out.extend(std::iter::repeat('\\').take(backslashes * 2));
    out.push('"');
    out
}

#[cfg(windows)]
mod platform {
    use windows::{
        core::{Interface, HSTRING},
        Win32::{
            Storage::EnhancedStorage::PKEY_Title,
            System::Com::{CoCreateInstance, StructuredStorage::PROPVARIANT, CLSCTX_INPROC_SERVER},
            UI::Shell::{
                Common::{IObjectArray, IObjectCollection},
                DestinationList, EnumerableObjectCollection, ICustomDestinationList, IShellLinkW,
                PropertiesSystem::IPropertyStore,
                ShellLink,
            },
        },
    };

    /// Writes the tasks for the browser's program at `exe`; `prefix` is put
    /// before each task's own argument. Returns why it could not, if it
    /// could not.
    pub fn write(exe: &std::path::Path, prefix: &str, labels: (&str, &str)) -> Result<(), String> {
        // SAFETY: COM calls on objects created here, on a thread where COM
        // is initialized (tao in the self-test, our own STA otherwise).
        unsafe {
            let list: ICustomDestinationList =
                CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)
                    .map_err(|err| err.to_string())?;
            let mut slots = 0u32;
            let _removed: IObjectArray =
                list.BeginList(&mut slots).map_err(|err| err.to_string())?;
            let tasks: IObjectCollection =
                CoCreateInstance(&EnumerableObjectCollection, None, CLSCTX_INPROC_SERVER)
                    .map_err(|err| err.to_string())?;
            for (title, argument) in [
                (labels.0, super::NEW_WINDOW),
                (labels.1, super::NEW_PRIVATE_WINDOW),
            ] {
                let link = task(exe, &format!("{prefix}{argument}"), title)?;
                tasks.AddObject(&link).map_err(|err| err.to_string())?;
            }
            let tasks: IObjectArray = tasks.cast().map_err(|err| err.to_string())?;
            list.AddUserTasks(&tasks).map_err(|err| err.to_string())?;
            list.CommitList().map_err(|err| err.to_string())
        }
    }

    /// Takes the browser's tasks away.
    pub fn clear() -> Result<(), String> {
        // SAFETY: COM calls on an object created here, on a thread where COM
        // is initialized.
        unsafe {
            let list: ICustomDestinationList =
                CoCreateInstance(&DestinationList, None, CLSCTX_INPROC_SERVER)
                    .map_err(|err| err.to_string())?;
            list.DeleteList(None).map_err(|err| err.to_string())
        }
    }

    /// One task: the program with `arguments`, its icon, and `title`.
    unsafe fn task(
        exe: &std::path::Path,
        arguments: &str,
        title: &str,
    ) -> Result<IShellLinkW, String> {
        unsafe {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)
                .map_err(|err| err.to_string())?;
            let path = HSTRING::from(exe.as_os_str());
            link.SetPath(&path).map_err(|err| err.to_string())?;
            link.SetArguments(&HSTRING::from(arguments))
                .map_err(|err| err.to_string())?;
            link.SetIconLocation(&path, 0)
                .map_err(|err| err.to_string())?;
            link.SetDescription(&HSTRING::from(title))
                .map_err(|err| err.to_string())?;
            let store: IPropertyStore = link.cast().map_err(|err| err.to_string())?;
            store
                .SetValue(&PKEY_Title, &PROPVARIANT::from(title))
                .map_err(|err| err.to_string())?;
            store.Commit().map_err(|err| err.to_string())?;
            Ok(link)
        }
    }
}

/// A slow Explorer or icon handler must not delay the first message pump.
/// Serialize Shell commits off-thread and skip superseded language requests.
#[cfg(windows)]
pub fn write(language: &str, profile: Option<&str>, user_data_dir: Option<&std::path::Path>) {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    };
    use windows::Win32::System::Com::{
        CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
    };
    static REV: AtomicU64 = AtomicU64::new(0);
    static SERIAL: Mutex<()> = Mutex::new(());
    let language = language.to_owned();
    let profile = profile.map(str::to_owned);
    let dir = user_data_dir.map(std::path::Path::to_path_buf);
    let revision = REV.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
    let started = std::thread::Builder::new().name("velocity-jump-list".into()).spawn(move || {
        let _guard = SERIAL.lock().unwrap_or_else(|p| p.into_inner());
        if REV.load(Ordering::SeqCst) != revision { return; }
        // SAFETY: fresh thread, all COM objects die here before CoUninitialize.
        let initialized = unsafe {
            CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE)
        };
        if initialized.is_err() {
            tracing::warn!("could not initialize COM for the taskbar");
            return;
        }
        let start = std::time::Instant::now();
        let result = try_write(&language, profile.as_deref(), dir.as_deref());
        // SAFETY: balance this thread's successful CoInitializeEx.
        unsafe { CoUninitialize() };
        match result {
            Ok(()) => tracing::debug!(%language, elapsed_ms = start.elapsed().as_millis() as u64, "taskbar tasks updated"),
            Err(err) => tracing::warn!(%err, "could not update taskbar tasks"),
        }
    });
    if let Err(err) = started {
        tracing::warn!(%err, "could not start the taskbar worker");
    }
}

#[cfg(not(windows))]
pub fn write(_: &str, _: Option<&str>, _: Option<&std::path::Path>) {}

/// Writes the tasks, and says why it could not if it could not.
pub fn try_write(
    language: &str,
    profile: Option<&str>,
    user_data_dir: Option<&std::path::Path>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let exe = std::env::current_exe().map_err(|err| err.to_string())?;
        let prefix = profile_arguments(profile, user_data_dir);
        platform::write(&exe, &prefix, labels(language))
    }
    #[cfg(not(windows))]
    {
        let _ = (language, profile, user_data_dir);
        Err("the taskbar's tasks are Windows'".into())
    }
}

/// Takes the tasks away (the self-test, which writes them to see that it
/// can, leaves none naming its profile of the moment).
pub fn clear() -> Result<(), String> {
    #[cfg(windows)]
    {
        platform::clear()
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_tasks_speak_the_browser_s_language() {
        assert_eq!(labels("ru"), ("Новое окно", "Новое приватное окно"));
        assert_eq!(labels("en"), ("New window", "New private window"));
        assert_eq!(labels("de"), labels("en"));
    }

    #[test]
    fn a_task_opens_its_window_in_the_profile_of_this_run() {
        assert_eq!(profile_arguments(None, None), "");
        assert_eq!(
            profile_arguments(
                Some("work-1a2b"),
                Some(std::path::Path::new("C:\\Data Dir\\"))
            ),
            "--user-data-dir=\"C:\\Data Dir\\\\\" --profile=work-1a2b "
        );
        // What the browser's own parser reads back.
        let line = format!(
            "{}{NEW_PRIVATE_WINDOW}",
            profile_arguments(Some("a b"), None)
        );
        assert_eq!(line, "--profile=\"a b\" --private");
        assert_eq!(quote("say \"hi\""), "\"say \\\"hi\\\"\"");
        assert_eq!(quote(""), "\"\"");
        assert_eq!(quote(r"C:\Data\"), r"C:\Data\");
        assert_eq!(quote(r"a b\\"), r#""a b\\\\""#);
        assert_eq!(quote("a\tb"), "\"a\tb\"");
        assert_eq!(quote(r#"a\"b"#), r#""a\\\"b""#);
        assert_eq!(
            profile_arguments(None, Some(std::path::Path::new(r"C:\Dir"))),
            r"--user-data-dir=C:\Dir "
        );
        assert_eq!(labels("uk"), ("Нове вікно", "Нове приватне вікно"));
        assert_eq!(quote(r#"a\\"b"#), r#""a\\\\\"b""#);
        assert_eq!(
            profile_arguments(
                Some("Work Profile"),
                Some(std::path::Path::new(r#"C:\My "Data"\Dir\"#))
            ),
            "--user-data-dir=\"C:\\My \\\"Data\\\"\\Dir\\\\\" --profile=\"Work Profile\" "
        );
    }
}
