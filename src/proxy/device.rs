//! The identity this installation shows to a subscription server.
//!
//! Many VPN subscriptions count devices, and give their keys only to devices
//! they have counted. Such a server asks the client for a device identifier,
//! the `x-hwid` header; without it the answer is a notice that the
//! application does not support device control, and no keys. Velocity makes
//! up its own identifier: 16 random bytes, written once to `device-id` in the
//! data root and kept there. It is never taken from the hardware. It leaves
//! this computer only in requests to the subscription server the user asked
//! for, and only when that fetch is made with the device option.

use std::{
    fmt, fs,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
};

/// The file in the data root that keeps the identifier.
const FILE: &str = "device-id";
/// The name the panel's list of devices shows for this application.
const MODEL: &str = "Velocity";

/// What a subscription request says about the device.
#[derive(Clone, PartialEq, Eq)]
pub struct DeviceHeaders {
    /// `x-hwid`: 32 lowercase hex digits. Panels take 10 to 64 letters,
    /// digits, `=` and `-`.
    pub hwid: String,
    /// `x-device-os`: the system, for the panel's list of devices.
    pub os: &'static str,
}

impl DeviceHeaders {
    /// The headers in the order they are sent.
    pub fn pairs(&self) -> [(&'static str, &str); 3] {
        [
            ("x-hwid", self.hwid.as_str()),
            ("x-device-os", self.os),
            ("x-device-model", MODEL),
        ]
    }

    /// The headers of this installation: its identifier is read from `root`,
    /// or made and kept there.
    pub fn for_this_install(root: &Path) -> io::Result<DeviceHeaders> {
        Ok(DeviceHeaders {
            hwid: identifier(root)?,
            os: os_name(),
        })
    }
}

impl fmt::Debug for DeviceHeaders {
    /// The identifier is never printed: not into a log, nor into a failure
    /// message of a test.
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DeviceHeaders")
            .field("hwid", &"<hidden>")
            .field("os", &"<hidden>")
            .finish()
    }
}

/// Held while an identifier is read or published in this process. Every call
/// names its temporary file the same way, so two threads must not write one
/// at the same time.
static PUBLISHING: Mutex<()> = Mutex::new(());

/// The identifier kept in `root`: read if it is there and well formed, else
/// made and kept there.
///
/// A new identifier is written and synced to a temporary file of its own in
/// `root`, which is then linked to the name `device-id`. The link fails when
/// that name is taken, so two instances that start at once agree on one
/// identifier, and no reader sees a file that is only partly written. The
/// temporary file is removed on every path. Where the filesystem has no hard
/// links (FAT, exFAT, some removable media) the identifier is written into
/// `device-id` in place instead. That write is not atomic: a reader that finds
/// the file only partly written takes it for damage.
///
/// A damaged `device-id` (not well formed, or not text at all) is removed
/// (best effort) and replaced. That replacement is not coordinated across
/// processes: two processes that start together with a damaged file can end
/// with different identifiers. Any other read error is returned, and the file
/// is kept.
pub fn identifier(root: &Path) -> io::Result<String> {
    let _turn = PUBLISHING.lock().unwrap_or_else(PoisonError::into_inner);
    let path = root.join(FILE);
    match fs::read_to_string(&path) {
        Ok(text) if well_formed(text.trim()) => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                // Best effort: the identifier is for this user alone, so its file is
                // made owner-only even when it was made with looser permissions.
                let _ = fs::set_permissions(&path, fs::Permissions::from_mode(0o600));
            }
            return Ok(text.trim().to_string());
        }
        // A missing identifier is made below.
        Err(err) if err.kind() == io::ErrorKind::NotFound => {}
        // Text that is not a well formed identifier is damaged: it is removed (best
        // effort) and replaced.
        Ok(_) => {
            let _ = fs::remove_file(&path);
        }
        // Bytes that are not text are damaged as well.
        Err(err) if err.kind() == io::ErrorKind::InvalidData => {
            let _ = fs::remove_file(&path);
        }
        // Any other read error, such as a permission problem, keeps the file.
        Err(err) => return Err(err),
    }
    fs::create_dir_all(root)?;
    let fresh = random_identifier()?;
    let temporary = write_temporary(root, &fresh)?;
    match fs::hard_link(&temporary.path, &path) {
        Ok(()) => Ok(fresh),
        // Another instance published one a moment ago: that one is the identifier.
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => published(&path),
        // Any other error: without hard links (FAT, exFAT, some removable media) the
        // identifier is written in place instead.
        Err(_) => match write_new(&path, &fresh) {
            Ok(()) => Ok(fresh),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => published(&path),
            Err(err) => Err(err),
        },
    }
}

/// The identifier that another instance published at `path`. A file there that
/// is not well formed is damaged, which is an error.
fn published(path: &Path) -> io::Result<String> {
    match fs::read_to_string(path) {
        Ok(text) if well_formed(text.trim()) => Ok(text.trim().to_string()),
        _ => Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "the device identifier is damaged",
        )),
    }
}

/// A file that is removed when this value is dropped.
struct Temporary {
    path: PathBuf,
}

impl Drop for Temporary {
    fn drop(&mut self) {
        let _ = fs::remove_file(&self.path);
    }
}

/// Writes `text` to a new file `device-id.<process id>.tmp` in `root`, synced
/// to disk, readable by its owner only on Unix. A file of that name left by an
/// earlier crash is removed first (best effort): calls in this process are
/// serialised, so no other call is using it. The returned guard removes the
/// file when it is dropped.
fn write_temporary(root: &Path, text: &str) -> io::Result<Temporary> {
    let temporary = Temporary {
        path: root.join(format!("{FILE}.{}.tmp", std::process::id())),
    };
    let _ = fs::remove_file(&temporary.path);
    write_new(&temporary.path, text)?;
    Ok(temporary)
}

/// Writes `text` to a new file at `path`, synced to disk, readable by its owner
/// only on Unix. It fails with `AlreadyExists` when `path` is taken.
fn write_new(path: &Path, text: &str) -> io::Result<()> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options.open(path)?;
    file.write_all(text.as_bytes())?;
    file.sync_all()
}

fn random_identifier() -> io::Result<String> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes)
        .map_err(|err| io::Error::other(format!("no random bytes: {err}")))?;
    Ok(bytes.iter().map(|byte| format!("{byte:02x}")).collect())
}

fn well_formed(text: &str) -> bool {
    text.len() == 32
        && text
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
}

/// The system's name, as the panel's list of devices shows it.
pub fn os_name() -> &'static str {
    match std::env::consts::OS {
        "windows" => "Windows",
        "linux" => "Linux",
        "macos" => "macOS",
        _ => "Other",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_identifier_is_random_hex_and_kept_in_the_root() {
        let root = tempfile::tempdir().unwrap();
        let first = identifier(root.path()).unwrap();
        assert!(well_formed(&first), "{first}");
        // The same root gives the same identifier from then on.
        assert_eq!(identifier(root.path()).unwrap(), first);
        // Another root gets another one: nothing is derived from the machine.
        let other = tempfile::tempdir().unwrap();
        assert_ne!(identifier(other.path()).unwrap(), first);
    }

    #[test]
    fn a_damaged_identifier_is_replaced() {
        let root = tempfile::tempdir().unwrap();
        std::fs::write(root.path().join(FILE), "not an identifier").unwrap();
        let id = identifier(root.path()).unwrap();
        assert!(well_formed(&id));
        assert_eq!(std::fs::read_to_string(root.path().join(FILE)).unwrap(), id);
    }

    #[test]
    fn the_headers_are_in_the_panel_format() {
        let headers = DeviceHeaders {
            hwid: "0123456789abcdef0123456789abcdef".into(),
            os: "Windows",
        };
        let pairs = headers.pairs();
        assert_eq!(pairs[0], ("x-hwid", "0123456789abcdef0123456789abcdef"));
        assert_eq!(pairs[1], ("x-device-os", "Windows"));
        assert_eq!(pairs[2], ("x-device-model", MODEL));
        assert!(pairs.iter().all(|(_, value)| !value.contains(['\r', '\n'])));
    }

    #[test]
    fn threads_that_start_together_agree_on_one_identifier() {
        const THREADS: usize = 8;
        let root = tempfile::tempdir().unwrap();
        let start = std::sync::Barrier::new(THREADS);
        let ids: Vec<String> = std::thread::scope(|scope| {
            let handles: Vec<_> = (0..THREADS)
                .map(|_| {
                    let (start, root) = (&start, root.path());
                    scope.spawn(move || {
                        start.wait();
                        identifier(root).unwrap()
                    })
                })
                .collect();
            handles
                .into_iter()
                .map(|handle| handle.join().unwrap())
                .collect()
        });
        assert!(well_formed(&ids[0]), "the identifier is not well formed");
        assert!(ids.iter().all(|id| *id == ids[0]), "the threads disagree");
        let kept = std::fs::read_to_string(root.path().join(FILE)).unwrap();
        assert!(kept == ids[0], "the file keeps another identifier");
    }

    #[test]
    fn a_damaged_identifier_is_replaced_and_no_temporary_file_is_left() {
        for damaged in [&b"not an identifier"[..], &[0xff, 0xfe, 0x00][..]] {
            let root = tempfile::tempdir().unwrap();
            std::fs::write(root.path().join(FILE), damaged).unwrap();
            let id = identifier(root.path()).unwrap();
            assert!(well_formed(&id), "the identifier is not well formed");
            let kept = std::fs::read_to_string(root.path().join(FILE)).unwrap();
            assert!(kept == id, "the file keeps another identifier");
            let leftovers: Vec<_> = std::fs::read_dir(root.path())
                .unwrap()
                .map(|entry| entry.unwrap().file_name())
                .filter(|name| name.to_string_lossy().ends_with(".tmp"))
                .collect();
            assert!(leftovers.is_empty(), "{leftovers:?}");
        }
    }

    #[cfg(unix)]
    #[test]
    fn the_identifier_file_is_readable_by_its_owner_only() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        identifier(root.path()).unwrap();
        let mode = std::fs::metadata(root.path().join(FILE))
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[cfg(unix)]
    #[test]
    fn a_readable_identifier_keeps_its_value_and_gets_owner_only_mode() {
        use std::os::unix::fs::PermissionsExt;
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        let kept = "0123456789abcdef0123456789abcdef";
        std::fs::write(&path, kept).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            identifier(root.path()).unwrap() == kept,
            "the identifier changed"
        );
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }

    #[test]
    fn a_stale_temporary_file_does_not_block_the_first_call() {
        let root = tempfile::tempdir().unwrap();
        let stale = root
            .path()
            .join(format!("{FILE}.{}.tmp", std::process::id()));
        std::fs::write(&stale, "garbage left by a crash").unwrap();
        let id = identifier(root.path()).unwrap();
        assert!(well_formed(&id), "the identifier is not well formed");
        let leftovers: Vec<_> = std::fs::read_dir(root.path())
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .filter(|name| name.to_string_lossy().ends_with(".tmp"))
            .collect();
        assert!(leftovers.is_empty(), "{leftovers:?}");
    }

    #[test]
    fn a_device_id_that_cannot_be_read_is_kept() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join(FILE);
        std::fs::create_dir(&path).unwrap();
        assert!(identifier(root.path()).is_err());
        assert!(path.is_dir(), "the directory was removed");
    }

    #[test]
    fn the_identifier_is_never_printed() {
        let headers = DeviceHeaders {
            hwid: "0123456789abcdef0123456789abcdef".into(),
            os: "Windows",
        };
        let shown = format!("{headers:?}");
        assert!(
            !shown.contains("0123456789abcdef"),
            "the identifier is printed"
        );
        assert!(shown.contains("<hidden>"), "{shown}");
    }
}
