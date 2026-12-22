//! IPC commands for checking and installing updates (see the module docs).

use std::{sync::atomic::AtomicBool, time::Instant};

use serde_json::{json, Value};

use super::{
    install::{launch_error, Request},
    UpdateError, UpdateStatus,
};
use crate::{
    app::shell::{state::Responder, Core, UserEvent},
    browser::{handlers::Handled, window::BrowserWindow},
    downloads,
    ui::ipc::CmdError,
};

fn error(code: &str, message: impl std::fmt::Display) -> CmdError {
    CmdError::new(code, message.to_string())
}

// Shared by every settings page in this process, independent of profile or window.
static INSTALL_BUSY: AtomicBool = AtomicBool::new(false);

/// A manual check joins an ongoing download, including the startup check.
pub fn begin_check(core: &mut Core, reply: Option<Responder>) {
    let automatic = reply.is_none();
    if !super::start_check(&mut core.update_waiters, reply) {
        return;
    }
    let events = core.events.clone();
    core.proxy.download(
        super::latest_release_url(),
        "Velocity-Browser",
        super::MAX_METADATA_BYTES,
        super::CHECK_TIMEOUT,
        move |fetched| {
            let status = match fetched {
                Ok(bytes) => match super::parse_latest(&bytes) {
                    Ok(release) => UpdateStatus::from_release(&release),
                    Err(err) => UpdateStatus::failed(err.code()),
                },
                Err(_) => UpdateStatus::failed(UpdateError::Network.code()),
            };
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                app.core.update_last = Some(status.clone());
                app.core.update_checked = true;
                if automatic && status.newer && app.core.settings.update_notifications_enabled {
                    app.raise_update_notice(&status);
                }
                for win in app.windows.values() {
                    win.broadcast_page_event("update.changed", &Value::Null);
                }
                for reply in app.core.update_waiters.take().unwrap_or_default() {
                    reply.send(Ok(serde_json::to_value(&status).unwrap_or(Value::Null)));
                }
            })));
        },
    );
}

pub fn handle(
    _win: &mut BrowserWindow,
    core: &mut Core,
    command: &str,
    _raw: &Value,
    responder: Responder,
) -> Handled {
    match command {
        // The last check's result, or - before any check - just the current
        // version.
        "update.state" => {
            let status = core
                .update_last
                .clone()
                .unwrap_or_else(UpdateStatus::unknown);
            Some(Ok(serde_json::to_value(status).unwrap_or(Value::Null)))
        }
        // Ask GitHub now; the answer goes back when it arrives.
        "update.check" => {
            begin_check(core, Some(responder));
            None
        }
        // Fetch only the files that changed (see `update::delta`) and
        // relaunch to put them in place; whenever that cannot be done, the
        // installer of the latest release instead.
        "update.install" => {
            if !cfg!(windows) {
                return Some(Err(error(
                    UpdateError::NotWindows.code(),
                    UpdateError::NotWindows,
                )));
            }
            if !core.downloads_live.is_empty() {
                return Some(Err(error(
                    "downloads_active",
                    "finish active downloads before installing an update",
                )));
            }
            let request = match Request::begin(&INSTALL_BUSY, move |result| responder.send(result))
            {
                Ok(request) => request,
                Err(err) => return Some(Err(err)),
            };
            match install_dir() {
                Some(dir) => install_by_delta(core, dir, request),
                None => install_with_installer(core, request),
            }
            None
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

/// The folder the running browser was started from.
fn install_dir() -> Option<std::path::PathBuf> {
    std::env::current_exe()
        .ok()?
        .parent()
        .map(std::path::Path::to_path_buf)
}

/// Fetches the changed files, stages them in the browser's folder and
/// relaunches to put them in place; falls back to the installer if any of
/// it fails.
fn install_by_delta(core: &mut Core, dir: std::path::PathBuf, responder: Request) {
    let deadline = responder.deadline;
    let events = core.events.clone();
    core.proxy
        .fetch_update_delta(deadline, dir.clone(), move |result| {
            let fetched = match result {
                Ok(fetched) => fetched,
                // Nothing newer: the installer would say the same.
                Err(err @ (UpdateError::NotNewer | UpdateError::Timeout)) => {
                    responder.send(Err(error(err.code(), err)));
                    return;
                }
                Err(err) => return fallback(&events, responder, err.to_string()),
            };
            let stage = move || {
                if Instant::now() >= deadline {
                    return responder.send(Err(error(
                        UpdateError::Timeout.code(),
                        UpdateError::Timeout,
                    )));
                }
                let staged = super::delta::stage(&dir, &fetched.version, &fetched.files);
                let files = fetched.files.len();
                let bytes = fetched.fetched_bytes;
                drop(fetched);
                match staged {
                    Ok(_) => {
                        tracing::info!(files, bytes, "update staged from its changed files");
                        let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                            if !app.core.downloads_live.is_empty() {
                                super::delta::discard_staging(&dir);
                                responder.send(Err(error(
                                    "downloads_active",
                                    "finish active downloads before installing an update",
                                )));
                                return;
                            }
                            if responder.launch(
                                || app.spawn_restart(&["--apply-update"]),
                                json!({"launched": true, "delta": true, "files": files, "bytes": bytes}),
                            ) {
                                app.core
                                    .queue(crate::app::shell::state::AppAction::ForceQuit);
                            } else {
                                super::delta::discard_staging(&dir);
                            }
                        })));
                    }
                    Err(err) => fallback(&events, responder, err.to_string()),
                }
            };
            if std::thread::Builder::new()
                .name("velocity-update-stage".into())
                .spawn(stage)
                .is_err()
            {
                tracing::warn!("could not spawn update staging thread");
            }
        });
}

/// Goes on with the installer, on the UI thread.
fn fallback(events: &tao::event_loop::EventLoopProxy<UserEvent>, responder: Request, why: String) {
    tracing::info!(%why, "updating with the installer instead of the changed files");
    let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
        install_with_installer(&mut app.core, responder);
    })));
}

/// Fetches the installer of the latest release, checks it against the
/// published checksum, runs it, and quits so it can replace the files.
fn install_with_installer(core: &mut Core, responder: Request) {
    let deadline = responder.deadline;
    if Instant::now() >= deadline {
        return responder.send(Err(error(
            UpdateError::Timeout.code(),
            UpdateError::Timeout,
        )));
    }
    let events = core.events.clone();
    core.proxy
        .fetch_update(deadline, move |result| match result {
            Ok((name, bytes)) => {
                // Stream to disk off both the UI loop and the async runtime.
                // NOTE (Batch 5): once `proxy::download` supports streaming to
                // a file/writer, avoid buffering up to 400 MB in `bytes` first.
                let stage = move || {
                    if Instant::now() >= deadline {
                        return responder.send(Err(error(
                            UpdateError::Timeout.code(),
                            UpdateError::Timeout,
                        )));
                    }
                    let staged = stage_installer(&name, &bytes);
                    drop(bytes);
                    let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                        let staged = match staged {
                            Ok(staged) => staged,
                            Err(err) => {
                                responder.send(Err(launch_error(err)));
                                return;
                            }
                        };
                        if !app.core.downloads_live.is_empty() {
                            drop(staged);
                            responder.send(Err(error(
                                "downloads_active",
                                "finish active downloads before installing an update",
                            )));
                            return;
                        }
                        if responder.launch(
                            || launch_staged_installer(staged),
                            json!({"launched": true}),
                        ) {
                            app.core.queue(crate::app::shell::state::AppAction::Quit);
                        }
                    })));
                };
                if std::thread::Builder::new()
                    .name("velocity-update-stage".into())
                    .spawn(stage)
                    .is_err()
                {
                    tracing::warn!("could not spawn update staging thread");
                }
            }
            Err(err) => responder.send(Err(error(err.code(), err))),
        });
}

/// Wait budget for the exiting browser process before swapping delta files,
/// matching the shell's `--restart-of` wait.
const OLD_PROCESS_WAIT: std::time::Duration = std::time::Duration::from_secs(60);

/// Builds the relaunch command-line arguments after `--apply-update`.
/// Keeps the original `args.restart_of` PID when present so the new browser
/// waits for the exiting primary process to release `instance.lock` instead of
/// only waiting on this short-lived helper.
fn relaunch_args(args: &crate::app::args::Args, helper_pid: u32) -> Vec<std::ffi::OsString> {
    let wait_pid = args.restart_of.unwrap_or(helper_pid);
    let mut relaunch: Vec<std::ffi::OsString> =
        vec!["--restart-of".into(), wait_pid.to_string().into()];
    if let Some(profile) = &args.profile {
        relaunch.extend(["--profile".into(), profile.into()]);
    }
    if let Some(data) = &args.user_data_dir {
        relaunch.extend(["--user-data-dir".into(), data.as_os_str().into()]);
    }
    if let Some(level) = &args.log_level {
        relaunch.extend(["--log-level".into(), level.into()]);
    }
    if args.native_frame {
        relaunch.push("--native-frame".into());
    }
    if args.allow_extensions {
        relaunch.push("--allow-extensions".into());
    }
    relaunch
}

/// Runs in place of the browser when it was started with `--apply-update`:
/// waits for the instance it replaces to end, puts the staged update of its
/// folder in place (or, failing that, leaves everything as it was and
/// remembers not to try that version this way again for permanent errors), and
/// starts the browser from its folder - the new version, or the old one.
pub fn apply_and_relaunch(args: &crate::app::args::Args) -> i32 {
    use super::delta;
    if let Some(pid) = args.restart_of {
        crate::app::shell::platform::wait_for_process_exit(pid, OLD_PROCESS_WAIT);
    }
    let Some(dir) = install_dir() else {
        return 1;
    };
    let version = delta::pending(&dir).map(|pending| pending.version);
    match delta::apply_pending(&dir) {
        Ok(Some(version)) => installed_version(&dir, &version),
        Ok(None) => {}
        Err(err) => {
            if !delta::is_transient_lock_error(&err) {
                if let Some(version) = version {
                    delta::mark_failed(&dir, &version);
                }
            }
        }
    }
    let relaunch = relaunch_args(args, std::process::id());
    match std::process::Command::new(dir.join(delta::exe_name()))
        .args(relaunch)
        .spawn()
    {
        Ok(_) => 0,
        Err(_) => 1,
    }
}

/// Tells Windows' list of installed programs the version now in `dir` - if
/// `dir` is where the installer put the browser (a portable copy is not
/// listed there).
#[cfg(windows)]
fn installed_version(dir: &std::path::Path, version: &str) {
    const KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall\VelocityBrowser";
    let Some(location) = crate::app::default_browser::read_string(KEY, "InstallLocation") else {
        return;
    };
    let same = |a: &str, b: &str| {
        a.trim_end_matches(['\\', '/'])
            .eq_ignore_ascii_case(b.trim_end_matches(['\\', '/']))
    };
    if same(&location, &dir.to_string_lossy()) {
        let _ = crate::app::default_browser::write_string(KEY, "DisplayVersion", version);
    }
}

#[cfg(not(windows))]
fn installed_version(_dir: &std::path::Path, _version: &str) {}

/// A safe-to-use file name for the installer, derived from the release
/// asset's own name, that still ends in `.exe` (by the time this is called
/// the name has already passed [`super::is_installer`], so this is never
/// anything but cosmetic, but a free function with nothing else to do stays
/// that way on purpose).
fn installer_filename(name: &str) -> String {
    let safe = downloads::sanitize_filename(name);
    if safe.to_ascii_lowercase().ends_with(".exe") {
        safe
    } else {
        format!("{safe}.exe")
    }
}

/// A temporary installer file on disk; deletes itself on drop unless
/// [`StagedInstaller::disarm`] is called after spawning it.
struct StagedInstaller {
    path: Option<std::path::PathBuf>,
}

impl StagedInstaller {
    fn new(path: std::path::PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> Option<&std::path::Path> {
        self.path.as_deref()
    }

    fn disarm(&mut self) {
        self.path = None;
    }
}

impl Drop for StagedInstaller {
    fn drop(&mut self) {
        if let Some(path) = self.path.take() {
            let _ = std::fs::remove_file(path);
        }
    }
}

/// Streams the already-verified installer bytes to a unique temporary file off
/// the UI thread, re-verifying SHA-256 on the written stream and removing any
/// partial file if writing fails.
fn stage_installer(name: &str, bytes: &[u8]) -> std::io::Result<StagedInstaller> {
    // This process's id makes the path unpredictable: by the time it
    // exists, nothing could have pre-created or been watching it in
    // advance, unlike a name derived only from the (public) release
    // version. The same reasoning is why app::paths, app::shell::data and
    // app::shell::diagnose mix process::id() into their own temp paths.
    let path = std::env::temp_dir().join(format!(
        "velocity-update-{}-{}",
        std::process::id(),
        installer_filename(name)
    ));
    let expected = super::sha256_hex(bytes);
    let mut cursor = std::io::Cursor::new(bytes);
    let written = write_exclusively_from_reader(&path, &mut cursor)?;
    if written != expected {
        let _ = std::fs::remove_file(&path);
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "staged installer digest mismatch",
        ));
    }
    Ok(StagedInstaller::new(path))
}

/// Spawns the staged installer and releases ownership only if launch succeeds.
fn launch_staged_installer(mut staged: StagedInstaller) -> std::io::Result<()> {
    let path = staged
        .path()
        .ok_or_else(|| std::io::Error::other("missing staged installer path"))?;
    std::process::Command::new(path).spawn()?;
    staged.disarm();
    Ok(())
}

/// Writes `bytes` exclusively to a fresh `path`. Kept for tests and simple
/// callers; delegates to [`write_exclusively_from_reader`].
#[cfg_attr(not(test), allow(dead_code))]
fn write_exclusively(path: &std::path::Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut cursor = std::io::Cursor::new(bytes);
    write_exclusively_from_reader(path, &mut cursor).map(|_| ())
}

/// Creates `path` fresh (failing if anything is already there) and streams
/// `reader` to it in 64 KiB chunks while hashing SHA-256. Any write/flush/sync
/// error drops the file handle first and removes the partial file.
fn write_exclusively_from_reader<R: std::io::Read>(
    path: &std::path::Path,
    reader: &mut R,
) -> std::io::Result<String> {
    use std::io::Write;
    let file = open_exclusive_new(path)?;
    let write_res = (|| -> std::io::Result<String> {
        let mut writer = std::io::BufWriter::new(file);
        let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
        let mut buf = [0u8; 64 * 1024];
        loop {
            let n = reader.read(&mut buf)?;
            if n == 0 {
                break;
            }
            ctx.update(&buf[..n]);
            writer.write_all(&buf[..n])?;
        }
        writer.flush()?;
        let file = writer.into_inner().map_err(|err| err.into_error())?;
        file.sync_all()?;
        let mut hex = String::with_capacity(64);
        for byte in ctx.finish().as_ref() {
            hex.push_str(&format!("{byte:02x}"));
        }
        Ok(hex)
    })();
    if write_res.is_err() {
        // File handle is already dropped here, so Windows allows removal.
        let _ = std::fs::remove_file(path);
    }
    write_res
}

#[cfg(windows)]
fn open_exclusive_new(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    use std::os::windows::fs::OpenOptionsExt;
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(path)
}

#[cfg(not(windows))]
fn open_exclusive_new(path: &std::path::Path) -> std::io::Result<std::fs::File> {
    std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn installer_filename_keeps_the_release_names_this_already_is() {
        assert_eq!(
            installer_filename("VelocityBrowser-0.1.7-setup.exe"),
            "VelocityBrowser-0.1.7-setup.exe"
        );
    }

    #[test]
    fn installer_filename_cannot_steer_out_of_the_temporary_directory() {
        // sanitize_filename keeps only the last path component.
        assert_eq!(installer_filename("../../evil"), "evil.exe");
        assert_eq!(installer_filename(r"C:\Windows\System32\cmd"), "cmd.exe");
        assert_eq!(installer_filename(""), "download.exe");
    }

    #[test]
    fn installer_filename_always_ends_in_exe() {
        assert!(installer_filename("not-an-installer").ends_with(".exe"));
        assert!(installer_filename("already.EXE")
            .to_ascii_lowercase()
            .ends_with(".exe"));
    }

    #[test]
    fn write_exclusively_writes_exactly_the_given_bytes() {
        let path = std::env::temp_dir().join(format!(
            "velocity-update-test-write-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        write_exclusively(&path, b"hello installer").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"hello installer");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn write_exclusively_refuses_to_overwrite_something_already_there() {
        let path = std::env::temp_dir().join(format!(
            "velocity-update-test-no-overwrite-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, b"planted by someone else").unwrap();
        // The real bytes must never land on top of whatever was already
        // sitting at this path - this is the TOCTOU the path's own
        // unpredictability is meant to make moot, verified the one way
        // that doesn't depend on actually winning or losing that race.
        assert!(write_exclusively(&path, b"the real installer").is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"planted by someone else");
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn write_exclusively_cleans_up_partial_file_on_read_error() {
        struct FailingReader(bool);
        impl std::io::Read for FailingReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    let chunk = b"partial";
                    buf[..chunk.len()].copy_from_slice(chunk);
                    Ok(chunk.len())
                } else {
                    Err(std::io::Error::new(
                        std::io::ErrorKind::BrokenPipe,
                        "stream aborted",
                    ))
                }
            }
        }

        let path = std::env::temp_dir().join(format!(
            "velocity-update-test-partial-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        assert!(write_exclusively_from_reader(&path, &mut FailingReader(false)).is_err());
        assert!(!path.exists());
    }

    #[test]
    fn staged_installer_guard_cleans_up_unless_disarmed() {
        let path = std::env::temp_dir().join(format!(
            "velocity-update-test-guard-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, b"payload").unwrap();
        {
            let _guard = StagedInstaller::new(path.clone());
        }
        assert!(!path.exists());

        std::fs::write(&path, b"payload").unwrap();
        {
            let mut guard = StagedInstaller::new(path.clone());
            guard.disarm();
        }
        assert!(path.exists());
        std::fs::remove_file(&path).unwrap();
    }

    #[test]
    fn relaunch_args_preserves_original_pid_and_runtime_flags() {
        let args = crate::app::args::Args {
            restart_of: Some(4242),
            profile: Some("work".into()),
            user_data_dir: Some(std::path::PathBuf::from("data-dir")),
            log_level: Some("debug".into()),
            native_frame: true,
            allow_extensions: true,
            ..Default::default()
        };
        let out: Vec<String> = relaunch_args(&args, 9999)
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            out,
            vec![
                "--restart-of",
                "4242",
                "--profile",
                "work",
                "--user-data-dir",
                "data-dir",
                "--log-level",
                "debug",
                "--native-frame",
                "--allow-extensions",
            ]
        );

        let no_orig = crate::app::args::Args::default();
        let fallback: Vec<String> = relaunch_args(&no_orig, 9999)
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
        assert_eq!(fallback, vec!["--restart-of", "9999"]);
    }
}
