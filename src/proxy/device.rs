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
    fs,
    io::{self, Write},
    path::Path,
};

/// The file in the data root that keeps the identifier.
const FILE: &str = "device-id";
/// The name the panel's list of devices shows for this application.
const MODEL: &str = "Velocity";

/// What a subscription request says about the device.
#[derive(Clone, Debug, PartialEq, Eq)]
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

/// The identifier kept in `root`: read if it is there and well formed, else
/// made and written. It is written only when there is no file yet, so two
/// instances that start at once agree on one identifier.
pub fn identifier(root: &Path) -> io::Result<String> {
    let path = root.join(FILE);
    match fs::read_to_string(&path) {
        Ok(text) if well_formed(text.trim()) => return Ok(text.trim().to_string()),
        // A damaged file is replaced; a missing one is made below.
        Ok(_) => {
            let _ = fs::remove_file(&path);
        }
        Err(_) => {}
    }
    fs::create_dir_all(root)?;
    let fresh = random_identifier()?;
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&path)
    {
        Ok(mut file) => {
            file.write_all(fresh.as_bytes())?;
            file.sync_all()?;
            Ok(fresh)
        }
        // Another instance made one a moment ago: that one is the identifier.
        Err(err) if err.kind() == io::ErrorKind::AlreadyExists => match fs::read_to_string(&path) {
            Ok(text) if well_formed(text.trim()) => Ok(text.trim().to_string()),
            _ => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "the device identifier is damaged",
            )),
        },
        Err(err) => Err(err),
    }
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
}
