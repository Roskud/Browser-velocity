use std::{
    ffi::OsString,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicBool, Ordering},
        OnceLock,
    },
    time::Instant,
};

use serde::{Deserialize, Serialize};
use windows::{
    core::HSTRING,
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0},
        System::Threading::{
            CreateEventW, OpenEventW, SetEvent, WaitForSingleObject, CREATE_NO_WINDOW,
            EVENT_MODIFY_STATE, SYNCHRONIZATION_ACCESS_RIGHTS,
        },
    },
};

use super::policy::{arguments, RestartBudget};
use crate::app::{args::Args, paths::AppPaths};

const CHANNEL_ENV: &str = "VELOCITY_SUPERVISOR_CHANNEL";
const PROBE_GATE_ENV: &str = "VELOCITY_RECOVERY_PROBE_GATE";
const SUPERVISOR_LOG_LIMIT: u64 = 512 * 1024;
const STATUS_CONTROL_C_EXIT: u32 = 0xC000_013A;
const STATUS_DLL_INIT_FAILED_LOGOFF: u32 = 0xC000_026B;

fn remove_channel_dir(directory: &Path) {
    // Only these two metadata files are ours. Never recursively remove
    // a directory supplied by a worker or scan any browser profile.
    let _ = fs::remove_file(directory.join("profile.json"));
    let _ = fs::remove_file(directory.join("profile.tmp"));
    let _ = fs::remove_dir(directory);
}

fn should_restart_after_exit(code: i32, ready: bool, stopped: bool) -> bool {
    if code == 0 || stopped {
        return false;
    }
    let code_u32 = code as u32;
    if code_u32 == STATUS_CONTROL_C_EXIT || code_u32 == STATUS_DLL_INIT_FAILED_LOGOFF {
        return false;
    }
    let exception = (code_u32 & 0xC000_0000) == 0xC000_0000;
    ready || exception
}

#[derive(Serialize, Deserialize)]
struct Launch {
    directory: PathBuf,
    event_base: String,
    restore: bool,
}

#[derive(Serialize, Deserialize)]
struct ReadyProfile {
    pid: u32,
    profile: String,
}

struct Signal(HANDLE);

impl Signal {
    fn new(name: &str) -> io::Result<Self> {
        // SAFETY: a private, manual-reset event named with a random nonce;
        // the default security descriptor belongs to the current user.
        unsafe { CreateEventW(None, true, false, &HSTRING::from(name)) }
            .map(Self)
            .map_err(io::Error::other)
    }

    fn open(name: &str) -> io::Result<Self> {
        // SAFETY: opening an existing kernel event grants no new privilege.
        unsafe {
            OpenEventW(
                EVENT_MODIFY_STATE | SYNCHRONIZATION_ACCESS_RIGHTS(0x00100000),
                false,
                &HSTRING::from(name),
            )
        }
        .map(Self)
        .map_err(io::Error::other)
    }

    fn is_set(&self) -> bool {
        // SAFETY: this wrapper owns a live event handle. Zero never blocks.
        unsafe { WaitForSingleObject(self.0, 0) == WAIT_OBJECT_0 }
    }

    fn into_process_handle(self) -> usize {
        let value = self.0 .0 as usize;
        std::mem::forget(self);
        value
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: this wrapper is the sole owner of its kernel handle.
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}

struct Channel {
    launch: Launch,
    ready: Signal,
    stop: Signal,
}

impl Channel {
    fn new(restore: bool) -> io::Result<Self> {
        let mut bytes = [0u8; 16];
        getrandom::fill(&mut bytes).map_err(|error| io::Error::other(error.to_string()))?;
        let nonce: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        let base = format!("velocity-supervisor-{}-{nonce}", std::process::id());
        let directory = std::env::temp_dir().join(&base);
        fs::create_dir(&directory)?;
        let event_base = format!("Local\\{base}");
        let signals: io::Result<(Signal, Signal)> = (|| {
            let ready = Signal::new(&format!("{event_base}-ready"))?;
            let stop = Signal::new(&format!("{event_base}-stop"))?;
            Ok((ready, stop))
        })();
        let (ready, stop) = match signals {
            Ok(pair) => pair,
            Err(error) => {
                remove_channel_dir(&directory);
                return Err(error);
            }
        };
        Ok(Self {
            launch: Launch {
                directory,
                event_base,
                restore,
            },
            ready,
            stop,
        })
    }
}

impl Drop for Channel {
    fn drop(&mut self) {
        remove_channel_dir(&self.launch.directory);
    }
}

struct Worker {
    launch: Launch,
    // Kernel handles are owned until this process exits. Storing their
    // values keeps the static state Send + Sync without transferring CEF
    // or window objects between threads. Windows closes them on exit.
    ready: usize,
    stop: usize,
    marked: AtomicBool,
}

static WORKER: OnceLock<Worker> = OnceLock::new();

fn valid_channel(launch: &Launch) -> bool {
    let Some(base) = launch.directory.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    let Some(rest) = base.strip_prefix("velocity-supervisor-") else {
        return false;
    };
    let Some((pid, nonce)) = rest.split_once('-') else {
        return false;
    };
    pid.parse::<u32>().is_ok_and(|pid| pid != 0)
        && nonce.len() == 32
        && nonce.bytes().all(|byte| byte.is_ascii_hexdigit())
        && launch.event_base == format!("Local\\{base}")
        && fs::symlink_metadata(&launch.directory).is_ok_and(|meta| meta.file_type().is_dir())
        && launch
            .directory
            .parent()
            .and_then(|parent| parent.canonicalize().ok())
            .zip(std::env::temp_dir().canonicalize().ok())
            .is_some_and(|(parent, temporary)| parent == temporary)
}

fn attach_worker() -> bool {
    let encoded = std::env::var(CHANNEL_ENV).ok();
    // SAFETY: Windows environment mutation is thread-safe. Remove the
    // bootstrap value before Chromium or a native messaging host inherits it.
    unsafe {
        std::env::remove_var(CHANNEL_ENV);
    }
    let Some(launch) = encoded
        .and_then(|text| serde_json::from_str::<Launch>(&text).ok())
        .filter(valid_channel)
    else {
        return false;
    };
    let Ok(ready) = Signal::open(&format!("{}-ready", launch.event_base)) else {
        return false;
    };
    let Ok(stop) = Signal::open(&format!("{}-stop", launch.event_base)) else {
        return false;
    };
    WORKER
        .set(Worker {
            launch,
            ready: ready.into_process_handle(),
            stop: stop.into_process_handle(),
            marked: AtomicBool::new(false),
        })
        .is_ok()
}

/// Called once after CLI validation, before the GUI and profile are opened.
/// The UI worker continues; its supervisor returns the worker's exit code.
pub fn bootstrap(args: &Args) -> Option<i32> {
    if attach_worker() || args.self_test.is_some() || args.diagnose {
        return None;
    }
    Some(match supervise(args) {
        Ok(code) => code,
        Err(error) => {
            eprintln!("Velocity recovery supervisor: {error}");
            1
        }
    })
}

fn note(paths: Option<&AppPaths>, message: &str) {
    if let Some(paths) = paths {
        append_supervisor_log(&paths.logs_dir(), message, SUPERVISOR_LOG_LIMIT);
    }
}

/// Appends one supervisor line to `supervisor.log`, rotating to
/// `supervisor.log.old` once the active log reaches `max_bytes`.
fn append_supervisor_log(dir: &Path, message: &str, max_bytes: u64) {
    if fs::create_dir_all(dir).is_err() {
        return;
    }
    let log_path = dir.join("supervisor.log");
    let current_len = match fs::symlink_metadata(&log_path) {
        Ok(meta) if meta.file_type().is_file() => meta.len(),
        Ok(_) => return,
        Err(_) => 0,
    };
    if max_bytes > 0 && current_len >= max_bytes {
        let old_path = dir.join("supervisor.log.old");
        let _ = fs::remove_file(&old_path);
        let _ = fs::rename(&log_path, &old_path);
    }
    if let Ok(mut log) = OpenOptions::new().create(true).append(true).open(&log_path) {
        let _ = writeln!(log, "{} {message}", crate::storage::now_ms());
    }
}

fn supervise(args: &Args) -> io::Result<i32> {
    if args.cef_recovery_probe {
        if let Ok(name) = std::env::var(PROBE_GATE_ENV) {
            let gate = Signal::open(&name)?;
            // SAFETY: this live event is owned by the fixture controller.
            if unsafe { WaitForSingleObject(gate.0, 30_000) } != WAIT_OBJECT_0 {
                return Err(io::Error::other(
                    "the recovery fixture was not released by its controller",
                ));
            }
        }
    }
    let executable = std::env::current_exe()?;
    let paths = AppPaths::resolve(args.user_data_dir.as_deref()).ok();
    let mut budget = RestartBudget::new();
    let mut effective = args.clone();
    let mut restore = false;
    let mut first = true;
    loop {
        let channel = Channel::new(restore)?;
        let forwarded: Vec<OsString> = if first {
            std::env::args_os().skip(1).collect()
        } else {
            arguments(&effective, restore)
        };
        first = false;
        let mut child = Command::new(&executable)
            .args(forwarded)
            .env(
                CHANNEL_ENV,
                serde_json::to_string(&channel.launch).map_err(io::Error::other)?,
            )
            .env_remove(PROBE_GATE_ENV)
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()?;
        let pid = child.id();
        note(
            paths.as_ref(),
            &format!("browser started pid={pid} restored={restore}"),
        );
        // This is a blocking kernel wait, with no periodic wakeups.
        let status = child.wait()?;
        let code = status.code().unwrap_or(1);
        let ready = channel.ready.is_set();
        let stopped = channel.stop.is_set();
        note(
            paths.as_ref(),
            &format!("browser ended pid={pid} code={code} ready={ready} orderly={stopped}"),
        );
        if !should_restart_after_exit(code, ready, stopped) {
            return Ok(code);
        }
        if !budget.allow(Instant::now()) {
            note(
                paths.as_ref(),
                "restart budget exhausted; stopping crash recovery",
            );
            return Ok(code);
        }
        let identity = match fs::read(channel.launch.directory.join("profile.json")) {
            Ok(bytes) => {
                Some(serde_json::from_slice::<ReadyProfile>(&bytes).map_err(io::Error::other)?)
            }
            Err(error) if !ready && error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        if let Some(record) = identity {
            if record.pid != pid || !crate::app::paths::is_valid_profile_id(&record.profile) {
                return Err(io::Error::other(
                    "the exited browser's profile identity is invalid",
                ));
            }
            effective.profile = Some(record.profile);
            // Pinning the profile alone does not mean this run has saved
            // a session. An early private launch must not resurrect old
            // normal windows. Once ready, later startup failures still
            // keep recovery enabled and the intact current snapshot.
            restore |= ready;
        }
    }
}

pub fn restored() -> bool {
    WORKER.get().is_some_and(|worker| worker.launch.restore)
}
pub fn supervised() -> bool {
    WORKER.get().is_some()
}
pub fn needs_ready() -> bool {
    WORKER
        .get()
        .is_some_and(|worker| !worker.marked.load(Ordering::Acquire))
}

fn write_profile_identity(directory: &Path, record: &ReadyProfile) -> io::Result<()> {
    let tmp = directory.join("profile.tmp");
    let target = directory.join("profile.json");
    let bytes = serde_json::to_vec(record).map_err(io::Error::other)?;
    let written = (|| -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&tmp)?;
        file.write_all(&bytes)?;
        file.flush()?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, &target)?;
        Ok(())
    })();
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

/// Pins the selected profile before its database or Chromium is opened.
pub fn identify_profile(profile: &str) -> io::Result<()> {
    let Some(worker) = WORKER.get() else {
        return Ok(());
    };
    let record = ReadyProfile {
        pid: std::process::id(),
        profile: profile.to_string(),
    };
    write_profile_identity(&worker.launch.directory, &record)
}

/// Called only after the non-private session was saved successfully.
pub fn mark_ready() -> io::Result<()> {
    let Some(worker) = WORKER.get() else {
        return Ok(());
    };
    if worker.marked.load(Ordering::Acquire) {
        return Ok(());
    }
    // SAFETY: this event handle is owned for the worker process's lifetime.
    unsafe { SetEvent(HANDLE(worker.ready as *mut _)) }.map_err(io::Error::other)?;
    worker.marked.store(true, Ordering::Release);
    Ok(())
}

pub fn disarm() {
    if let Some(worker) = WORKER.get() {
        // SAFETY: this event handle is owned for the worker process's lifetime.
        unsafe {
            let _ = SetEvent(HANDLE(worker.stop as *mut _));
        }
    }
}

/// A separate browser fixture and its descendants. They enter our private
/// kill-on-close job before the supervisor is released to start Chromium.
pub(crate) struct ProbeProcess {
    child: std::process::Child,
    job: Signal,
    _gate: Signal,
    terminated: Option<Signal>,
}

impl ProbeProcess {
    pub fn spawn(root: &Path, urls: &[String]) -> io::Result<Self> {
        use std::{mem::size_of, os::windows::io::AsRawHandle};
        use windows::Win32::System::JobObjects::{
            AssignProcessToJobObject, CreateJobObjectW, JobObjectExtendedLimitInformation,
            SetInformationJobObject, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
            JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE,
        };
        let channel = Channel::new(false)?;
        let gate_name = format!("{}-fixture-gate", channel.launch.event_base);
        let gate = Signal::new(&gate_name)?;
        // SAFETY: an unnamed job owned only by this fixture controller.
        let job = Signal(unsafe { CreateJobObjectW(None, None) }.map_err(io::Error::other)?);
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        // SAFETY: limits is the documented structure for this information class.
        unsafe {
            SetInformationJobObject(
                job.0,
                JobObjectExtendedLimitInformation,
                &limits as *const _ as *const _,
                size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>() as u32,
            )
        }
        .map_err(io::Error::other)?;
        let mut child = Command::new(std::env::current_exe()?)
            .args(["--user-data-dir"])
            .arg(root)
            .args(["--private", "--cef-recovery-probe", "--log-level", "debug"])
            .args(urls)
            .env(PROBE_GATE_ENV, &gate_name)
            .env_remove(CHANNEL_ENV)
            .creation_flags(CREATE_NO_WINDOW.0)
            .spawn()?;
        // The child's supervisor is waiting at the gate and has no browser
        // child yet, so assignment cannot race with a subprocess escaping.
        let assigned = unsafe { AssignProcessToJobObject(job.0, HANDLE(child.as_raw_handle())) };
        if let Err(error) = assigned {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::other(error));
        }
        // SAFETY: the live gate is owned until this fixture is dropped.
        unsafe { SetEvent(gate.0) }.map_err(io::Error::other)?;
        Ok(Self {
            child,
            job,
            _gate: gate,
            terminated: None,
        })
    }

    pub fn terminate_worker(&mut self, pid: u32) -> io::Result<()> {
        use windows::Win32::System::{
            JobObjects::IsProcessInJob,
            Threading::{
                OpenProcess, TerminateProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE,
            },
        };
        if pid == self.child.id() || pid == std::process::id() {
            return Err(io::Error::other(
                "the recovery probe identified a controller, not its browser",
            ));
        }
        // SAFETY: query/terminate access only, checked against our own job.
        let process = Signal(
            unsafe {
                OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                    false,
                    pid,
                )
            }
            .map_err(io::Error::other)?,
        );
        let mut in_job = windows::core::BOOL::default();
        // SAFETY: both handles are live and in_job is a valid out parameter.
        unsafe { IsProcessInJob(process.0, Some(self.job.0), &mut in_job) }
            .map_err(io::Error::other)?;
        if !in_job.as_bool() {
            return Err(io::Error::other(
                "the reported process is outside the recovery fixture's job",
            ));
        }
        // SAFETY: this is our fixture's browser, never the user's browser.
        unsafe { TerminateProcess(process.0, 0xC0000005) }.map_err(io::Error::other)?;
        // Holding this handle prevents reuse of the terminated process id.
        self.terminated = Some(process);
        Ok(())
    }

    pub fn exited(&mut self) -> io::Result<Option<i32>> {
        Ok(self
            .child
            .try_wait()?
            .map(|status| status.code().unwrap_or(1)))
    }
}

#[cfg(test)]
mod tests {
    use super::{
        append_supervisor_log, should_restart_after_exit, STATUS_CONTROL_C_EXIT,
        STATUS_DLL_INIT_FAILED_LOGOFF,
    };

    #[test]
    fn supervisor_restart_policy_ignores_clean_ctrl_c_and_logoff_exits() {
        assert!(!should_restart_after_exit(0, true, false));
        assert!(!should_restart_after_exit(1, true, true));
        assert!(!should_restart_after_exit(
            0xC000_0005u32 as i32,
            true,
            true
        ));
        assert!(!should_restart_after_exit(
            STATUS_CONTROL_C_EXIT as i32,
            true,
            false
        ));
        assert!(!should_restart_after_exit(
            STATUS_CONTROL_C_EXIT as i32,
            false,
            false
        ));
        assert!(!should_restart_after_exit(
            STATUS_DLL_INIT_FAILED_LOGOFF as i32,
            true,
            false
        ));
        assert!(!should_restart_after_exit(1, false, false));
        assert!(should_restart_after_exit(1, true, false));
        assert!(should_restart_after_exit(
            0xC000_0005u32 as i32,
            false,
            false
        ));
        assert!(should_restart_after_exit(
            0xC000_0409u32 as i32,
            true,
            false
        ));
    }

    #[test]
    fn supervisor_log_rotates_to_old_when_limit_is_reached() {
        let dir = tempfile::tempdir().unwrap();
        let active = dir.path().join("supervisor.log");
        let old = dir.path().join("supervisor.log.old");

        append_supervisor_log(dir.path(), "first entry", 40);
        let first_len = std::fs::metadata(&active).unwrap().len();
        assert!(first_len > 0);
        assert!(!old.exists());

        // Write enough to cross the cap and trigger rotation on the next entry.
        append_supervisor_log(dir.path(), &"x".repeat(40), 40);
        append_supervisor_log(dir.path(), "after rotation", 40);

        let old_text = std::fs::read_to_string(&old).unwrap();
        let active_text = std::fs::read_to_string(&active).unwrap();
        assert!(old_text.contains("first entry"));
        assert!(active_text.contains("after rotation"));
        assert!(!active_text.contains("first entry"));
    }

    #[test]
    fn valid_channel_rejects_bad_names_and_wrong_parent() {
        use super::{remove_channel_dir, valid_channel, Launch};
        let nonce = "0123456789abcdef0123456789abcdef";
        let base = format!("velocity-supervisor-{}-{nonce}", std::process::id());
        let dir = std::env::temp_dir().join(&base);
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir(&dir).unwrap();
        let good = Launch {
            directory: dir.clone(),
            event_base: format!("Local\\{base}"),
            restore: false,
        };
        assert!(valid_channel(&good));
        // Wrong event_base.
        assert!(!valid_channel(&Launch {
            event_base: "Local\\other".into(),
            directory: dir.clone(),
            restore: false,
        }));
        // Non-empty unexpected file prevents remove_channel_dir from deleting it.
        let foreign = dir.join("keep.txt");
        std::fs::write(&foreign, b"x").unwrap();
        std::fs::write(dir.join("profile.tmp"), b"{}").unwrap();
        remove_channel_dir(&dir);
        assert!(foreign.exists());
        assert!(!dir.join("profile.tmp").exists());
        std::fs::remove_file(&foreign).unwrap();
        remove_channel_dir(&dir);
        assert!(!dir.exists());

        // Zero PID and non-hex nonce rejected even if directory exists.
        let bad_dir = std::env::temp_dir().join(format!("velocity-supervisor-0-{nonce}"));
        let _ = std::fs::create_dir(&bad_dir);
        assert!(!valid_channel(&Launch {
            directory: bad_dir.clone(),
            event_base: format!("Local\\velocity-supervisor-0-{nonce}"),
            restore: false,
        }));
        let _ = std::fs::remove_dir(&bad_dir);
    }

    #[test]
    fn write_profile_identity_replaces_existing_file_without_tmp_leftover() {
        use super::{write_profile_identity, ReadyProfile};
        let dir = tempfile::tempdir().unwrap();
        let first = ReadyProfile {
            pid: 100,
            profile: "default".into(),
        };
        let second = ReadyProfile {
            pid: 200,
            profile: "work".into(),
        };
        write_profile_identity(dir.path(), &first).unwrap();
        write_profile_identity(dir.path(), &second).unwrap();
        let saved: ReadyProfile =
            serde_json::from_slice(&std::fs::read(dir.path().join("profile.json")).unwrap())
                .unwrap();
        assert_eq!(saved.pid, 200);
        assert_eq!(saved.profile, "work");
        assert!(!dir.path().join("profile.tmp").exists());
    }

    #[test]
    fn supervisor_log_with_zero_limit_does_not_rotate_every_line() {
        let dir = tempfile::tempdir().unwrap();
        append_supervisor_log(dir.path(), "first", 0);
        append_supervisor_log(dir.path(), "second", 0);
        assert!(!dir.path().join("supervisor.log.old").exists());
        let text = std::fs::read_to_string(dir.path().join("supervisor.log")).unwrap();
        assert!(text.contains("first") && text.contains("second"));
    }
}
