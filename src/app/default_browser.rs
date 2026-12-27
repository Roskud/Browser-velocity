//! Velocity as the default browser of Windows.
//!
//! Windows 10 and 11 do not let an application make itself the default
//! browser, and show no system dialog for it that an application could
//! call: the choice is the user's, made in Settings, and protected by a
//! hash only Windows computes - an application that writes the choice into
//! the registry itself has it reset. What an application can do, and what
//! this module does, is:
//!
//! * register as a browser, for this user only (`HKEY_CURRENT_USER`, no
//!   administrator rights): a program that can open `http` and `https`
//!   addresses, so that Windows lists it among the browsers to choose from
//!   ([`registration`]);
//! * tell whether it is the browser Windows opens web addresses with
//!   ([`is_default`]);
//! * open the page of Settings where the choice is made - on Windows 11 at
//!   Velocity's own entry, where one button makes it the default
//!   ([`SETTINGS_URI`]).
//!
//! The installer registers the same keys (and its uninstaller removes
//! them); the browser writes them again whenever the user asks to make it
//! the default, so that they name the copy of `velocity.exe` that asked.

use std::path::Path;

/// The name Windows lists the browser under, and the name of its entry in
/// `RegisteredApplications` that the Settings page is opened at.
pub const APP_NAME: &str = "Velocity Browser";

/// The key of the browser under `Software\Clients\StartMenuInternet`.
pub const CLIENT_KEY: &str = "VelocityBrowser";

/// The ProgID web addresses are opened with.
pub const PROG_ID: &str = "VelocityURL";

/// The page of Windows Settings where the default apps are chosen, at
/// Velocity's own entry. Windows 10, and Windows 11 before that entry could
/// be opened directly, show the page of default apps itself: the browser is
/// chosen there under "Web browser".
pub const SETTINGS_URI: &str = "ms-settings:defaultapps?registeredAppUser=Velocity%20Browser";

/// The protocols Velocity offers to open. (Local `.html` files are not
/// claimed: whether they open at all depends on a setting of the browser.)
pub const PROTOCOLS: &[&str] = &["http", "https"];

/// One value to write under `HKEY_CURRENT_USER`: a string (`REG_SZ`), named,
/// or the key's default value when `name` is empty.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RegValue {
    pub key: String,
    pub name: &'static str,
    pub data: String,
}

/// Where the browser's registration lives, for removing it whole: the
/// ProgID and the client key (`RegisteredApplications` holds one value).
pub fn registration_keys() -> [String; 2] {
    [
        format!(r"Software\Classes\{PROG_ID}"),
        format!(r"Software\Clients\StartMenuInternet\{CLIENT_KEY}"),
    ]
}

/// Everything that registers `exe` as a browser for this user.
pub fn registration(exe: &Path) -> Vec<RegValue> {
    let exe = exe.display().to_string();
    let icon = format!("\"{exe}\",0");
    // `--` ends the options: what Windows puts in place of %1 is an
    // address, never a switch, whatever it starts with.
    let open_url = format!("\"{exe}\" -- \"%1\"");
    let open = format!("\"{exe}\"");
    let description = "A fast, privacy-focused browser";
    let prog = format!(r"Software\Classes\{PROG_ID}");
    let client = format!(r"Software\Clients\StartMenuInternet\{CLIENT_KEY}");
    let capabilities = format!(r"{client}\Capabilities");
    let value = |key: &str, name: &'static str, data: &str| RegValue {
        key: key.to_string(),
        name,
        data: data.to_string(),
    };
    let mut values = vec![
        // What a web address is opened with.
        value(&prog, "", &format!("{APP_NAME} URL")),
        value(&prog, "FriendlyTypeName", &format!("{APP_NAME} URL")),
        value(&format!(r"{prog}\Application"), "ApplicationName", APP_NAME),
        value(&format!(r"{prog}\Application"), "ApplicationIcon", &icon),
        value(
            &format!(r"{prog}\Application"),
            "ApplicationDescription",
            description,
        ),
        value(&format!(r"{prog}\DefaultIcon"), "", &icon),
        value(&format!(r"{prog}\shell\open\command"), "", &open_url),
        // The browser itself, as Windows lists browsers.
        value(&client, "", APP_NAME),
        value(&format!(r"{client}\DefaultIcon"), "", &icon),
        value(&format!(r"{client}\shell\open\command"), "", &open),
        value(&capabilities, "ApplicationName", APP_NAME),
        value(&capabilities, "ApplicationIcon", &icon),
        value(&capabilities, "ApplicationDescription", description),
        value(
            &format!(r"{capabilities}\StartMenu"),
            "StartMenuInternet",
            CLIENT_KEY,
        ),
    ];
    for protocol in PROTOCOLS {
        values.push(value(
            &format!(r"{capabilities}\URLAssociations"),
            protocol,
            PROG_ID,
        ));
    }
    values.push(value(
        r"Software\RegisteredApplications",
        APP_NAME,
        &capabilities,
    ));
    values
}

/// Is `prog_id` - what Windows opens a protocol with - Velocity's?
pub fn is_ours(prog_id: &str) -> bool {
    prog_id.trim().eq_ignore_ascii_case(PROG_ID)
}

/// Registers the running copy of the browser as a browser for this user.
#[cfg(windows)]
pub fn register() -> std::io::Result<()> {
    let exe = std::env::current_exe()?;
    for value in registration(&exe) {
        win::set_string(&value.key, value.name, &value.data)?;
    }
    win::announce_association_change();
    Ok(())
}

#[cfg(not(windows))]
pub fn register() -> std::io::Result<()> {
    Err(std::io::Error::new(
        std::io::ErrorKind::Unsupported,
        "there is no default browser to choose on this system",
    ))
}

/// Does Windows open web addresses (`http` and `https`) with Velocity?
/// `None` where that cannot be told: not Windows, or Windows did not say.
#[cfg(windows)]
pub fn is_default() -> Option<bool> {
    let mut ours = true;
    for protocol in PROTOCOLS {
        // A protocol with no default at all is not Velocity's either.
        ours &= win::protocol_prog_id(protocol).is_some_and(|id| is_ours(&id));
    }
    Some(ours)
}

#[cfg(not(windows))]
pub fn is_default() -> Option<bool> {
    None
}

/// Can the browser be made the default on this system at all?
pub const fn supported() -> bool {
    cfg!(windows)
}

/// A string value under `HKEY_CURRENT_USER`, if there is one.
#[cfg(windows)]
pub fn read_string(key: &str, name: &str) -> Option<String> {
    win::get_string(key, name)
}

/// Writes a string value under `HKEY_CURRENT_USER`, creating its key.
#[cfg(windows)]
pub fn write_string(key: &str, name: &str, data: &str) -> std::io::Result<()> {
    win::set_string(key, name, data)
}

#[cfg(windows)]
mod win {
    use std::io;

    use windows::{
        core::{HSTRING, PCWSTR, PWSTR},
        Win32::{
            System::Registry::{
                RegCloseKey, RegCreateKeyExW, RegGetValueW, RegSetValueExW, HKEY,
                HKEY_CURRENT_USER, KEY_SET_VALUE, REG_OPTION_NON_VOLATILE, REG_SZ, RRF_RT_REG_SZ,
            },
            UI::Shell::{
                AssocQueryStringW, SHChangeNotify, ASSOCF_IS_PROTOCOL, ASSOCSTR_PROGID,
                SHCNE_ASSOCCHANGED, SHCNF_IDLIST,
            },
        },
    };

    /// Reads one string value under `HKEY_CURRENT_USER`.
    pub fn get_string(key: &str, name: &str) -> Option<String> {
        let key = HSTRING::from(key);
        let name = HSTRING::from(name);
        let mut buffer = vec![0u16; 1024];
        let mut bytes = (buffer.len() * 2) as u32;
        // SAFETY: the names are NUL-terminated wide strings that outlive the
        // call; the buffer and its length in bytes describe the same memory.
        let read = unsafe {
            RegGetValueW(
                HKEY_CURRENT_USER,
                &key,
                &name,
                RRF_RT_REG_SZ,
                None,
                Some(buffer.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
        };
        if read.is_err() {
            return None;
        }
        let chars = (bytes as usize / 2).min(buffer.len());
        let end = buffer[..chars]
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(chars);
        Some(String::from_utf16_lossy(&buffer[..end]))
    }

    /// Writes one string value under `HKEY_CURRENT_USER`, creating its key.
    pub fn set_string(key: &str, name: &str, data: &str) -> io::Result<()> {
        let mut handle = HKEY::default();
        // SAFETY: the key name is a valid NUL-terminated wide string that
        // outlives the call, and `handle` receives the opened key.
        let created = unsafe {
            RegCreateKeyExW(
                HKEY_CURRENT_USER,
                &HSTRING::from(key),
                None,
                PCWSTR::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                None,
                &mut handle,
                None,
            )
        };
        if created.is_err() {
            return Err(io::Error::from_raw_os_error(created.0 as i32));
        }
        // REG_SZ data is the UTF-16 text with its terminating NUL, in bytes.
        let bytes: Vec<u8> = data
            .encode_utf16()
            .chain(std::iter::once(0))
            .flat_map(u16::to_le_bytes)
            .collect();
        let name = HSTRING::from(name);
        // SAFETY: `handle` is the key just opened; the name and the data
        // outlive the call. The key is closed whatever the outcome.
        let written = unsafe {
            let written = RegSetValueExW(
                handle,
                if name.is_empty() {
                    PCWSTR::null()
                } else {
                    PCWSTR(name.as_ptr())
                },
                None,
                REG_SZ,
                Some(&bytes),
            );
            let _ = RegCloseKey(handle);
            written
        };
        if written.is_err() {
            return Err(io::Error::from_raw_os_error(written.0 as i32));
        }
        Ok(())
    }

    /// Tells the shell that what opens what has changed, so that the list
    /// of browsers in Settings includes this one at once.
    pub fn announce_association_change() {
        // SAFETY: a notification without items.
        unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    }

    /// The ProgID Windows opens `protocol` with for this user, if any.
    pub fn protocol_prog_id(protocol: &str) -> Option<String> {
        let protocol = HSTRING::from(protocol);
        let mut buffer = [0u16; 256];
        let mut length = buffer.len() as u32;
        // SAFETY: the buffer and its length in characters describe the same
        // memory, which outlives the call.
        let result = unsafe {
            AssocQueryStringW(
                ASSOCF_IS_PROTOCOL,
                ASSOCSTR_PROGID,
                &protocol,
                PCWSTR::null(),
                Some(PWSTR(buffer.as_mut_ptr())),
                &mut length,
            )
        };
        if result.is_err() {
            return None;
        }
        let end = buffer.iter().position(|c| *c == 0).unwrap_or(buffer.len());
        Some(String::from_utf16_lossy(&buffer[..end]))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const EXE: &str = r"C:\Users\me\AppData\Local\Programs\Velocity Browser\velocity.exe";

    fn find<'a>(values: &'a [RegValue], key: &str, name: &str) -> Option<&'a str> {
        values
            .iter()
            .find(|value| value.key == key && value.name == name)
            .map(|value| value.data.as_str())
    }

    #[test]
    fn web_addresses_are_claimed_through_the_prog_id() {
        let values = registration(Path::new(EXE));
        let associations =
            r"Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities\URLAssociations";
        assert_eq!(find(&values, associations, "http"), Some(PROG_ID));
        assert_eq!(find(&values, associations, "https"), Some(PROG_ID));
        // Nothing but web addresses: no file types, no other protocols.
        assert_eq!(
            values
                .iter()
                .filter(|value| value.key == associations)
                .count(),
            PROTOCOLS.len()
        );
        // The entry Settings is opened at points at those capabilities.
        assert_eq!(
            find(&values, r"Software\RegisteredApplications", APP_NAME),
            Some(r"Software\Clients\StartMenuInternet\VelocityBrowser\Capabilities")
        );
        assert!(SETTINGS_URI.ends_with(&APP_NAME.replace(' ', "%20")));
    }

    #[test]
    fn an_address_is_handed_over_as_an_address_never_as_a_switch() {
        let values = registration(Path::new(EXE));
        let command = find(
            &values,
            r"Software\Classes\VelocityURL\shell\open\command",
            "",
        );
        // The path is quoted (it has spaces), and `--` ends the options
        // before the address Windows substitutes.
        assert_eq!(command, Some(format!("\"{EXE}\" -- \"%1\"").as_str()));
        let started = find(
            &values,
            r"Software\Clients\StartMenuInternet\VelocityBrowser\shell\open\command",
            "",
        );
        assert_eq!(started, Some(format!("\"{EXE}\"").as_str()));
        // What `--` promises, as the browser reads its command line.
        let args = crate::app::args::Args::parse(["--", "--private"]).unwrap();
        assert!(!args.private);
        assert_eq!(args.urls, ["--private"]);
    }

    #[test]
    fn every_value_is_below_the_keys_an_uninstall_removes() {
        let keys = registration_keys();
        for value in registration(Path::new(EXE)) {
            let removed = keys
                .iter()
                .any(|key| value.key == *key || value.key.starts_with(&format!(r"{key}\")));
            let listed = value.key == r"Software\RegisteredApplications" && value.name == APP_NAME;
            assert!(removed || listed, "{value:?} would be left behind");
        }
    }

    #[test]
    fn the_installer_registers_and_removes_exactly_the_same() {
        let script = include_str!("../../installer/velocity.nsi");
        let quoted = |text: &str| {
            if text.contains('"') {
                format!("'{text}'")
            } else {
                format!("\"{text}\"")
            }
        };
        let values = registration(Path::new(r"$INSTDIR\velocity.exe"));
        for value in &values {
            let line = format!(
                "WriteRegStr HKCU \"{}\" \"{}\" {}",
                value.key,
                value.name,
                quoted(&value.data)
            );
            assert!(
                script.lines().any(|candidate| candidate.trim() == line),
                "installer/velocity.nsi does not write {line}"
            );
        }
        // Nothing more under those keys than the browser writes itself.
        let written = script
            .lines()
            .filter(|line| {
                let line = line.trim();
                line.starts_with("WriteRegStr HKCU")
                    && (registration_keys()
                        .iter()
                        .any(|key| line.contains(key.as_str()))
                        || line.contains(r"Software\RegisteredApplications"))
            })
            .count();
        assert_eq!(written, values.len());
        for key in registration_keys() {
            assert!(
                script.contains(&format!("DeleteRegKey HKCU \"{key}\"")),
                "the uninstaller leaves {key} behind"
            );
        }
        assert!(script.contains(&format!(
            "DeleteRegValue HKCU \"Software\\RegisteredApplications\" \"{APP_NAME}\""
        )));
    }

    #[test]
    fn the_prog_id_is_recognized_however_windows_spells_it() {
        assert!(is_ours("VelocityURL"));
        assert!(is_ours("velocityurl"));
        assert!(is_ours("  VelocityURL  "));
        assert!(!is_ours("ChromeHTML"));
        assert!(!is_ours("MSEdgeHTM"));
        assert!(!is_ours("VelocityURL.evil"));
        assert!(!is_ours(""));
    }

    #[test]
    fn registration_handles_unicode_paths_and_unique_keys() {
        let exe = Path::new(r"C:\Пользователи\Олег\Velocity Browser\velocity.exe");
        let values = registration(exe);
        assert!(!values.is_empty());
        let mut seen = std::collections::HashSet::new();
        for value in &values {
            assert!(
                seen.insert((value.key.as_str(), value.name)),
                "duplicate registry entry: {value:?}"
            );
        }
        assert!(values.iter().any(|v| v
            .data
            .contains(r"C:\Пользователи\Олег\Velocity Browser\velocity.exe")));
    }
}
