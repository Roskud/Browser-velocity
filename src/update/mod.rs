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

use std::time::{Duration, Instant};

use serde::Serialize;

#[cfg(shell)]
pub mod commands;
pub mod delta;
mod install;

/// Only the first caller starts a download. A startup check has no IPC reply.
#[cfg(any(shell, test))]
fn start_check<T>(pending: &mut Option<Vec<T>>, reply: Option<T>) -> bool {
    let first = pending.is_none();
    pending.get_or_insert_with(Vec::new).extend(reply);
    first
}

/// The repository releases are published to.
pub const REPO: &str = "Roskud/Browser-velocity";

/// The address of the latest release, through GitHub's API.
pub fn latest_release_url() -> url::Url {
    url::Url::parse(&format!(
        "https://api.github.com/repos/{REPO}/releases/latest"
    ))
    .expect("a fixed address")
}

/// The file that lists the checksums of a release's files.
pub const SUMS_FILE: &str = "SHA256SUMS.txt";

/// The largest release description or checksum file read.
pub const MAX_METADATA_BYTES: usize = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum UpdateError {
    #[error("GitHub could not be reached")]
    Network,
    #[error("the update timed out")]
    Timeout,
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
    /// The release cannot be installed by its changed files alone: the
    /// installer is used.
    #[error("this release cannot be installed by its changed files")]
    NoDelta,
}

impl UpdateError {
    pub fn code(&self) -> &'static str {
        match self {
            UpdateError::Network => "update_network",
            UpdateError::Timeout => "update_timeout",
            UpdateError::BadAnswer => "update_bad_answer",
            UpdateError::NoInstaller => "update_no_installer",
            UpdateError::NotNewer => "update_not_newer",
            UpdateError::ChecksumMismatch => "update_checksum",
            UpdateError::NotWindows => "update_not_windows",
            UpdateError::NoDelta => "update_no_delta",
        }
    }
}

/// Budget for both downloads, staging and launch together: the installer of the
/// browser on its own engine (CEF) is over 100 MB.
pub const INSTALL_TIMEOUT: Duration = Duration::from_secs(20 * 60);
/// How long a check for a newer version may take.
pub const CHECK_TIMEOUT: Duration = Duration::from_secs(25);
/// The largest installer downloaded (the browser with CEF is over 100 MB).
pub const MAX_INSTALLER_BYTES: usize = 400 * 1024 * 1024;

/// Fetches the latest release, its installer and its checksums, and returns
/// the installer's name and bytes once they match the published checksum -
/// everything fetched the way the browser's own traffic goes (so a
/// mandatory proxy is honoured). The caller writes and runs it.
///
/// Prefer [`fetch_and_verify_installer_to_file`] to avoid buffering up to
/// `MAX_INSTALLER_BYTES` in memory.
pub async fn fetch_and_verify_installer(
    route_for: crate::proxy::download::RouteFor<'_>,
    tls: &crate::proxy::upstream::TlsSettings,
    deadline: Instant,
) -> Result<(String, Vec<u8>), UpdateError> {
    use crate::proxy::download::download;
    const AGENT: &str = "Velocity-Browser";
    let fetch = |address: url::Url, limit: usize| async move {
        download(
            &address,
            route_for,
            tls,
            AGENT,
            limit,
            install::remaining(deadline, Instant::now())?,
        )
        .await
        .map_err(|err| match err {
            crate::proxy::download::DownloadError::Timeout => UpdateError::Timeout,
            _ => UpdateError::Network,
        })
    };
    let json = fetch(latest_release_url(), MAX_METADATA_BYTES).await?;
    let release = parse_latest(&json)?;
    let (installer, sums) = validate_release_for_install(&release)?;
    let parse = |asset: &Asset| {
        if !is_allowed_download_url(&asset.url) {
            return Err(UpdateError::BadAnswer);
        }
        url::Url::parse(&asset.url).map_err(|_| UpdateError::BadAnswer)
    };
    let sums_url = parse(sums)?;
    let installer_url = parse(installer)?;
    let sums_bytes = fetch(sums_url, MAX_METADATA_BYTES).await?;
    let sig_bytes = fetch_sums_signature_if_configured(&release, route_for, tls, deadline).await?;
    verify_release_signature_opt(
        &sums_bytes,
        sig_bytes.as_deref(),
        RELEASE_SIGNING_PUBLIC_KEY,
    )?;
    let sums_txt = String::from_utf8_lossy(&sums_bytes);
    let bytes = fetch(installer_url, MAX_INSTALLER_BYTES).await?;
    verify_installer_bytes(&sums_txt, installer, &bytes)?;
    Ok((installer.name.clone(), bytes))
}

/// Like [`fetch_and_verify_installer`], but streams the installer directly to
/// an exclusive file at `dest` while computing its SHA-256 instead of
/// buffering up to `MAX_INSTALLER_BYTES` in memory. Removes `dest` on any
/// error, timeout, or checksum mismatch.
pub async fn fetch_and_verify_installer_to_file(
    route_for: crate::proxy::download::RouteFor<'_>,
    tls: &crate::proxy::upstream::TlsSettings,
    deadline: Instant,
    dest: &std::path::Path,
) -> Result<(String, u64), UpdateError> {
    use crate::proxy::download::{download, download_to_file};
    const AGENT: &str = "Velocity-Browser";
    let fetch = |address: url::Url, limit: usize| async move {
        download(
            &address,
            route_for,
            tls,
            AGENT,
            limit,
            install::remaining(deadline, Instant::now())?,
        )
        .await
        .map_err(|err| match err {
            crate::proxy::download::DownloadError::Timeout => UpdateError::Timeout,
            _ => UpdateError::Network,
        })
    };
    let json = fetch(latest_release_url(), MAX_METADATA_BYTES).await?;
    let release = parse_latest(&json)?;
    let (installer, sums) = validate_release_for_install(&release)?;
    let parse = |asset: &Asset| {
        if !is_allowed_download_url(&asset.url) {
            return Err(UpdateError::BadAnswer);
        }
        url::Url::parse(&asset.url).map_err(|_| UpdateError::BadAnswer)
    };
    let sums_url = parse(sums)?;
    let installer_url = parse(installer)?;
    let sums_bytes = fetch(sums_url, MAX_METADATA_BYTES).await?;
    let sig_bytes = fetch_sums_signature_if_configured(&release, route_for, tls, deadline).await?;
    verify_release_signature_opt(
        &sums_bytes,
        sig_bytes.as_deref(),
        RELEASE_SIGNING_PUBLIC_KEY,
    )?;
    let sums_txt = String::from_utf8_lossy(&sums_bytes);
    let (written, digest) = download_to_file(
        &installer_url,
        route_for,
        tls,
        AGENT,
        MAX_INSTALLER_BYTES as u64,
        install::remaining(deadline, Instant::now())?,
        dest,
    )
    .await
    .map_err(|err| match err {
        crate::proxy::download::DownloadError::Timeout => UpdateError::Timeout,
        _ => UpdateError::Network,
    })?;
    if let Err(err) = verify_installer_digest(&sums_txt, installer, written, &digest) {
        if let Err(error) = std::fs::remove_file(dest) {
            tracing::warn!(%error, "could not delete rejected installer");
        }
        return Err(err);
    }
    Ok((installer.name.clone(), written))
}

/// The files of a newer release that differ from those in the browser's
/// folder, fetched and checked, ready to be staged ([`delta::stage`]).
#[derive(Debug)]
pub struct DeltaFiles {
    pub version: String,
    pub files: Vec<(delta::FileEntry, Vec<u8>)>,
    /// How much was downloaded for them.
    pub fetched_bytes: u64,
}

/// Updating by changed files is not worth it when they come to more than
/// this share of the installer: the installer is then fetched instead.
const DELTA_WORTH_PERCENT: u64 = 80;

/// Fetches, from the latest release, only the files that differ from those
/// in `dir` (see [`delta`]). Any failure - an older release without a
/// manifest, a server that does not send parts of files, a mismatch - is
/// returned, and the caller falls back to the installer.
pub async fn fetch_delta(
    route_for: crate::proxy::download::RouteFor<'_>,
    tls: &crate::proxy::upstream::TlsSettings,
    deadline: Instant,
    dir: std::path::PathBuf,
) -> Result<DeltaFiles, UpdateError> {
    use crate::proxy::download::{download, download_range};
    const AGENT: &str = "Velocity-Browser";
    let fetch = |address: url::Url, limit: usize| async move {
        download(
            &address,
            route_for,
            tls,
            AGENT,
            limit,
            install::remaining(deadline, Instant::now())?,
        )
        .await
        .map_err(|err| match err {
            crate::proxy::download::DownloadError::Timeout => UpdateError::Timeout,
            _ => UpdateError::Network,
        })
    };
    let json = fetch(latest_release_url(), MAX_METADATA_BYTES).await?;
    let release = parse_latest(&json)?;
    let (installer, sums) = validate_release_for_install(&release)?;
    if delta::failed_before(&dir, &release.version) {
        return Err(UpdateError::NoDelta);
    }
    let manifest_asset = release
        .files
        .iter()
        .find(|asset| asset.name == delta::MANIFEST_FILE)
        .ok_or(UpdateError::NoDelta)?;
    let parse = |asset: &Asset| {
        if !is_allowed_download_url(&asset.url) {
            return Err(UpdateError::BadAnswer);
        }
        url::Url::parse(&asset.url).map_err(|_| UpdateError::BadAnswer)
    };
    let sums_bytes = fetch(parse(sums)?, MAX_METADATA_BYTES).await?;
    let sig_bytes = fetch_sums_signature_if_configured(&release, route_for, tls, deadline).await?;
    verify_release_signature_opt(
        &sums_bytes,
        sig_bytes.as_deref(),
        RELEASE_SIGNING_PUBLIC_KEY,
    )?;
    let sums_txt = String::from_utf8_lossy(&sums_bytes);
    let manifest_bytes = fetch(parse(manifest_asset)?, MAX_METADATA_BYTES).await?;
    if !checksum_matches(&sums_txt, delta::MANIFEST_FILE, &manifest_bytes) {
        return Err(UpdateError::ChecksumMismatch);
    }
    let manifest = delta::parse_manifest(&manifest_bytes).map_err(|_| UpdateError::BadAnswer)?;
    if manifest.version != release.version {
        return Err(UpdateError::BadAnswer);
    }
    let archive = release
        .files
        .iter()
        .find(|asset| asset.name == manifest.archive)
        .ok_or(UpdateError::NoDelta)?;
    if archive.size == 0 || archive.size > MAX_INSTALLER_BYTES as u64 {
        return Err(UpdateError::NoDelta);
    }
    let archive_url = parse(archive)?;

    // What differs: hashing the folder's files is disk work, off the
    // network threads.
    let planned: Vec<delta::FileEntry> = {
        let manifest = manifest.clone();
        tokio::task::spawn_blocking(move || {
            delta::plan(&manifest, &dir)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>()
        })
        .await
        .map_err(|_| UpdateError::NoDelta)?
    };
    if planned.is_empty() {
        return Ok(DeltaFiles {
            version: release.version,
            files: Vec::new(),
            fetched_bytes: 0,
        });
    }

    let range = |start: u64, len: u64| {
        let archive_url = archive_url.clone();
        async move {
            let len = usize::try_from(len).map_err(|_| UpdateError::BadAnswer)?;
            download_range(
                &archive_url,
                route_for,
                tls,
                AGENT,
                start,
                len,
                install::remaining(deadline, Instant::now())?,
            )
            .await
            .map_err(|err| match err {
                crate::proxy::download::DownloadError::Timeout => UpdateError::Timeout,
                _ => UpdateError::NoDelta,
            })
        }
    };
    let tail_len = archive.size.min(delta::TAIL_BYTES);
    let tail = range(archive.size - tail_len, tail_len).await?;
    let (offset, size) =
        delta::central_directory(&tail, archive.size).map_err(|_| UpdateError::NoDelta)?;
    let tail_start = archive.size - tail_len;
    let mut fetched_bytes = tail.len() as u64;
    let owned_directory;
    let directory: &[u8] = if offset >= tail_start {
        let from = usize::try_from(offset - tail_start).map_err(|_| UpdateError::NoDelta)?;
        let size = usize::try_from(size).map_err(|_| UpdateError::NoDelta)?;
        let end = from.checked_add(size).ok_or(UpdateError::NoDelta)?;
        tail.get(from..end).ok_or(UpdateError::NoDelta)?
    } else {
        owned_directory = range(offset, size).await?;
        fetched_bytes = fetched_bytes.saturating_add(owned_directory.len() as u64);
        &owned_directory
    };
    let items = delta::central_items(directory).map_err(|_| UpdateError::NoDelta)?;
    let mut wanted = Vec::new();
    for file in &planned {
        let item = items
            .iter()
            .find(|item| item.name == file.path)
            .ok_or(UpdateError::NoDelta)?;
        if item.local_offset >= archive.size {
            return Err(UpdateError::NoDelta);
        }
        wanted.push((file, item));
    }
    let to_fetch: u64 = wanted.iter().fold(0u64, |acc, (_, item)| {
        acc.saturating_add(delta::entry_fetch_len(item))
    });
    if installer.size > 0
        && to_fetch.saturating_mul(100) > installer.size.saturating_mul(DELTA_WORTH_PERCENT)
    {
        return Err(UpdateError::NoDelta);
    }
    let mut files = Vec::new();
    for (file, item) in wanted {
        let remaining = archive
            .size
            .checked_sub(item.local_offset)
            .filter(|&r| r > 0)
            .ok_or(UpdateError::NoDelta)?;
        let len = delta::entry_fetch_len(item).min(remaining);
        let bytes = range(item.local_offset, len).await?;
        fetched_bytes = fetched_bytes.saturating_add(bytes.len() as u64);
        let unpacked =
            delta::unpack_entry(item, &bytes, file).map_err(|_| UpdateError::ChecksumMismatch)?;
        files.push((file.clone(), unpacked));
    }
    Ok(DeltaFiles {
        version: release.version,
        files,
        fetched_bytes,
    })
}

/// Ensures a parsed GitHub release is a newer, non-prerelease Windows build
/// with both an installer within `MAX_INSTALLER_BYTES` and `SHA256SUMS.txt`.
pub fn validate_release_for_install(release: &Release) -> Result<(&Asset, &Asset), UpdateError> {
    if release.prerelease || !is_newer(crate::VERSION, &release.version) {
        return Err(UpdateError::NotNewer);
    }
    let installer = release.installer.as_ref().ok_or(UpdateError::NoInstaller)?;
    let sums = release.sums.as_ref().ok_or(UpdateError::NoInstaller)?;
    if installer.size > MAX_INSTALLER_BYTES as u64 {
        return Err(UpdateError::BadAnswer);
    }
    Ok((installer, sums))
}

/// Checks downloaded installer bytes against both the published asset size and
/// `SHA256SUMS.txt`.
pub fn verify_installer_bytes(
    sums_txt: &str,
    installer: &Asset,
    bytes: &[u8],
) -> Result<(), UpdateError> {
    verify_installer_digest(sums_txt, installer, bytes.len() as u64, &sha256_hex(bytes))
}

/// Checks a streamed installer's written length and lowercase SHA-256 hex
/// digest against both the published asset size and `SHA256SUMS.txt`.
pub fn verify_installer_digest(
    sums_txt: &str,
    installer: &Asset,
    written: u64,
    sha256_hex: &str,
) -> Result<(), UpdateError> {
    if installer.size > 0 && written != installer.size {
        return Err(UpdateError::ChecksumMismatch);
    }
    let Some(expected) = published_checksum(sums_txt, &installer.name) else {
        return Err(UpdateError::ChecksumMismatch);
    };
    if !expected.eq_ignore_ascii_case(sha256_hex) {
        return Err(UpdateError::ChecksumMismatch);
    }
    Ok(())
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
    /// The release's other files (the portable ZIP, the update manifest).
    pub files: Vec<Asset>,
}

/// The version part of a tag such as `v0.1.7` - the leading `v` removed.
pub fn version_of(tag: &str) -> &str {
    tag.strip_prefix('v')
        .or_else(|| tag.strip_prefix('V'))
        .unwrap_or(tag)
}

/// Allowed hosts for release assets downloaded from GitHub.
const ALLOWED_DOWNLOAD_HOSTS: &[&str] = &[
    "github.com",
    "objects.githubusercontent.com",
    "release-assets.githubusercontent.com",
];

/// Whether `raw` is an HTTPS GitHub release/asset URL without embedded
/// credentials or non-default ports.
pub fn is_allowed_download_url(raw: &str) -> bool {
    let Ok(url) = url::Url::parse(raw) else {
        return false;
    };
    if url.scheme() != "https"
        || !url.username().is_empty()
        || url.password().is_some()
        || url.port().is_some()
    {
        return false;
    }
    url.host_str().is_some_and(|host| {
        ALLOWED_DOWNLOAD_HOSTS
            .iter()
            .any(|allowed| host.eq_ignore_ascii_case(allowed))
    })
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
    if tag.is_empty() || tag.len() > 128 || tag.chars().any(char::is_control) {
        return Err(UpdateError::BadAnswer);
    }
    let mut installer = None;
    let mut sums = None;
    let mut files = Vec::new();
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
            if !is_allowed_download_url(url) {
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
                if installer.is_some() {
                    return Err(UpdateError::BadAnswer);
                }
                installer = Some(asset);
            } else if name == SUMS_FILE {
                if sums.is_some() {
                    return Err(UpdateError::BadAnswer);
                }
                sums = Some(asset);
            } else {
                files.push(asset);
            }
        }
    }
    let prerelease = value
        .get("prerelease")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        || is_prerelease_tag(&tag);
    let raw_html_url = string("html_url");
    let html_url = if is_allowed_download_url(&raw_html_url) {
        raw_html_url
    } else {
        String::new()
    };
    Ok(Release {
        version: version_of(&tag).to_string(),
        prerelease,
        tag,
        name: string("name"),
        notes: string("body"),
        html_url,
        installer,
        sums,
        files,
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
    !version.is_empty()
        && version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
}

/// Is `latest` a higher version than `current`? Versions are dotted numbers
/// (`0.1.7`); a non-digit character stops parsing that segment. A release that
/// is not a higher number - the same, or older - is not an update.
pub fn is_newer(current: &str, latest: &str) -> bool {
    fn parse_segment(part: &str) -> u64 {
        let mut acc = 0u64;
        for b in part.bytes() {
            if !b.is_ascii_digit() {
                break;
            }
            acc = acc.saturating_mul(10).saturating_add(u64::from(b - b'0'));
        }
        acc
    }
    let mut a = current.split('.');
    let mut b = latest.split('.');
    loop {
        match (a.next(), b.next()) {
            (None, None) => return false,
            (left, right) => {
                let x = left.map_or(0, parse_segment);
                let y = right.map_or(0, parse_segment);
                if y != x {
                    return y > x;
                }
            }
        }
    }
}

/// The checksum published for `filename` in a `SHA256SUMS.txt`, lower-case
/// hex, if it names that file unambiguously. Returns `None` if conflicting
/// checksums appear for the same file. Each line is `<hex>  <filename>`.
pub fn published_checksum(sums_txt: &str, filename: &str) -> Option<String> {
    let mut found: Option<String> = None;
    for line in sums_txt.lines() {
        let line = line.trim();
        let Some((hex, name)) = line.split_once(char::is_whitespace) else {
            continue;
        };
        let name = name.trim().trim_start_matches('*');
        if name != filename {
            continue;
        }
        let hex = hex.trim();
        if hex.len() != 64 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let lower = hex.to_ascii_lowercase();
        match &found {
            Some(prev) if prev != &lower => return None,
            Some(_) => {}
            None => found = Some(lower),
        }
    }
    found
}

/// The SHA-256 of `bytes`, as lower-case hex.
pub fn sha256_hex(bytes: &[u8]) -> String {
    digest_to_hex(ring::digest::digest(&ring::digest::SHA256, bytes))
}

/// Streams `reader` in chunks and returns its SHA-256 as lower-case hex.
pub fn sha256_reader<R: std::io::Read>(reader: &mut R) -> std::io::Result<String> {
    let mut ctx = ring::digest::Context::new(&ring::digest::SHA256);
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        ctx.update(&buf[..n]);
    }
    Ok(digest_to_hex(ctx.finish()))
}

fn digest_to_hex(digest: ring::digest::Digest) -> String {
    use std::fmt::Write;
    let mut hex = String::with_capacity(64);
    for byte in digest.as_ref() {
        let _ = write!(&mut hex, "{byte:02x}");
    }
    hex
}

/// Do these bytes match the checksum `SHA256SUMS.txt` publishes for
/// `filename`? False if the file is not listed.
pub fn checksum_matches(sums_txt: &str, filename: &str, bytes: &[u8]) -> bool {
    published_checksum(sums_txt, filename).is_some_and(|hex| hex == sha256_hex(bytes))
}

/// Streams `reader` and verifies its SHA-256 matches `SHA256SUMS.txt` for
/// `filename`.
pub fn checksum_matches_reader<R: std::io::Read>(
    sums_txt: &str,
    filename: &str,
    reader: &mut R,
) -> std::io::Result<bool> {
    let Some(expected) = published_checksum(sums_txt, filename) else {
        return Ok(false);
    };
    Ok(sha256_reader(reader)? == expected)
}

/// The detached Ed25519 signature asset name published alongside
/// `SHA256SUMS.txt` once release signing keys are provisioned.
pub const SUMS_SIG_FILE: &str = "SHA256SUMS.txt.sig";

/// Fetches `SHA256SUMS.txt.sig` only when [`RELEASE_SIGNING_PUBLIC_KEY`] is
/// provisioned. Returns `Ok(None)` while releases are unsigned.
async fn fetch_sums_signature_if_configured(
    release: &Release,
    route_for: crate::proxy::download::RouteFor<'_>,
    tls: &crate::proxy::upstream::TlsSettings,
    deadline: Instant,
) -> Result<Option<Vec<u8>>, UpdateError> {
    if RELEASE_SIGNING_PUBLIC_KEY.is_none() {
        return Ok(None);
    }
    let Some(sig_asset) = release
        .files
        .iter()
        .find(|asset| asset.name == SUMS_SIG_FILE)
    else {
        return Err(UpdateError::ChecksumMismatch);
    };
    if !is_allowed_download_url(&sig_asset.url) {
        return Err(UpdateError::BadAnswer);
    }
    let url = url::Url::parse(&sig_asset.url).map_err(|_| UpdateError::BadAnswer)?;
    let bytes = crate::proxy::download::download(
        &url,
        route_for,
        tls,
        "Velocity-Browser",
        1024,
        install::remaining(deadline, Instant::now())?,
    )
    .await
    .map_err(|err| match err {
        crate::proxy::download::DownloadError::Timeout => UpdateError::Timeout,
        _ => UpdateError::Network,
    })?;
    Ok(Some(bytes))
}

/// Optional pinned Ed25519 public key (raw 32 bytes) used to verify detached
/// release signatures over `SHA256SUMS.txt`. Remains `None` until release
/// signing keys are provisioned, keeping unsigned releases working.
pub const RELEASE_SIGNING_PUBLIC_KEY: Option<&[u8; 32]> = None;

/// Verifies a raw 64-byte Ed25519 detached `signature` over `payload` using a
/// raw 32-byte `public_key`. Rejects malformed key/signature lengths cleanly.
pub fn verify_release_signature(
    payload: &[u8],
    signature: &[u8],
    public_key: &[u8],
) -> Result<(), UpdateError> {
    if public_key.len() != 32 || signature.len() != 64 {
        return Err(UpdateError::ChecksumMismatch);
    }
    let key = ring::signature::UnparsedPublicKey::new(&ring::signature::ED25519, public_key);
    key.verify(payload, signature)
        .map_err(|_| UpdateError::ChecksumMismatch)
}

/// Verifies `payload` against an optional detached signature when a pinned
/// public key is configured. When `pinned_key` is `None`, returns `Ok(())` so
/// current unsigned releases continue to work; when `pinned_key` is `Some`,
/// a missing or invalid signature fails closed.
pub fn verify_release_signature_opt(
    payload: &[u8],
    signature: Option<&[u8]>,
    pinned_key: Option<&[u8; 32]>,
) -> Result<(), UpdateError> {
    let Some(key) = pinned_key else {
        return Ok(());
    };
    let Some(sig) = signature else {
        return Err(UpdateError::ChecksumMismatch);
    };
    verify_release_signature(payload, sig, key)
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
    fn concurrent_update_checks_share_one_fetch_until_completion() {
        let mut pending = None;
        assert!(start_check(&mut pending, None));
        assert!(!start_check(&mut pending, Some(1)));
        assert!(!start_check(&mut pending, Some(2)));
        assert_eq!(pending.take().unwrap(), [1, 2]);
        assert!(start_check(&mut pending, Some(3)));
        assert!(!start_check(&mut pending, None));
        assert_eq!(pending.take().unwrap(), [3]);
    }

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
        assert!(!is_installer("VelocityBrowser-..-setup.exe"));
        assert!(!is_installer("VelocityBrowser-1..2-setup.exe"));
        assert!(!is_installer("VelocityBrowser-.1-setup.exe"));
        assert!(!is_installer("VelocityBrowser-1.-setup.exe"));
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

    #[test]
    fn non_https_release_html_url_is_cleared() {
        for bad_url in [
            "http://example.com/release",
            "javascript:alert(1)",
            "file:///C:/setup.exe",
        ] {
            let json = serde_json::to_vec(&serde_json::json!({
                "tag_name": "v99.0.0",
                "name": "v99.0.0",
                "body": "notes",
                "html_url": bad_url,
                "assets": []
            }))
            .unwrap();
            let release = parse_latest(&json).unwrap();
            assert!(release.html_url.is_empty(), "{bad_url}");
            assert!(UpdateStatus::from_release(&release).url.is_empty());
        }
    }

    #[test]
    fn install_validation_rejects_prereleases_and_oversized_assets() {
        let sums = Asset {
            name: SUMS_FILE.to_string(),
            url: "https://github.com/x/SHA256SUMS.txt".to_string(),
            size: 128,
        };
        let installer = Asset {
            name: "VelocityBrowser-99.0.0-setup.exe".to_string(),
            url: "https://github.com/x/VelocityBrowser-99.0.0-setup.exe".to_string(),
            size: 1024,
        };
        let base = Release {
            tag: "v99.0.0".to_string(),
            prerelease: false,
            version: "99.0.0".to_string(),
            name: "Velocity Browser 99.0.0".to_string(),
            notes: String::new(),
            html_url: "https://github.com/x/v99.0.0".to_string(),
            installer: Some(installer.clone()),
            sums: Some(sums.clone()),
            files: Vec::new(),
        };
        assert!(validate_release_for_install(&base).is_ok());

        let pre = Release {
            prerelease: true,
            ..base.clone()
        };
        assert_eq!(
            validate_release_for_install(&pre),
            Err(UpdateError::NotNewer)
        );

        let oversized = Release {
            installer: Some(Asset {
                size: MAX_INSTALLER_BYTES as u64 + 1,
                ..installer
            }),
            ..base
        };
        assert_eq!(
            validate_release_for_install(&oversized),
            Err(UpdateError::BadAnswer)
        );
    }

    #[test]
    fn installer_verification_enforces_asset_size_and_streaming_sha256() {
        let payload = b"0123456789abcdef".repeat(10_000);
        let hex = sha256_hex(&payload);
        let sums = format!("{hex}  VelocityBrowser-99.0.0-setup.exe\n");
        let matching_asset = Asset {
            name: "VelocityBrowser-99.0.0-setup.exe".to_string(),
            url: "https://github.com/x/VelocityBrowser-99.0.0-setup.exe".to_string(),
            size: payload.len() as u64,
        };
        assert!(verify_installer_bytes(&sums, &matching_asset, &payload).is_ok());

        // Size mismatch must fail even when checksum matches the received bytes.
        let wrong_size = Asset {
            size: payload.len() as u64 + 1,
            ..matching_asset
        };
        assert_eq!(
            verify_installer_bytes(&sums, &wrong_size, &payload),
            Err(UpdateError::ChecksumMismatch)
        );

        let mut cursor = std::io::Cursor::new(&payload);
        assert!(
            checksum_matches_reader(&sums, "VelocityBrowser-99.0.0-setup.exe", &mut cursor)
                .unwrap()
        );
    }

    #[test]
    fn download_urls_are_restricted_to_github_https_hosts() {
        for ok in [
            "https://github.com/Roskud/Browser-velocity/releases/download/v0.4.7/setup.exe",
            "https://objects.githubusercontent.com/github-production-release-asset/1/2",
            "https://release-assets.githubusercontent.com/github-production-release-asset/1/2",
            "https://GITHUB.COM/Roskud/Browser-velocity/releases/tag/v0.4.7",
        ] {
            assert!(is_allowed_download_url(ok), "{ok}");
        }
        for bad in [
            "http://github.com/Roskud/Browser-velocity/releases/download/v0.4.7/setup.exe",
            "https://evil.example/setup.exe",
            "https://github.com.evil.example/setup.exe",
            "https://user:pass@github.com/Roskud/Browser-velocity/releases/tag/v0.4.7",
            "https://user@github.com/Roskud/Browser-velocity/releases/tag/v0.4.7",
            "javascript:alert(1)",
            "",
        ] {
            assert!(!is_allowed_download_url(bad), "{bad}");
        }

        let json = br#"{
            "tag_name": "v99.0.0",
            "html_url": "https://evil.example/releases/v99.0.0",
            "assets": [
                { "name": "VelocityBrowser-99.0.0-setup.exe", "size": 100,
                  "browser_download_url": "https://evil.example/VelocityBrowser-99.0.0-setup.exe" },
                { "name": "SHA256SUMS.txt", "size": 64,
                  "browser_download_url": "https://release-assets.githubusercontent.com/SHA256SUMS.txt" }
            ]
        }"#;
        let release = parse_latest(json).unwrap();
        assert!(release.html_url.is_empty());
        assert!(release.installer.is_none());
        assert_eq!(release.sums.unwrap().name, "SHA256SUMS.txt");
    }

    #[test]
    fn verify_release_signature_checks_ed25519_validity() {
        use ring::{
            rand::SystemRandom,
            signature::{Ed25519KeyPair, KeyPair},
        };
        let rng = SystemRandom::new();
        let pkcs8_a = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair_a = Ed25519KeyPair::from_pkcs8(pkcs8_a.as_ref()).unwrap();
        let pkcs8_b = Ed25519KeyPair::generate_pkcs8(&rng).unwrap();
        let pair_b = Ed25519KeyPair::from_pkcs8(pkcs8_b.as_ref()).unwrap();

        let payload = b"deadbeef  VelocityBrowser-0.4.7-setup.exe\n";
        let sig = pair_a.sign(payload);
        let pub_a: [u8; 32] = pair_a.public_key().as_ref().try_into().unwrap();
        let pub_b: [u8; 32] = pair_b.public_key().as_ref().try_into().unwrap();

        // Valid signature passes.
        assert!(verify_release_signature(payload, sig.as_ref(), &pub_a).is_ok());
        // Tampered payload fails.
        let tampered = b"deadbeee  VelocityBrowser-0.4.7-setup.exe\n";
        assert_eq!(
            verify_release_signature(tampered, sig.as_ref(), &pub_a),
            Err(UpdateError::ChecksumMismatch)
        );
        // Wrong key fails.
        assert_eq!(
            verify_release_signature(payload, sig.as_ref(), &pub_b),
            Err(UpdateError::ChecksumMismatch)
        );
        // Malformed signatures / keys fail cleanly.
        assert_eq!(
            verify_release_signature(payload, &sig.as_ref()[..63], &pub_a),
            Err(UpdateError::ChecksumMismatch)
        );
        assert_eq!(
            verify_release_signature(payload, &[0u8; 64], &pub_a),
            Err(UpdateError::ChecksumMismatch)
        );
        assert_eq!(
            verify_release_signature(payload, sig.as_ref(), &pub_a[..16]),
            Err(UpdateError::ChecksumMismatch)
        );

        // Optional wrapper: unsigned stays allowed when no key is pinned,
        // and fails closed once a key is pinned.
        assert!(verify_release_signature_opt(payload, None, None).is_ok());
        assert_eq!(
            verify_release_signature_opt(payload, None, Some(&pub_a)),
            Err(UpdateError::ChecksumMismatch)
        );
        assert!(verify_release_signature_opt(payload, Some(sig.as_ref()), Some(&pub_a)).is_ok());
        assert_eq!(RELEASE_SIGNING_PUBLIC_KEY, None);
    }

    #[test]
    fn is_newer_saturates_huge_segments_without_overflow_or_wraparound() {
        assert!(is_newer("0.4.8", "999999999999999999999999999.0.0"));
        assert!(!is_newer("999999999999999999999999999.0.0", "1.0.0"));
        assert!(is_newer("0.4", "0.4.1"));
        assert!(!is_newer("0.4.1", "0.4"));
        assert!(is_newer("0.4.8-rc1", "0.4.9"));
    }

    #[test]
    fn download_urls_reject_non_default_ports_and_duplicate_sums_assets() {
        assert!(is_allowed_download_url(
            "https://github.com:443/Roskud/Browser-velocity/releases/download/v0.4.9/SHA256SUMS.txt"
        ));
        assert!(!is_allowed_download_url(
            "https://github.com:8443/Roskud/Browser-velocity/releases/download/v0.4.9/SHA256SUMS.txt"
        ));
        let dup_sums = br#"{
            "tag_name": "v99.0.0",
            "assets": [
                { "name": "SHA256SUMS.txt", "size": 64,
                  "browser_download_url": "https://github.com/a/SHA256SUMS.txt" },
                { "name": "SHA256SUMS.txt", "size": 64,
                  "browser_download_url": "https://github.com/b/SHA256SUMS.txt" }
            ]
        }"#;
        assert_eq!(parse_latest(dup_sums), Err(UpdateError::BadAnswer));
    }

    #[test]
    fn published_checksum_handles_crlf_uppercase_and_missing_entries() {
        let hex = "A".repeat(64);
        let sums = format!("not-a-sum\r\n{hex}\t*velocity.exe  \r\n");
        assert_eq!(
            published_checksum(&sums, "velocity.exe").as_deref(),
            Some("a".repeat(64).as_str())
        );
        assert_eq!(published_checksum(&sums, "missing.exe"), None);
        // Identical duplicate line is accepted; conflicting duplicates fail closed.
        let same_dup = format!("{hex}  velocity.exe\n{hex}  velocity.exe\n");
        assert_eq!(
            published_checksum(&same_dup, "velocity.exe").as_deref(),
            Some("a".repeat(64).as_str())
        );
        let conflict = format!("{hex}  velocity.exe\n{}  velocity.exe\n", "b".repeat(64));
        assert_eq!(published_checksum(&conflict, "velocity.exe"), None);
    }

    #[test]
    fn sha256_reader_handles_chunked_and_failing_readers() {
        struct ChunkedReader {
            data: Vec<u8>,
            pos: usize,
            step: usize,
            fail_at: Option<usize>,
        }
        impl std::io::Read for ChunkedReader {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                if self.fail_at.is_some_and(|at| self.pos >= at) {
                    return Err(std::io::Error::other("read failure"));
                }
                if self.pos >= self.data.len() {
                    return Ok(0);
                }
                let end = (self.pos + self.step.min(buf.len())).min(self.data.len());
                let n = end - self.pos;
                buf[..n].copy_from_slice(&self.data[self.pos..end]);
                self.pos = end;
                Ok(n)
            }
        }

        let payload = b"velocity-stream-check".repeat(7_000);
        let expected = sha256_hex(&payload);
        assert_eq!(
            sha256_hex(b""),
            "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"
        );
        let mut reader = ChunkedReader {
            data: payload.clone(),
            pos: 0,
            step: 137,
            fail_at: None,
        };
        assert_eq!(sha256_reader(&mut reader).unwrap(), expected);

        let sums = format!("{expected}  VelocityBrowser-99.0.0-setup.exe\n");
        let mut missing = ChunkedReader {
            data: payload.clone(),
            pos: 0,
            step: 137,
            fail_at: Some(0),
        };
        // Unlisted filename returns Ok(false) without reading.
        assert!(!checksum_matches_reader(&sums, "other.exe", &mut missing).unwrap());

        let mut failing = ChunkedReader {
            data: payload,
            pos: 0,
            step: 1024,
            fail_at: Some(2048),
        };
        assert!(
            checksum_matches_reader(&sums, "VelocityBrowser-99.0.0-setup.exe", &mut failing)
                .is_err()
        );
    }

    #[test]
    fn verify_installer_digest_handles_case_missing_and_zero_declared_size() {
        let hex = sha256_hex(b"installer");
        let upper = hex.to_ascii_uppercase();
        let sums = format!("{hex}  VelocityBrowser-99.0.0-setup.exe\n");
        let asset = Asset {
            name: "VelocityBrowser-99.0.0-setup.exe".into(),
            url: "https://github.com/x/VelocityBrowser-99.0.0-setup.exe".into(),
            size: 0,
        };
        assert!(verify_installer_digest(&sums, &asset, 9, &upper).is_ok());
        assert_eq!(
            verify_installer_digest(&sums, &asset, 9, &"0".repeat(64)),
            Err(UpdateError::ChecksumMismatch)
        );
        assert_eq!(
            verify_installer_digest("", &asset, 9, &hex),
            Err(UpdateError::ChecksumMismatch)
        );
    }

    #[test]
    fn validate_release_for_install_rejects_current_missing_installer_and_missing_sums() {
        let installer = Asset {
            name: "VelocityBrowser-99.0.0-setup.exe".into(),
            url: "https://github.com/x/VelocityBrowser-99.0.0-setup.exe".into(),
            size: 100,
        };
        let sums = Asset {
            name: SUMS_FILE.into(),
            url: "https://github.com/x/SHA256SUMS.txt".into(),
            size: 64,
        };
        let base = Release {
            tag: "v99.0.0".into(),
            prerelease: false,
            version: "99.0.0".into(),
            name: "Velocity 99.0.0".into(),
            notes: "notes".into(),
            html_url: "https://github.com/x/v99.0.0".into(),
            installer: Some(installer),
            sums: Some(sums),
            files: Vec::new(),
        };
        let current = Release {
            version: crate::VERSION.into(),
            ..base.clone()
        };
        assert_eq!(
            validate_release_for_install(&current),
            Err(UpdateError::NotNewer)
        );
        assert!(!UpdateStatus::from_release(&current).newer);
        assert!(UpdateStatus::from_release(&current).notes.is_empty());

        let no_installer = Release {
            installer: None,
            ..base.clone()
        };
        assert_eq!(
            validate_release_for_install(&no_installer),
            Err(UpdateError::NoInstaller)
        );
        let no_sums = Release { sums: None, ..base };
        assert_eq!(
            validate_release_for_install(&no_sums),
            Err(UpdateError::NoInstaller)
        );
    }

    #[test]
    fn parse_latest_rejects_control_char_tags_and_duplicate_installers() {
        let ctrl_tag = br#"{"tag_name":"v99.0.0\n","assets":[]}"#;
        assert_eq!(parse_latest(ctrl_tag), Err(UpdateError::BadAnswer));

        let long_tag = serde_json::to_vec(&serde_json::json!({
            "tag_name": format!("v{}", "1".repeat(128)),
            "assets": []
        }))
        .unwrap();
        assert_eq!(parse_latest(&long_tag), Err(UpdateError::BadAnswer));

        let dup_installer = br#"{
            "tag_name": "v99.0.0",
            "assets": [
                { "name": "VelocityBrowser-99.0.0-setup.exe", "size": 10,
                  "browser_download_url": "https://github.com/a/VelocityBrowser-99.0.0-setup.exe" },
                { "name": "VelocityBrowser-99.0.1-setup.exe", "size": 10,
                  "browser_download_url": "https://github.com/b/VelocityBrowser-99.0.1-setup.exe" }
            ]
        }"#;
        assert_eq!(parse_latest(dup_installer), Err(UpdateError::BadAnswer));
    }
}
