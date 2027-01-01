//! An extension as it arrives: a `.crx` package, a ZIP archive or a folder.
//!
//! Whatever the form, the outcome is the same: the files of the extension
//! held in memory under names that are safe to create, its manifest read
//! and weighed, and its identifier known - proven by the package's
//! signature where there is one. Nothing is written until the user has
//! agreed to what the extension asks for ([`Package::write_to`]).

use std::{
    collections::HashSet,
    fs,
    io::{self, Read, Write},
    path::{Path, PathBuf},
};

use base64::Engine;

use super::{
    crx::{self, CrxError},
    id::id_of_key,
    manifest::{message_from, Manifest, ManifestError, MAX_MANIFEST_BYTES},
    permissions::{assess, Assessment},
    zip::{Archive, Limits, ZipError},
};

/// The largest package file read - downloaded or compressed size, on the
/// way in (over the real limit a real, popular extension needs: Adblock
/// Plus's own current Chrome Web Store package, verified against the
/// actual service, downloads at about 72 MiB, built almost entirely of the
/// declarativeNetRequest rule sets Manifest V3 content blockers must now
/// ship inside their own package rather than fetch at their own choosing).
pub const MAX_PACKAGE_BYTES: u64 = 256 * 1024 * 1024;
/// What an extension may unpack to. `max_total_bytes` matters the most
/// here: that same Adblock Plus package unpacks to about 320 MiB (its rule
/// sets compress well), comfortably past the previous 256 MiB ceiling -
/// which is exactly the "the file is empty or too large" a user saw installing
/// it from the Chrome Web Store. A real, legitimate, very popular
/// extension failing this way means the ceiling was wrong, not the
/// extension; this one leaves real headroom past what it needs.
pub const LIMITS: Limits = Limits {
    max_entries: 20_000,
    max_total_bytes: 512 * 1024 * 1024,
    max_file_bytes: 256 * 1024 * 1024,
};
/// Longest path of a file inside an extension, in characters. The
/// directory an extension is installed into is deep already, and paths on
/// Windows are not endless.
const MAX_PATH_CHARS: usize = 180;
/// Deepest nesting of folders read from a folder on disk.
const MAX_FOLDER_DEPTH: usize = 24;
/// The largest icon shown in the list of extensions.
const MAX_ICON_BYTES: usize = 256 * 1024;

#[derive(Debug, thiserror::Error)]
pub enum PackageError {
    #[error("the file is larger than a package may be")]
    TooLarge,
    #[error("the file could not be read ({0})")]
    Unreadable(io::ErrorKind),
    #[error(transparent)]
    Crx(#[from] CrxError),
    #[error(transparent)]
    Zip(#[from] ZipError),
    #[error(transparent)]
    Manifest(#[from] ManifestError),
    #[error("the package holds a file whose name cannot be used: {0}")]
    BadName(String),
    #[error("the package holds two files whose names differ only in case: {0}")]
    DuplicateName(String),
    #[error("the public key in the manifest is not valid base64")]
    BadKey,
}

impl PackageError {
    /// A stable name of the failure for the page, which has the words.
    pub fn code(&self) -> &'static str {
        match self {
            PackageError::TooLarge | PackageError::Zip(ZipError::TooLarge(_)) => {
                "extension_too_large"
            }
            PackageError::Zip(ZipError::TooManyEntries(_)) => "extension_too_large",
            PackageError::Unreadable(_) => "extension_unreadable",
            PackageError::Crx(CrxError::OldFormat) => "extension_old_package",
            PackageError::Crx(CrxError::BadSignature | CrxError::NoDeveloperProof) => {
                "extension_bad_signature"
            }
            PackageError::Crx(_) | PackageError::Zip(_) => "extension_damaged",
            PackageError::Manifest(err) => err.code(),
            PackageError::BadName(_) | PackageError::DuplicateName(_) => "extension_bad_name",
            PackageError::BadKey => "extension_bad_manifest",
        }
    }
}

impl From<io::Error> for PackageError {
    fn from(err: io::Error) -> Self {
        PackageError::Unreadable(err.kind())
    }
}

/// The form an extension arrived in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    Crx,
    Zip,
    Folder,
}

impl Origin {
    pub const fn as_str(self) -> &'static str {
        match self {
            Origin::Crx => "crx",
            Origin::Zip => "zip",
            Origin::Folder => "folder",
        }
    }
}

/// An extension read into memory, ready to be judged and installed.
#[derive(Debug)]
pub struct Package {
    pub id: String,
    pub origin: Origin,
    /// The identifier is proven by the package's signature. Otherwise it is
    /// what the manifest's own key gives, or one made up for a package
    /// without a key.
    pub verified: bool,
    pub manifest: Manifest,
    /// Name and description as text (messages of the extension resolved).
    pub name: String,
    pub description: String,
    pub assessment: Assessment,
    /// The icon for the list of extensions: a media type and the image.
    pub icon: Option<(&'static str, Vec<u8>)>,
    /// Files left out: the store's own bookkeeping, what operating systems
    /// leave in folders, links.
    pub left_out: usize,
    pub total_bytes: u64,
    /// The files as they will be written, `manifest.json` among them with
    /// the key that fixes the identifier.
    files: Vec<(String, Vec<u8>)>,
}

/// Names Windows reserves for devices, whatever follows a dot.
fn is_reserved_device(component: &str) -> bool {
    // Spaces before the dot do not count for Windows ("nul .js" is NUL),
    // and the superscript digits are port numbers to it as well.
    let stem = component
        .split('.')
        .next()
        .unwrap_or("")
        .trim_end_matches(' ');
    let mut letters = stem.chars();
    let port = match (
        letters.next(),
        letters.next(),
        letters.next(),
        letters.next(),
        letters.next(),
    ) {
        (Some(a), Some(b), Some(c), Some(digit), None) => {
            (digit.is_ascii_digit() || matches!(digit, '\u{b9}' | '\u{b2}' | '\u{b3}'))
                && ((a.eq_ignore_ascii_case(&'c')
                    && b.eq_ignore_ascii_case(&'o')
                    && c.eq_ignore_ascii_case(&'m'))
                    || (a.eq_ignore_ascii_case(&'l')
                        && b.eq_ignore_ascii_case(&'p')
                        && c.eq_ignore_ascii_case(&'t')))
        }
        _ => false,
    };
    port || stem.eq_ignore_ascii_case("CON")
        || stem.eq_ignore_ascii_case("PRN")
        || stem.eq_ignore_ascii_case("AUX")
        || stem.eq_ignore_ascii_case("NUL")
        || stem.eq_ignore_ascii_case("CONIN$")
        || stem.eq_ignore_ascii_case("CONOUT$")
}

/// A name from a package as a path that may be created under the directory
/// of the extension, or `None` if it may not: nothing absolute, nothing
/// that leads out, nothing Windows reads differently from how it is
/// written.
pub fn safe_path(name: &str) -> Option<String> {
    let mut name = name;
    while let Some(rest) = name.strip_prefix("./") {
        name = rest;
    }
    // Windows counts path length in UTF-16 code units, not Rust chars: a
    // codepoint outside the Basic Multilingual Plane (many emoji, CJK
    // Extension-B and beyond) is 1 char but a surrogate pair, 2 units.
    if name.is_empty()
        || name.encode_utf16().count() > MAX_PATH_CHARS
        || name.bytes().filter(|&b| b == b'/').count() > MAX_FOLDER_DEPTH
    {
        return None;
    }
    let valid = name.split('/').all(|component| {
        !(component.is_empty()
            || component == "."
            || component == ".."
            || component.ends_with('.')
            || component.ends_with(' ')
            || component.starts_with(' ')
            || is_reserved_device(component)
            || component.chars().any(|c| {
                c.is_control() || matches!(c, '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
            }))
    });
    valid.then(|| name.to_string())
}

/// Files that are not part of an extension, wherever they lie: left by
/// operating systems and version control.
fn is_litter(path: &str) -> bool {
    path.split('/').any(|component| {
        matches!(
            component,
            "__MACOSX" | ".DS_Store" | "Thumbs.db" | "desktop.ini" | ".git" | ".svn" | ".hg"
        )
    })
}

/// Top-level names beginning with an underscore are the engine's. Two of
/// them belong to an extension; the store's bookkeeping (`_metadata`) makes
/// the engine refuse an unpacked extension, and anything else it refuses
/// too.
fn is_reserved_top_level(path: &str) -> bool {
    let top = path.split('/').next().unwrap_or("");
    top.starts_with('_') && !matches!(top, "_locales" | "_platform_specific")
}

fn icon_type(path: &str) -> Option<&'static str> {
    let extension = path.rsplit_once('.')?.1;
    if extension.eq_ignore_ascii_case("png") {
        Some("image/png")
    } else if extension.eq_ignore_ascii_case("jpg") || extension.eq_ignore_ascii_case("jpeg") {
        Some("image/jpeg")
    } else if extension.eq_ignore_ascii_case("webp") {
        Some("image/webp")
    } else if extension.eq_ignore_ascii_case("gif") {
        Some("image/gif")
    } else {
        None
    }
}

impl Package {
    /// Reads a package file: a `.crx` (its signature is verified) or a ZIP
    /// archive. `languages` are the languages its name is wanted in, best
    /// first.
    pub fn from_bytes(bytes: &[u8], languages: &[&str]) -> Result<Package, PackageError> {
        if !u64::try_from(bytes.len()).is_ok_and(|len| len <= MAX_PACKAGE_BYTES) {
            return Err(PackageError::TooLarge);
        }
        let (archive_bytes, proven) = if crx::looks_like_crx(bytes) {
            let package = crx::open(bytes)?;
            (package.archive, Some(package.public_key))
        } else {
            (bytes, None)
        };
        let archive = Archive::open(archive_bytes, LIMITS)?;
        // An archive made by packing a folder rather than its content has
        // everything one level down.
        fn strip_dot_slash(mut name: &str) -> &str {
            while let Some(rest) = name.strip_prefix("./") {
                name = rest;
            }
            name
        }
        let has_manifest = |prefix: &str| {
            archive.entries().iter().any(|entry| {
                strip_dot_slash(&entry.name)
                    .strip_prefix(prefix)
                    .is_some_and(|n| n.eq_ignore_ascii_case("manifest.json"))
            })
        };
        let prefix = if has_manifest("") {
            String::new()
        } else {
            let mut tops = archive
                .entries()
                .iter()
                .map(|entry| strip_dot_slash(&entry.name))
                .filter(|name| !is_litter(name))
                .filter_map(|name| name.split_once('/').map(|(top, _)| top));
            match tops.next() {
                Some(top) if tops.all(|other| other == top) && has_manifest(&format!("{top}/")) => {
                    format!("{top}/")
                }
                _ => return Err(ManifestError::Missing.into()),
            }
        };
        let mut files = Vec::with_capacity(archive.entries().len());
        let mut seen = HashSet::with_capacity(archive.entries().len());
        let mut left_out = 0;
        for entry in archive.entries() {
            if entry.is_directory {
                continue;
            }
            let Some(name) = strip_dot_slash(&entry.name).strip_prefix(&prefix) else {
                left_out += 1;
                continue;
            };
            if is_litter(name) || is_reserved_top_level(name) {
                left_out += 1;
                continue;
            }
            let path = safe_path(name).ok_or_else(|| PackageError::BadName(clip(name)))?;
            if !seen.insert(path.to_lowercase()) {
                return Err(PackageError::DuplicateName(clip(&path)));
            }
            if path.eq_ignore_ascii_case("manifest.json") && entry.size > MAX_MANIFEST_BYTES as u64
            {
                return Err(ManifestError::TooLarge.into());
            }
            files.push((path, archive.read(entry)?));
        }
        let origin = if proven.is_some() {
            Origin::Crx
        } else {
            Origin::Zip
        };
        Package::assemble(files, left_out, origin, proven, languages, true)
    }

    /// Reads an unpacked extension from a folder. Links are not followed.
    pub fn from_folder(folder: &Path, languages: &[&str]) -> Result<Package, PackageError> {
        let meta = match fs::symlink_metadata(folder) {
            Ok(meta) => meta,
            Err(err) if err.kind() == io::ErrorKind::NotFound => {
                return Err(ManifestError::Missing.into());
            }
            Err(err) => return Err(err.into()),
        };
        if !meta.file_type().is_dir() {
            return Err(PackageError::Unreadable(io::ErrorKind::InvalidInput));
        }
        if !fs::symlink_metadata(folder.join("manifest.json"))
            .is_ok_and(|meta| meta.file_type().is_file())
        {
            return Err(ManifestError::Missing.into());
        }
        let mut files = Vec::new();
        let mut left_out = 0;
        let mut total = 0u64;
        let mut pending: Vec<(PathBuf, String, usize)> =
            vec![(folder.to_path_buf(), String::new(), 0)];
        // Bound directory enumeration too, including ignored entries and
        // empty directories. Count actual files separately as before.
        let mut budget = LIMITS.max_entries * 2;
        while let Some((dir, prefix, depth)) = pending.pop() {
            if !fs::symlink_metadata(&dir)?.is_dir() {
                return Err(PackageError::Unreadable(io::ErrorKind::InvalidInput));
            }
            let mut entries: Vec<_> = fs::read_dir(&dir)?
                .take(budget + 1)
                .collect::<Result<_, _>>()?;
            budget = budget
                .checked_sub(entries.len())
                .ok_or(ZipError::TooManyEntries(LIMITS.max_entries * 2))?;
            entries.sort_by_cached_key(|entry| entry.file_name());
            for entry in entries {
                let kind = entry.file_type()?;
                let Some(name) = entry.file_name().to_str().map(str::to_string) else {
                    return Err(PackageError::BadName(clip(
                        &entry.file_name().to_string_lossy(),
                    )));
                };
                let relative = format!("{prefix}{name}");
                let is_reparse = {
                    #[cfg(windows)]
                    {
                        use std::os::windows::fs::MetadataExt;
                        entry
                            .metadata()
                            .is_ok_and(|meta| meta.file_attributes() & 0x0400 != 0)
                    }
                    #[cfg(not(windows))]
                    {
                        false
                    }
                };
                if kind.is_symlink()
                    || is_reparse
                    || is_litter(&relative)
                    || is_reserved_top_level(&relative)
                {
                    left_out += 1;
                    continue;
                }
                if kind.is_dir() {
                    if depth + 1 > MAX_FOLDER_DEPTH {
                        return Err(PackageError::BadName(clip(&relative)));
                    }
                    pending.push((entry.path(), format!("{relative}/"), depth + 1));
                    continue;
                }
                if !kind.is_file() {
                    left_out += 1;
                    continue;
                }
                let path =
                    safe_path(&relative).ok_or_else(|| PackageError::BadName(clip(&relative)))?;
                if files.len() >= LIMITS.max_entries {
                    return Err(ZipError::TooManyEntries(LIMITS.max_entries).into());
                }
                // The remaining budget, not just this one file's own limit:
                // read_limited's own metadata check then refuses an
                // oversized file before reading any of it, rather than
                // reading up to max_file_bytes only to notice afterwards
                // that it pushed the package's total over budget.
                let remaining = LIMITS.max_total_bytes.saturating_sub(total);
                let is_manifest = path.eq_ignore_ascii_case("manifest.json");
                let limit = if is_manifest {
                    MAX_MANIFEST_BYTES as u64
                } else {
                    LIMITS.max_file_bytes
                };
                let content = match read_limited(&entry.path(), limit.min(remaining)) {
                    Err(PackageError::TooLarge) if is_manifest && remaining >= limit => {
                        return Err(ManifestError::TooLarge.into())
                    }
                    result => result?,
                };
                let len = u64::try_from(content.len()).map_err(|_| PackageError::TooLarge)?;
                total = total.saturating_add(len);
                files.push((path, content));
            }
        }
        Package::assemble(files, left_out, Origin::Folder, None, languages, false)
    }

    fn assemble(
        mut files: Vec<(String, Vec<u8>)>,
        left_out: usize,
        origin: Origin,
        proven_key: Option<Vec<u8>>,
        languages: &[&str],
        duplicates_checked: bool,
    ) -> Result<Package, PackageError> {
        files.sort_by(|a, b| a.0.cmp(&b.0));
        if !duplicates_checked {
            // Windows would make one file of two names that differ in case.
            let mut seen = HashSet::with_capacity(files.len());
            for (path, _) in &files {
                if !seen.insert(path.to_lowercase()) {
                    return Err(PackageError::DuplicateName(clip(path)));
                }
            }
        }
        let file = |path: &str| {
            files
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case(path))
                .map(|(_, content)| content.as_slice())
        };
        let manifest = Manifest::parse(file("manifest.json").ok_or(ManifestError::Missing)?)?;

        // The key that fixes the identifier. Only a signature proves a key:
        // a package with one has the identifier of that key. A package
        // without has an identifier of the browser's own making, derived
        // from the key its manifest names (keys are public: anybody can
        // name anybody's) or, failing that, from its name - so that
        // installing the same unsigned extension again replaces it, and so
        // that it can never be, or replace, the extension whose key it
        // names.
        let standard = base64::engine::general_purpose::STANDARD;
        let derived = |domain: &[u8], material: &[u8]| {
            let mut seed = domain.to_vec();
            seed.extend_from_slice(material);
            ring::digest::digest(&ring::digest::SHA256, &seed)
                .as_ref()
                .to_vec()
        };
        let (key_bytes, verified) = match (&proven_key, &manifest.key) {
            (Some(key), _) => (key.clone(), true),
            (None, Some(key)) => {
                let named = standard
                    .decode(key.trim_end_matches('='))
                    .or_else(|_| standard.decode(key))
                    .or_else(|_| {
                        base64::engine::general_purpose::STANDARD_NO_PAD
                            .decode(key.trim_end_matches('='))
                    })
                    .map_err(|_| PackageError::BadKey)?;
                if named.is_empty() {
                    return Err(PackageError::BadKey);
                }
                (
                    derived(b"velocity: an unsigned extension naming a key\0", &named),
                    false,
                )
            }
            (None, None) => {
                // The name as the extension's own default language has it:
                // the placeholder alone ("__MSG_extName__") is the same in
                // any number of unrelated extensions.
                let mut material = manifest.name.as_bytes().to_vec();
                if let Some(message) = Manifest::message_key(&manifest.name) {
                    let own = manifest
                        .locale_files(&[])
                        .iter()
                        .filter_map(|path| file(path))
                        .find_map(|messages| message_from(messages, message))
                        .unwrap_or_default();
                    material.push(0);
                    material.extend_from_slice(own.as_bytes());
                }
                (
                    derived(b"velocity: an extension without a key\0", &material),
                    false,
                )
            }
        };
        let id = id_of_key(&key_bytes);
        let key = standard.encode(&key_bytes);

        let text = |raw: &str| match Manifest::message_key(raw) {
            Some(message) => manifest
                .locale_files(languages)
                .iter()
                .filter_map(|path| file(path))
                .find_map(|messages| message_from(messages, message))
                .unwrap_or_else(|| raw.to_string()),
            None => raw.to_string(),
        };
        let name = text(&manifest.name);
        let description = text(&manifest.description);
        let icon = manifest.icon_candidates().into_iter().find_map(|path| {
            let kind = icon_type(&path)?;
            let image = file(&path)?;
            (image.len() <= MAX_ICON_BYTES).then(|| (kind, image.to_vec()))
        });
        let assessment = assess(&manifest);

        let rewritten = manifest.with_key(&key);
        for (path, content) in &mut files {
            if path.eq_ignore_ascii_case("manifest.json") {
                *content = rewritten;
                break;
            }
        }
        let total_bytes = files.iter().map(|(_, content)| content.len() as u64).sum();
        Ok(Package {
            id,
            origin,
            verified,
            manifest,
            name,
            description,
            assessment,
            icon,
            left_out,
            total_bytes,
            files,
        })
    }

    pub fn file_count(&self) -> usize {
        self.files.len()
    }

    /// The names of the files, as they will be written.
    pub fn file_names(&self) -> impl Iterator<Item = &str> {
        self.files.iter().map(|(name, _)| name.as_str())
    }

    /// Writes the extension into `dir`, which must not exist yet. If
    /// anything fails, what was written is removed again.
    pub fn write_to(&self, dir: &Path) -> io::Result<()> {
        fs::create_dir_all(dir.parent().unwrap_or(dir))?;
        fs::create_dir(dir)?;
        let written = self.files.iter().try_for_each(|(name, content)| {
            // Names were checked when the package was read; a name that
            // would lead out of the directory is not among them.
            let path = name
                .split('/')
                .fold(dir.to_path_buf(), |path, part| path.join(part));
            if let Some(parent) = path.parent() {
                fs::create_dir_all(parent)?;
            }
            let mut file = fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&path)?;
            file.write_all(content)
        });
        if written.is_err() {
            let _ = fs::remove_dir_all(dir);
        }
        written
    }
}

fn clip(name: &str) -> String {
    name.chars().filter(|c| !c.is_control()).take(80).collect()
}

/// Reads a whole file of at most `limit` bytes.
pub fn read_limited(path: &Path, limit: u64) -> Result<Vec<u8>, PackageError> {
    if !fs::symlink_metadata(path)?.is_file() {
        return Err(PackageError::Unreadable(io::ErrorKind::InvalidInput));
    }
    let mut file = fs::File::open(path)?;
    let meta = file.metadata()?;
    if !meta.is_file() || meta.len() > limit {
        return Err(PackageError::TooLarge);
    }
    let mut bytes = Vec::with_capacity(meta.len().min(1024 * 1024) as usize + 1);
    Read::by_ref(&mut file)
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if !u64::try_from(bytes.len()).is_ok_and(|len| len <= limit) {
        return Err(PackageError::TooLarge);
    }
    Ok(bytes)
}

#[cfg(test)]
pub(crate) mod testkit {
    use crate::extensions::{crx, zip::testkit::File};

    pub const MANIFEST: &str = r#"{
        "manifest_version": 3,
        "name": "__MSG_name__",
        "description": "__MSG_description__",
        "version": "1.2.3",
        "default_locale": "en",
        "permissions": ["storage", "tabs"],
        "host_permissions": ["https://*.example.com/*"],
        "content_scripts": [{ "matches": ["https://*.example.com/*"], "js": ["content.js"] }],
        "background": { "service_worker": "worker.js" },
        "action": { "default_popup": "popup.html" },
        "options_page": "options.html",
        "icons": { "48": "icons/48.png" }
    }"#;

    /// The files of a small extension.
    pub fn files(manifest: &str) -> Vec<File> {
        vec![
            File::new("manifest.json", manifest.as_bytes()),
            File::new("content.js", b"document.title += ' [ext]';"),
            File::new("worker.js", b"// nothing"),
            File::new("popup.html", b"<!doctype html><title>popup</title>"),
            File::new("options.html", b"<!doctype html><title>options</title>"),
            File::stored("icons/48.png", &[0x89, b'P', b'N', b'G', 1, 2, 3]),
            File::new(
                "_locales/en/messages.json",
                br#"{"name": {"message": "Sample extension"}, "description": {"message": "Does little."}}"#,
            ),
            File::new(
                "_locales/ru/messages.json",
                "{\"name\": {\"message\": \"Пример расширения\"}}".as_bytes(),
            ),
        ]
    }

    /// A signed package of [`files`].
    pub fn signed(manifest: &str, developer: &crx::testkit::Signer) -> Vec<u8> {
        let archive = crate::extensions::zip::testkit::archive(&files(manifest));
        crx::testkit::package(&archive, developer, &[&crx::testkit::Signer::ecdsa()])
    }
}

#[cfg(test)]
mod tests {
    use super::{
        testkit::{files, signed, MANIFEST},
        *,
    };
    use crate::extensions::{
        crx::testkit::Signer,
        id::is_valid_id,
        permissions::SiteAccess,
        zip::testkit::{archive, File},
    };

    fn names(package: &Package) -> Vec<&str> {
        package.file_names().collect()
    }

    #[test]
    fn the_limits_hold_a_real_popular_extension() {
        // Adblock Plus's own current Chrome Web Store package, measured
        // directly against the real service (2026-11-30, id
        // cfhdojbkjhnklbpkdaibdccddilifddb): a Manifest V3 content
        // blocker's own declarativeNetRequest rule sets now ship inside
        // the package itself, and this is far from the only extension
        // that does. A user installing it hit "the file is empty or too
        // large" under the limits this replaced (128 MiB downloaded / 256
        // MiB unpacked) - a real, legitimate, very popular extension
        // failing this way means the ceiling was wrong, not the
        // extension.
        const ADBLOCK_PLUS_DOWNLOADED_BYTES: u64 = 75_384_901;
        const ADBLOCK_PLUS_UNPACKED_BYTES: u64 = 335_287_250;
        const { assert!(MAX_PACKAGE_BYTES >= ADBLOCK_PLUS_DOWNLOADED_BYTES) };
        const { assert!(LIMITS.max_total_bytes >= ADBLOCK_PLUS_UNPACKED_BYTES) };
    }

    #[test]
    fn a_signed_package_is_its_developers_extension() {
        let developer = Signer::rsa();
        let package = Package::from_bytes(&signed(MANIFEST, &developer), &["ru", "en"]).unwrap();
        assert_eq!(package.id, developer.id());
        assert!(package.verified);
        assert_eq!(package.origin, Origin::Crx);
        // The name in the language asked for; what that language lacks, in
        // the extension's own default.
        assert_eq!(package.name, "Пример расширения");
        assert_eq!(package.description, "Does little.");
        assert_eq!(package.manifest.version, "1.2.3");
        assert_eq!(
            package.assessment.sites,
            SiteAccess::Listed(vec!["*.example.com".into()])
        );
        assert_eq!(package.assessment.warnings, ["tabs"]);
        assert_eq!(
            package.icon.as_ref().map(|(kind, _)| *kind),
            Some("image/png")
        );
        assert_eq!(package.file_count(), 8);
        assert_eq!(package.left_out, 0);
        let english = Package::from_bytes(&signed(MANIFEST, &developer), &["en"]).unwrap();
        assert_eq!(english.name, "Sample extension");
    }

    #[test]
    fn the_manifest_is_written_with_the_key_of_the_identifier() {
        let developer = Signer::rsa();
        // A manifest that carries another key: the proven one replaces it.
        let manifest = MANIFEST.replacen('{', "{ \"key\": \"c29tZWJvZHkgZWxzZQ==\",", 1);
        let package = Package::from_bytes(&signed(&manifest, &developer), &["en"]).unwrap();
        assert_eq!(package.id, developer.id());
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("ext").join("v1");
        package.write_to(&target).unwrap();
        let written = Manifest::parse(&fs::read(target.join("manifest.json")).unwrap()).unwrap();
        let key = base64::engine::general_purpose::STANDARD
            .decode(written.key.unwrap())
            .unwrap();
        assert_eq!(key, developer.public_key());
        assert_eq!(id_of_key(&key), package.id);
        // Everything else is there as it was.
        assert_eq!(
            fs::read(target.join("content.js")).unwrap(),
            b"document.title += ' [ext]';"
        );
        assert!(target
            .join("_locales")
            .join("ru")
            .join("messages.json")
            .is_file());
        assert_eq!(written.version, "1.2.3");
        // The directory must be new.
        assert!(package.write_to(&target).is_err());
        assert!(
            target.join("manifest.json").is_file(),
            "the first copy is untouched"
        );
    }

    #[test]
    fn a_plain_archive_gets_the_identifier_of_its_key_or_of_its_name() {
        // With a key of its own.
        let manifest = MANIFEST.replacen('{', "{ \"key\": \"QSBrZXkgb2YgaXRzIG93bg==\",", 1);
        let with_key = Package::from_bytes(&archive(&files(&manifest)), &["en"]).unwrap();
        // The key it names is not proven, so the identifier is not that
        // key's: it is one of the browser's making, the same every time.
        assert_ne!(with_key.id, id_of_key(b"A key of its own"));
        assert!(is_valid_id(&with_key.id));
        assert_eq!(
            with_key.id,
            Package::from_bytes(&archive(&files(&manifest)), &["ru"])
                .unwrap()
                .id
        );
        assert!(!with_key.verified);
        assert_eq!(with_key.origin, Origin::Zip);
        // Without: the same name gives the same identifier, another name
        // another.
        let plain = Package::from_bytes(&archive(&files(MANIFEST)), &["en"]).unwrap();
        let again = Package::from_bytes(&archive(&files(MANIFEST)), &["ru"]).unwrap();
        let other = Package::from_bytes(
            &archive(&files(&MANIFEST.replace("__MSG_name__", "Another"))),
            &["en"],
        )
        .unwrap();
        assert!(is_valid_id(&plain.id));
        assert_eq!(plain.id, again.id);
        assert_ne!(plain.id, other.id);
        assert_ne!(plain.id, with_key.id);
        assert!(!plain.verified);
        // A key that is not base64 is not guessed at.
        let manifest = MANIFEST.replacen('{', "{ \"key\": \"not base64 !!\",", 1);
        assert!(matches!(
            Package::from_bytes(&archive(&files(&manifest)), &["en"]),
            Err(PackageError::BadKey)
        ));
    }

    #[test]
    fn an_archive_of_a_folder_is_read_from_inside_the_folder() {
        let nested: Vec<File> = files(MANIFEST)
            .into_iter()
            .map(|file| File {
                name: format!("sample-1.2.3/{}", file.name),
                ..file
            })
            .chain([File::new("__MACOSX/._sample", b"junk")])
            .collect();
        let package = Package::from_bytes(&archive(&nested), &["en"]).unwrap();
        assert!(names(&package).contains(&"manifest.json"));
        assert!(names(&package).contains(&"_locales/en/messages.json"));
        assert_eq!(package.left_out, 1);
        // Two folders, or a manifest nowhere: not an extension.
        let mut two = nested.clone();
        two.push(File::new("other/readme.txt", b"x"));
        assert!(matches!(
            Package::from_bytes(&archive(&two), &["en"]),
            Err(PackageError::Manifest(ManifestError::Missing))
        ));
        assert!(matches!(
            Package::from_bytes(&archive(&[File::new("readme.txt", b"x")]), &["en"]),
            Err(PackageError::Manifest(ManifestError::Missing))
        ));
    }

    #[test]
    fn what_does_not_belong_to_an_extension_is_left_out() {
        let mut all = files(MANIFEST);
        all.extend([
            File::new("_metadata/verified_contents.json", b"{}"),
            File::new("_metadata/computed_hashes.json", b"{}"),
            File::new("_something/else.js", b"x"),
            File::new(".DS_Store", b"x"),
            File::new("img/Thumbs.db", b"x"),
            File::new("_platform_specific/x86-64/helper.dll", b"x"),
            File::new(
                "lib/_private.js",
                b"kept: only top-level names are the engine's",
            ),
        ]);
        let package = Package::from_bytes(&archive(&all), &["en"]).unwrap();
        assert_eq!(package.left_out, 5);
        let kept = names(&package);
        assert!(!kept.iter().any(|name| name.starts_with("_metadata")));
        assert!(kept.contains(&"_platform_specific/x86-64/helper.dll"));
        assert!(kept.contains(&"lib/_private.js"));
        assert!(kept.contains(&"_locales/ru/messages.json"));
    }

    #[test]
    fn an_unsigned_archive_cannot_have_the_identifier_of_a_signed_extension() {
        // A signed package and an archive that names the same key.
        let signer = crate::extensions::crx::testkit::Signer::rsa();
        let signed = Package::from_bytes(
            &crate::extensions::crx::testkit::package(&archive(&files(MANIFEST)), &signer, &[]),
            &["en"],
        )
        .unwrap();
        assert!(signed.verified);
        let key = base64::engine::general_purpose::STANDARD.encode(signer.public_key());
        let manifest = MANIFEST.replacen('{', &format!("{{ \"key\": \"{key}\","), 1);
        let copy = Package::from_bytes(&archive(&files(&manifest)), &["en"]).unwrap();
        assert!(!copy.verified);
        assert_ne!(copy.id, signed.id);
    }

    #[test]
    fn archives_without_a_key_are_told_apart_by_their_own_name() {
        // Two unrelated extensions that use the same placeholder.
        let other = |name: &str| {
            let mut all = files(MANIFEST);
            all[6] = File::new(
                "_locales/en/messages.json",
                format!("{{\"name\": {{\"message\": \"{name}\"}}}}").as_bytes(),
            );
            Package::from_bytes(&archive(&all), &["ru"]).unwrap().id
        };
        assert_ne!(other("One thing"), other("Another thing"));
        assert_eq!(other("One thing"), other("One thing"));
    }

    #[test]
    fn names_that_cannot_be_files_refuse_the_package() {
        for name in [
            "../outside.js",
            "a/../../outside.js",
            "/absolute.js",
            "C:/Windows/x.js",
            "a\\b.js",
            "a//b.js",
            "stream.js:hidden",
            "trailing./x.js",
            "trailing /x.js",
            "con.js",
            "lib/NUL",
            "lib/com7.txt",
            "lib/nul .js",
            "aux  .txt",
            "com\u{b9}.js",
            "LPT\u{b3}",
            "wild*.js",
            "q?.js",
            "tab\tname.js",
        ] {
            let mut all = files(MANIFEST);
            all.push(File::new(name, b"x"));
            let outcome = Package::from_bytes(&archive(&all), &["en"]);
            assert!(
                matches!(outcome, Err(PackageError::BadName(_))),
                "{name}: {:?}",
                outcome.map(|package| package.id)
            );
        }
        let long = format!("{}/x.js", "d".repeat(MAX_PATH_CHARS));
        let mut all = files(MANIFEST);
        all.push(File::new(&long, b"x"));
        assert!(matches!(
            Package::from_bytes(&archive(&all), &["en"]),
            Err(PackageError::BadName(_))
        ));
        // Two names that are one file on Windows.
        let mut all = files(MANIFEST);
        all.push(File::new("Content.JS", b"x"));
        assert!(matches!(
            Package::from_bytes(&archive(&all), &["en"]),
            Err(PackageError::DuplicateName(_))
        ));
        // Names that only look odd are fine.
        for name in [
            "lib/console.js",
            "nul_/x.js",
            "com.js",
            "a b/c d.js",
            "файл.js",
            ".hidden",
            "./popup.html",
            "././lib/a.js",
        ] {
            assert!(safe_path(name).is_some(), "{name}");
        }
        assert_eq!(safe_path("./popup.html").as_deref(), Some("popup.html"));
        assert_eq!(safe_path("./"), None);
        assert_eq!(safe_path("."), None);
        assert_eq!(safe_path("a/./b.js"), None);
    }

    #[test]
    fn archives_with_dot_slash_and_oversized_largest_icon_fall_back_cleanly() {
        let manifest = r#"{
            "manifest_version": 3,
            "name": "DotSlash",
            "version": "1.0",
            "action": { "default_popup": "./popup.html?v=2#main" },
            "icons": { "512": "./icons/huge.png", "128": "./icons/ok.png" }
        }"#;
        let huge = vec![0x89u8; MAX_ICON_BYTES + 1];
        let small = [0x89, b'P', b'N', b'G', 9, 8, 7];
        let package = Package::from_bytes(
            &archive(&[
                File::new("./manifest.json", manifest.as_bytes()),
                File::new("./popup.html", b"<!doctype html>"),
                File::stored("./icons/huge.png", &huge),
                File::stored("./icons/ok.png", &small),
            ]),
            &["en"],
        )
        .unwrap();
        assert_eq!(
            package.manifest.popup_page.as_deref(),
            Some("popup.html?v=2#main")
        );
        assert_eq!(
            package.icon,
            Some(("image/png", small.to_vec())),
            "must fall back to next-largest icon <= MAX_ICON_BYTES"
        );
        assert!(names(&package).contains(&"manifest.json"));
        assert!(names(&package).contains(&"icons/ok.png"));
    }

    #[test]
    fn safe_path_counts_utf16_units_like_windows_does_not_chars() {
        // 😀 is one Rust char outside the Basic Multilingual Plane: two
        // UTF-16 units once Windows actually counts it in a path.
        let chars = "😀".repeat(MAX_PATH_CHARS / 2);
        assert_eq!(chars.chars().count(), MAX_PATH_CHARS / 2);
        assert_eq!(chars.encode_utf16().count(), MAX_PATH_CHARS);
        assert!(safe_path(&chars).is_some(), "right at the limit");
        let over = format!("{chars}x");
        assert_eq!(over.chars().count(), MAX_PATH_CHARS / 2 + 1);
        assert!(
            safe_path(&over).is_none(),
            "{} UTF-16 units must be refused despite only {} chars",
            over.encode_utf16().count(),
            over.chars().count()
        );
    }

    #[test]
    fn read_limited_refuses_a_file_one_byte_over_its_limit() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("big");
        fs::write(&file, vec![7u8; 4096]).unwrap();
        assert!(matches!(
            read_limited(&file, 4095),
            Err(PackageError::TooLarge)
        ));
        assert_eq!(read_limited(&file, 4096).unwrap().len(), 4096);
    }

    #[test]
    fn a_package_that_was_changed_or_is_not_one() {
        let developer = Signer::rsa();
        let mut bytes = signed(MANIFEST, &developer);
        let last = bytes.len() - 30;
        bytes[last] ^= 1;
        let failure = Package::from_bytes(&bytes, &["en"]).unwrap_err();
        assert_eq!(failure.code(), "extension_bad_signature");
        let failure =
            Package::from_bytes(b"neither a package nor an archive", &["en"]).unwrap_err();
        assert_eq!(failure.code(), "extension_damaged");
        let failure = Package::from_bytes(
            &archive(&[File::new("manifest.json", b"{ not json")]),
            &["en"],
        )
        .unwrap_err();
        assert_eq!(failure.code(), "extension_bad_manifest");
        let mut old = b"Cr24".to_vec();
        old.extend_from_slice(&2u32.to_le_bytes());
        old.extend_from_slice(&[0u8; 32]);
        assert_eq!(
            Package::from_bytes(&old, &["en"]).unwrap_err().code(),
            "extension_old_package"
        );
    }

    #[test]
    fn a_folder_is_read_like_a_package() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("my extension");
        // Written by a package, read back as a folder.
        Package::from_bytes(&archive(&files(MANIFEST)), &["en"])
            .unwrap()
            .write_to(&folder)
            .unwrap();
        fs::create_dir_all(folder.join(".git")).unwrap();
        fs::write(folder.join(".git").join("config"), b"x").unwrap();
        fs::write(folder.join("Thumbs.db"), b"x").unwrap();
        let package = Package::from_folder(&folder, &["ru"]).unwrap();
        assert_eq!(package.origin, Origin::Folder);
        assert_eq!(package.name, "Пример расширения");
        assert_eq!(package.file_count(), 8);
        assert_eq!(package.left_out, 2);
        // A folder is unsigned: its identifier is derived, and stable.
        assert!(is_valid_id(&package.id));
        assert_eq!(
            package.id,
            Package::from_folder(&folder, &["en"]).unwrap().id
        );
        assert!(!package.verified);
        // A folder without a manifest is not an extension.
        assert!(matches!(
            Package::from_folder(dir.path(), &["en"]),
            Err(PackageError::Manifest(ManifestError::Missing))
        ));
        assert!(matches!(
            Package::from_folder(&dir.path().join("missing"), &["en"]),
            Err(PackageError::Manifest(ManifestError::Missing))
        ));
    }

    #[cfg(unix)]
    #[test]
    fn links_in_a_folder_are_not_followed() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("ext");
        Package::from_bytes(&archive(&files(MANIFEST)), &["en"])
            .unwrap()
            .write_to(&folder)
            .unwrap();
        let secret = dir.path().join("secret.txt");
        fs::write(&secret, b"not part of the extension").unwrap();
        std::os::unix::fs::symlink(&secret, folder.join("link.txt")).unwrap();
        std::os::unix::fs::symlink(dir.path(), folder.join("up")).unwrap();
        let package = Package::from_folder(&folder, &["en"]).unwrap();
        assert_eq!(package.left_out, 2);
        assert!(!names(&package)
            .iter()
            .any(|name| name.starts_with("link") || name.starts_with("up")));
    }

    #[test]
    fn duplicate_case_variant_fails_before_decompressing_corrupt_payload() {
        let corrupt_dup = File {
            method: Some(8),
            ..File::stored("CONTENT.JS", &[0xFF; 32])
        };
        let mut all = files(MANIFEST);
        all.push(corrupt_dup);
        let err = Package::from_bytes(&archive(&all), &["en"]).unwrap_err();
        assert!(
            matches!(err, PackageError::DuplicateName(_)),
            "expected DuplicateName before inflate, got {err:?}"
        );
    }

    #[test]
    fn reserved_device_names_cover_case_variants_ports_and_console_aliases() {
        for bad in [
            "conin$",
            "CONOUT$.txt",
            "com0.js",
            "lpt\u{b2}.js",
            "Aux .html",
        ] {
            assert!(is_reserved_device(bad), "expected reserved: {bad}");
        }
        for ok in ["console.js", "command.js", "lpt10.js", "null.js", "com.js"] {
            assert!(!is_reserved_device(ok), "expected allowed: {ok}");
        }
        assert_eq!(icon_type("icons/icon.PNG"), Some("image/png"));
        assert_eq!(icon_type("icons/icon.JpEg"), Some("image/jpeg"));
        assert_eq!(icon_type("icons/icon.svg"), None);
    }

    #[cfg(unix)]
    #[test]
    fn from_folder_rejects_symlink_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("real-manifest.json");
        fs::write(&target, MANIFEST.as_bytes()).unwrap();
        let ext = dir.path().join("ext");
        fs::create_dir(&ext).unwrap();
        std::os::unix::fs::symlink(&target, ext.join("manifest.json")).unwrap();
        assert!(matches!(
            Package::from_folder(&ext, &["en"]),
            Err(PackageError::Manifest(ManifestError::Missing))
        ));
    }

    #[test]
    fn read_limited_accepts_empty_file_and_litter_filters_vcs_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let empty = dir.path().join("empty");
        fs::write(&empty, b"").unwrap();
        assert!(read_limited(&empty, 0).unwrap().is_empty());
        assert!(is_litter(".hg/store"));
        assert!(is_litter("a/desktop.ini"));
        assert!(!is_litter("src/index.js"));
        assert!(is_reserved_top_level("_metadata/x.json"));
        assert!(!is_reserved_top_level("_locales/en/messages.json"));
    }
}
