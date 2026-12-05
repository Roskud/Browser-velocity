//! Checking GitHub for a newer release, and (on Windows) fetching and
//! running its installer.
//!
//! The browser asks GitHub's API for the latest release of its own
//! repository, compares that version with its own, and - if the user wants
//! it - fetches the installer and runs it. Nothing is downloaded or run
//! without the user's action; the installer's bytes are checked against the
//! `SHA256SUMS.txt` published beside it before it is run.
//!
//! This module is the pure part: building the addresses, reading the API's
//! answer, comparing versions and verifying a download. Carrying it out -
//! fetching through the browser's own network path and launching the
//! installer - is in [`commands`] (Windows only).

use std::time::Duration;

use serde::Serialize;

#[cfg(shell)]
pub mod commands;

/// The repository releases are published to.
pub const REPO: &str = "Roskud/Browser-velocity";

/// The address of the latest release, through GitHub's API.
pub fn latest_release_url() -> url::Url {
    url::Url::parse(&format!(
        "https://api.github.com/repos/{REPO}/releases/latest"
    ))
    .expect("a fixed address")
}

/// The address of the newest releases, pre-releases among them, through
/// GitHub's API: the build on Servo looks for its own line there
/// ([`servo_status`]), as "latest" is never a pre-release.
pub fn releases_url() -> url::Url {
    url::Url::parse(&format!(
        "https://api.github.com/repos/{REPO}/releases?per_page=30"
    ))
    .expect("a fixed address")
}

/// The number N of this build's pre-release on Servo (`v<version>-servo.N`),
/// set by the workflow that makes it (`VELOCITY_SERVO_NUMBER`); 0 for a
/// build made elsewhere, older than any published one.
pub fn servo_number() -> u64 {
    option_env!("VELOCITY_SERVO_NUMBER")
        .and_then(|number| number.trim().parse().ok())
        .unwrap_or(0)
}

/// The version and number of a Servo pre-release's tag: `v0.1.60-servo.3`
/// is `("0.1.60", 3)`. Any other tag is not of that line.
pub fn servo_tag(tag: &str) -> Option<(String, u64)> {
    let (base, number) = version_of(tag).split_once("-servo.")?;
    let plain = |part: &str| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit());
    if !base.split('.').all(plain) || !plain(number) {
        return None;
    }
    Some((base.to_string(), number.parse().ok()?))
}

/// What the build on Servo (version `current`, pre-release `number`) is
/// told, from GitHub's list of releases: the newest pre-release of its own
/// line, newer when its version is higher, or the same with a higher
/// number. A stable release (the browser on WebView2) is never offered to
/// it, and nothing is installed from here: its pre-releases are archives,
/// downloaded from their page.
pub fn servo_status(json: &[u8], current: &str, number: u64) -> Result<UpdateStatus, UpdateError> {
    let value: serde_json::Value =
        serde_json::from_slice(json).map_err(|_| UpdateError::BadAnswer)?;
    let list = value.as_array().ok_or(UpdateError::BadAnswer)?;
    let mut newest: Option<(String, u64, &serde_json::Value)> = None;
    for release in list {
        let draft = release
            .get("draft")
            .and_then(serde_json::Value::as_bool)
            .unwrap_or(false);
        let Some((base, n)) = release
            .get("tag_name")
            .and_then(serde_json::Value::as_str)
            .and_then(servo_tag)
        else {
            continue;
        };
        if draft {
            continue;
        }
        let later = match &newest {
            None => true,
            Some((best, best_n, _)) => {
                is_newer(best, &base) || (!is_newer(&base, best) && n > *best_n)
            }
        };
        if later {
            newest = Some((base, n, release));
        }
    }
    let own = format!("{current}-servo.{number}");
    let Some((base, n, release)) = newest else {
        return Ok(UpdateStatus {
            current: own,
            ..UpdateStatus::unknown()
        });
    };
    let newer = is_newer(current, &base) || (!is_newer(&base, current) && n > number);
    let string = |key: &str| {
        release
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    Ok(UpdateStatus {
        current: own,
        latest: Some(format!("{base}-servo.{n}")),
        newer,
        notes: if newer { string("body") } else { String::new() },
        url: string("html_url"),
        installable: false,
        error: None,
    })
}

/// The file that lists the checksums of a release's files.
pub const SUMS_FILE: &str = "SHA256SUMS.txt";

/// The largest release description or checksum file read.
pub const MAX_METADATA_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("GitHub could not be reached")]
    Network,
    #[error("the answer from GitHub could not be read")]
    BadAnswer,
    #[error("this release has no installer to download")]
    NoInstaller,
    #[error("there is no newer version to install")]
    NotNewer,
    #[error("the installer does not match its published checksum")]
    ChecksumMismatch,
    #[error("updating is only done on Windows")]
    NotWindows,
}

impl UpdateError {
    pub fn code(&self) -> &'static str {
        match self {
            UpdateError::Network => "update_network",
            UpdateError::BadAnswer => "update_bad_answer",
            UpdateError::NoInstaller => "update_no_installer",
            UpdateError::NotNewer => "update_not_newer",
            UpdateError::ChecksumMismatch => "update_checksum",
            UpdateError::NotWindows => "update_not_windows",
        }
    }
}

/// How long the whole install download may take.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(180);
/// How long a check for a newer version may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(25);
/// The largest installer downloaded.
pub const MAX_INSTALLER_BYTES: usize = 64 * 1024 * 1024;

/// Fetches the latest release, its installer and its checksums, and returns
/// the installer's name and bytes once they match the published checksum -
/// everything fetched the way the browser's own traffic goes (so a
/// mandatory proxy is honoured). The caller writes and runs it.
pub async fn fetch_and_verify_installer(
    route_for: crate::proxy::download::RouteFor<'_>,
    tls: &crate::proxy::upstream::TlsSettings,
    timeout: Duration,
) -> Result<(String, Vec<u8>), UpdateError> {
    use crate::proxy::download::download;
    const AGENT: &str = "Velocity-Browser";
    let fetch = |address: url::Url, limit: usize| async move {
        download(&address, route_for, tls, AGENT, limit, timeout)
            .await
            .map_err(|_| UpdateError::Network)
    };
    let json = fetch(latest_release_url(), MAX_METADATA_BYTES).await?;
    let release = parse_latest(&json)?;
    if !is_newer(crate::VERSION, &release.version) {
        return Err(UpdateError::NotNewer);
    }
    let installer = release.installer.ok_or(UpdateError::NoInstaller)?;
    let sums = release.sums.ok_or(UpdateError::NoInstaller)?;
    let sums_url = url::Url::parse(&sums.url).map_err(|_| UpdateError::BadAnswer)?;
    let installer_url = url::Url::parse(&installer.url).map_err(|_| UpdateError::BadAnswer)?;
    let sums_txt =
        String::from_utf8_lossy(&fetch(sums_url, MAX_METADATA_BYTES).await?).into_owned();
    let bytes = fetch(installer_url, MAX_INSTALLER_BYTES).await?;
    if !checksum_matches(&sums_txt, &installer.name, &bytes) {
        return Err(UpdateError::ChecksumMismatch);
    }
    Ok((installer.name, bytes))
}

/// A file published with a release.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

/// What GitHub says the latest release is.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// The tag, as published (for example `v0.1.7`).
    pub tag: String,
    /// A pre-release (GitHub's flag, or a tag with a suffix such as
    /// `v0.2.0-servo.1`): never offered to the stable browser, whatever its
    /// number.
    pub prerelease: bool,
    /// The version in the tag, without a leading `v`.
    pub version: String,
    /// The release's title and notes.
    pub name: String,
    pub notes: String,
    /// The page a person opens to see the release.
    pub html_url: String,
    /// The Windows installer, if the release has one.
    pub installer: Option<Asset>,
    /// The checksums file, if the release has one.
    pub sums: Option<Asset>,
}

/// The version part of a tag such as `v0.1.7` - the leading `v` removed.
pub fn version_of(tag: &str) -> &str {
    tag.strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag)
}

/// Reads GitHub's answer for the latest release. Only the fields the browser
/// needs are taken; anything else is ignored.
pub fn parse_latest(json: &[u8]) -> Result<Release, UpdateError> {
    let value: serde_json::Value =
        serde_json::from_slice(json).map_err(|_| UpdateError::BadAnswer)?;
    let string = |key: &str| {
        value
            .get(key)
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string()
    };
    let tag = string("tag_name");
    if tag.is_empty() {
        return Err(UpdateError::BadAnswer);
    }
    let mut installer = None;
    let mut sums = None;
    if let Some(assets) = value.get("assets").and_then(serde_json::Value::as_array) {
        for asset in assets {
            let name = asset
                .get("name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            let url = asset
                .get("browser_download_url")
                .and_then(serde_json::Value::as_str)
                .unwrap_or("");
            // Only files GitHub itself serves over https count.
            if !url.starts_with("https://") {
                continue;
            }
            let size = asset
                .get("size")
                .and_then(serde_json::Value::as_u64)
                .unwrap_or(0);
            let asset = Asset {
                name: name.to_string(),
                url: url.to_string(),
                size,
            };
            if is_installer(name) {
                installer = Some(asset);
            } else if name == SUMS_FILE {
                sums = Some(asset);
            }
        }
    }
    let prerelease = value
        .get("prerelease")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || is_prerelease_tag(&tag);
    Ok(Release {
        version: version_of(&tag).to_string(),
        prerelease,
        tag,
        name: string("name"),
        notes: string("body"),
        html_url: string("html_url"),
        installer,
        sums,
    })
}

/// Does the tag name a pre-release - a version with a suffix after its
/// numbers (`v0.2.0-servo.1`, `v1.0.0-beta`)?
pub fn is_prerelease_tag(tag: &str) -> bool {
    version_of(tag).contains('-')
}

/// Is this asset the stable browser's Windows installer?
/// (`VelocityBrowser-<version>-setup.exe`.) The installer of another build
/// (`VelocityBrowser-Servo-...`) or of a pre-release version is not.
pub fn is_installer(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let Some(version) = lower
        .strip_prefix("velocitybrowser-")
        .and_then(|rest| rest.strip_suffix("-setup.exe"))
    else {
        return false;
    };
    !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.')
}

/// Is `latest` a higher version than `current`? Versions are dotted numbers
/// (`0.1.7`); a part that is not a number ends the comparison there. A
/// release that is not a higher number - the same, or older - is not an
/// update.
pub fn is_newer(current: &str, latest: &str) -> bool {
    let parts = |v: &str| -> Vec<u64> {
        v.split('.')
            .map(|part| {
                part.chars()
                    .take_while(char::is_ascii_digit)
                    .collect::<String>()
                    .parse::<u64>()
                    .unwrap_or(0)
            })
            .collect()
    };
    let (a, b) = (parts(current), parts(latest));
    let len = a.len().max(b.len());
    for i in 0..len {
        let (x, y) = (
            a.get(i).copied().unwrap_or(0),
            b.get(i).copied().unwrap_or(0),
        );
        if y != x {
            return y > x;
        }
    }
    false
}

/// The checksum published for `filename` in a `SHA256SUMS.txt`, lower-case
/// hex, if it names that file. Each line is `<hex>  <filename>`.
pub fn published_checksum(sums_txt: &str, filename: &str) -> Option<String> {
    for line in sums_txt.lines() {
        let line = line.trim();
        let Some((hex, name)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim().trim_start_matches('*');
        let hex = hex.trim().to_ascii_lowercase();
        if name == filename && hex.len() == 64 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Some(hex);
        }
    }
    None
}

/// The SHA-256 of `bytes`, as lower-case hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    let digest = ring::digest::digest(&ring::digest::SHA256, bytes);
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

/// Do these bytes match the checksum `SHA256SUMS.txt` publishes for
/// `filename`? False if the file is not listed.
pub fn checksum_matches(sums_txt: &str, filename: &str, bytes: &[u8]) -> bool {
    published_checksum(sums_txt, filename).is_some_and(|hex| hex == sha256_hex(bytes))
}

/// What the browser tells the page about updates.
#[derive(Debug, Clone, Serialize)]
pub struct UpdateStatus {
    /// The version the browser is.
    pub current: String,
    /// The latest version GitHub published, once a check has been made.
    pub latest: Option<String>,
    /// Whether `latest` is newer than `current`.
    pub newer: bool,
    /// The release's notes and page, when there is a newer one.
    pub notes: String,
    pub url: String,
    /// Whether this release can be installed from here (an installer exists,
    /// and this is Windows).
    pub installable: bool,
    /// When a check could not be made, why - a stable code.
    pub error: Option<String>,
}

impl UpdateStatus {
    /// The status before any check: only the current version is known.
    pub fn unknown() -> UpdateStatus {
        UpdateStatus {
            current: crate::VERSION.to_string(),
            latest: None,
            newer: false,
            notes: String::new(),
            url: String::new(),
            installable: false,
            error: None,
        }
    }

    /// The status from a release GitHub returned.
    pub fn from_release(release: &Release) -> UpdateStatus {
        // A pre-release is never an update of the stable browser.
        let newer = !release.prerelease && is_newer(crate::VERSION, &release.version);
        UpdateStatus {
            current: crate::VERSION.to_string(),
            latest: Some(release.version.clone()),
            newer,
            notes: if newer {
                release.notes.clone()
            } else {
                String::new()
            },
            url: release.html_url.clone(),
            installable: newer && cfg!(windows) && release.installer.is_some(),
            error: None,
        }
    }

    /// The status after a check that failed.
    pub fn failed(code: &str) -> UpdateStatus {
        UpdateStatus {
            error: Some(code.to_string()),
            ..UpdateStatus::unknown()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newer_versions_are_recognized() {
        assert!(is_newer("0.1.6", "0.1.7"));
        assert!(is_newer("0.1.6", "0.2.0"));
        assert!(is_newer("0.9.9", "1.0.0"));
        assert!(is_newer("0.1.6", "0.1.10")); // numeric, not lexical
                                              // Not newer: the same, older, or equal with more/less parts.
        assert!(!is_newer("0.1.7", "0.1.7"));
        assert!(!is_newer("0.1.7", "0.1.6"));
        assert!(!is_newer("0.1.7", "0.1.7.0"));
        assert!(!is_newer("1.0.0", "0.9.9"));
    }

    #[test]
    fn the_tag_version_drops_a_leading_v() {
        assert_eq!(version_of("v0.1.7"), "0.1.7");
        assert_eq!(version_of("V1.2.3"), "1.2.3");
        assert_eq!(version_of("0.1.7"), "0.1.7");
    }

    #[test]
    fn a_release_answer_is_read() {
        let json = br#"{
            "tag_name": "v0.1.7",
            "name": "Velocity Browser 0.1.7",
            "body": "What is new.",
            "html_url": "https://github.com/Roskud/Browser-velocity/releases/tag/v0.1.7",
            "assets": [
                { "name": "VelocityBrowser-0.1.7-setup.exe", "size": 3063581,
                  "browser_download_url": "https://github.com/Roskud/Browser-velocity/releases/download/v0.1.7/VelocityBrowser-0.1.7-setup.exe" },
                { "name": "velocity.exe", "size": 7906816,
                  "browser_download_url": "https://github.com/Roskud/Browser-velocity/releases/download/v0.1.7/velocity.exe" },
                { "name": "SHA256SUMS.txt", "size": 268,
                  "browser_download_url": "https://github.com/Roskud/Browser-velocity/releases/download/v0.1.7/SHA256SUMS.txt" },
                { "name": "evil.exe", "size": 1,
                  "browser_download_url": "http://example.com/evil.exe" }
            ]
        }"#;
        let release = parse_latest(json).unwrap();
        assert_eq!(release.version, "0.1.7");
        assert_eq!(release.name, "Velocity Browser 0.1.7");
        let installer = release.installer.unwrap();
        assert_eq!(installer.name, "VelocityBrowser-0.1.7-setup.exe");
        assert!(installer.url.starts_with("https://"));
        assert_eq!(release.sums.unwrap().name, "SHA256SUMS.txt");

        // An answer with no tag is not an answer.
        assert_eq!(parse_latest(b"{}"), Err(UpdateError::BadAnswer));
        assert_eq!(parse_latest(b"not json"), Err(UpdateError::BadAnswer));
    }

    #[test]
    fn a_download_is_checked_against_the_published_sum() {
        let bytes = b"the installer's bytes";
        let hex = sha256_hex(bytes);
        let sums = format!("{hex}  VelocityBrowser-0.1.7-setup.exe\n0000  velocity.exe\n");
        assert!(checksum_matches(
            &sums,
            "VelocityBrowser-0.1.7-setup.exe",
            bytes
        ));
        // A changed file does not match.
        assert!(!checksum_matches(
            &sums,
            "VelocityBrowser-0.1.7-setup.exe",
            b"tampered"
        ));
        // A file not listed does not match (no checksum to compare).
        assert!(!checksum_matches(&sums, "velocity.exe", bytes));
        // The checksum file with a BSD-style asterisk before the name.
        let star = format!("{hex} *VelocityBrowser-0.1.7-setup.exe\n");
        assert!(checksum_matches(
            &star,
            "VelocityBrowser-0.1.7-setup.exe",
            bytes
        ));
    }

    #[test]
    fn installer_names_are_recognized() {
        assert!(is_installer("VelocityBrowser-0.1.7-setup.exe"));
        assert!(is_installer("velocitybrowser-1.0.0-SETUP.EXE"));
        assert!(!is_installer("velocity.exe"));
        assert!(!is_installer("VelocityBrowser-0.1.7-portable.zip"));
        // Another build's installer, or a pre-release's, is not the stable one.
        assert!(!is_installer(
            "VelocityBrowser-Servo-0.2.0-servo.1-setup.exe"
        ));
        assert!(!is_installer("VelocityBrowser-0.2.0-servo.1-setup.exe"));
        assert!(!is_installer("VelocityBrowser--setup.exe"));
    }

    #[test]
    fn servo_tags_are_read() {
        assert_eq!(servo_tag("v0.1.60-servo.3"), Some(("0.1.60".into(), 3)));
        assert_eq!(servo_tag("0.2.0-servo.12"), Some(("0.2.0".into(), 12)));
        for tag in [
            "v0.1.60",
            "v0.1.60-servo.",
            "v0.1.60-servo.x",
            "v0.1-beta-servo.1",
            "v-servo.1",
        ] {
            assert_eq!(servo_tag(tag), None, "{tag}");
        }
    }

    fn list_json(releases: &[(&str, bool, bool)]) -> Vec<u8> {
        let list: Vec<_> = releases
            .iter()
            .map(|(tag, prerelease, draft)| {
                serde_json::json!({
                    "tag_name": tag,
                    "prerelease": prerelease,
                    "draft": draft,
                    "body": format!("notes of {tag}"),
                    "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
                })
            })
            .collect();
        serde_json::to_vec(&list).unwrap()
    }

    #[test]
    fn the_servo_build_is_offered_only_a_newer_servo_prerelease() {
        let json = list_json(&[
            ("v0.1.99", false, false),
            ("v0.1.60-servo.2", true, false),
            ("v0.1.60-servo.9", true, true),
            ("v0.1.60-servo.1", true, false),
        ]);
        let status = servo_status(&json, "0.1.60", 1).unwrap();
        assert_eq!(status.current, "0.1.60-servo.1");
        assert_eq!(status.latest.as_deref(), Some("0.1.60-servo.2"));
        assert!(status.newer);
        assert!(!status.installable);
        assert_eq!(status.notes, "notes of v0.1.60-servo.2");
        assert!(status.url.ends_with("/v0.1.60-servo.2"));
        // The same number, or an older one: nothing new.
        assert!(!servo_status(&json, "0.1.60", 2).unwrap().newer);
        assert!(!servo_status(&json, "0.1.61", 1).unwrap().newer);
        // A higher version wins over a higher number.
        let json = list_json(&[
            ("v0.1.60-servo.7", true, false),
            ("v0.1.61-servo.1", true, false),
        ]);
        let status = servo_status(&json, "0.1.60", 7).unwrap();
        assert_eq!(status.latest.as_deref(), Some("0.1.61-servo.1"));
        assert!(status.newer);
    }

    #[test]
    fn the_servo_build_is_never_offered_a_stable_release() {
        let json = list_json(&[("v9.0.0", false, false)]);
        let status = servo_status(&json, "0.1.60", 1).unwrap();
        assert_eq!(status.latest, None);
        assert!(!status.newer);
        assert!(servo_status(b"{}", "0.1.60", 1).is_err());
    }

    fn release_json(tag: &str, prerelease: Option<bool>) -> Vec<u8> {
        let mut value = serde_json::json!({
            "tag_name": tag,
            "name": tag,
            "body": "notes",
            "html_url": format!("https://github.com/{REPO}/releases/tag/{tag}"),
            "assets": [{
                "name": format!("VelocityBrowser-{}-setup.exe", version_of(tag)),
                "browser_download_url": "https://github.com/x/setup.exe",
                "size": 10
            }]
        });
        if let Some(flag) = prerelease {
            value["prerelease"] = serde_json::json!(flag);
        }
        serde_json::to_vec(&value).unwrap()
    }

    #[test]
    fn a_prerelease_with_a_higher_number_is_not_offered() {
        let release = parse_latest(&release_json("v99.0.0", Some(true))).unwrap();
        assert!(release.prerelease);
        let status = UpdateStatus::from_release(&release);
        assert!(!status.newer);
        assert!(!status.installable);
        assert!(status.notes.is_empty());
    }

    #[test]
    fn a_servo_tag_is_a_prerelease_even_without_the_flag() {
        for tag in ["v99.0.0-servo.1", "v99.0.0-servo.12"] {
            let release = parse_latest(&release_json(tag, None)).unwrap();
            assert!(release.prerelease, "{tag}");
            assert!(!UpdateStatus::from_release(&release).newer, "{tag}");
        }
        let flagged_false = parse_latest(&release_json("v99.0.0-servo.1", Some(false))).unwrap();
        assert!(flagged_false.prerelease);
        assert!(!UpdateStatus::from_release(&flagged_false).newer);
    }

    #[test]
    fn a_stable_release_with_a_higher_number_is_offered_as_before() {
        let release = parse_latest(&release_json("v99.0.0", Some(false))).unwrap();
        assert!(!release.prerelease);
        let status = UpdateStatus::from_release(&release);
        assert!(status.newer);
        assert_eq!(status.notes, "notes");
        assert_eq!(status.installable, cfg!(windows));
        // No flag at all: as GitHub answered before it had one.
        let unflagged = parse_latest(&release_json("v99.0.0", None)).unwrap();
        assert!(UpdateStatus::from_release(&unflagged).newer);
    }
}
