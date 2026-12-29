//! The extensions of a profile of the Chromium family: which there are,
//! where each came from, and whether it was on - for the user to choose
//! which of them Velocity installs again.
//!
//! The browser records its extensions under `extensions.settings` of the
//! profile's `Secure Preferences` (Windows keeps them there, protected) and
//! `Preferences`: an entry per identifier, with how it was installed
//! (`location`), where its files are (`path`), whether it is switched off
//! (`disable_reasons`, or `state` in older versions) and, in some versions,
//! a copy of its manifest. The manifest's `update_url` names the store it
//! came from.
//!
//! **Nothing is copied.** An extension of the Chrome Web Store or of Edge
//! Add-ons is fetched again from that store by the page of extensions, and
//! goes through the same check of its signature and the same review as any
//! other: the files the other browser keeps are unpacked, no longer signed,
//! and nothing would tell an altered copy from the real one. An unpacked
//! extension (loaded from a folder in developer mode) has no store; it is
//! read from its folder only when the user asks for it, and that read is not
//! part of this module (see `crate::extensions::commands`).
//!
//! **Only named files are opened:** the two preference files, and under the
//! profile's `Extensions` folder the `manifest.json` of an extension and the
//! `messages.json` its name is in - by a path whose every part was checked,
//! through no link. A path an entry names is never followed out of that
//! folder, and the folder of an unpacked extension is not looked at here.
//!
//! **Not taken over:** an extension's settings and data, the other browser's
//! own extensions (component ones, those installed with it), and those its
//! store or Safe Browsing marked as harmful. One an organisation installed by
//! policy is listed, but not offered.

use std::{
    collections::{HashMap, HashSet},
    fs, io,
    path::{Component, Path, PathBuf},
};

use serde_json::{json, Map, Value};

use super::{clean_label, files, Family, ImportError, Part, Source};
use crate::extensions::{
    id::is_valid_id,
    manifest::{message_from, Manifest, MAX_MANIFEST_BYTES},
    permissions::{assess, Blocker},
    webstore::Store,
};

/// The largest preference file read (it holds much else, and grows).
const MAX_PREFERENCES_BYTES: u64 = 32 * 1024 * 1024;
/// Most entries of `extensions.settings` looked at.
pub const MAX_EXTENSIONS: usize = 500;
/// The files the extensions are recorded in, the one whose word counts
/// first.
pub const PREFERENCE_FILES: [&str; 2] = ["Secure Preferences", "Preferences"];

/// `location` of an entry, as the Chromium family numbers them.
mod location {
    /// From a store, or a package file the user opened.
    pub const INTERNAL: i64 = 1;
    /// Installed by another program on this computer (a file of settings,
    /// the registry, or a download that file asked for).
    pub const EXTERNAL_PREF: i64 = 2;
    pub const EXTERNAL_REGISTRY: i64 = 3;
    pub const EXTERNAL_PREF_DOWNLOAD: i64 = 6;
    /// Loaded from a folder in developer mode.
    pub const UNPACKED: i64 = 4;
    /// The browser's own.
    pub const COMPONENT: i64 = 5;
    pub const EXTERNAL_COMPONENT: i64 = 10;
    /// Installed by an organisation's policy.
    pub const EXTERNAL_POLICY_DOWNLOAD: i64 = 7;
    pub const EXTERNAL_POLICY: i64 = 9;
    /// Loaded from a folder named on the command line.
    pub const COMMAND_LINE: i64 = 8;
}

/// `state` of an entry in older versions: off, on, and an extension another
/// program installed that the user removed (kept so that it is not
/// installed again).
const STATE_DISABLED: i64 = 0;
const STATE_UNINSTALLED: i64 = 2;

/// Where an extension of the other browser can be had again.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Origin {
    /// A store Velocity fetches extensions from.
    Store(Store),
    /// A folder it was loaded from in developer mode.
    Unpacked,
    /// Another store, or an updater of its own: not fetched.
    Other,
}

impl Origin {
    /// The name a page is told.
    pub const fn word(self) -> &'static str {
        match self {
            Origin::Store(store) => store.source(),
            Origin::Unpacked => "unpacked",
            Origin::Other => "other",
        }
    }
}

/// Why an extension is listed but cannot be taken over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Withheld {
    /// An organisation installed it by policy.
    Policy,
    /// It comes from a store Velocity does not fetch from.
    OtherStore,
    /// An unpacked extension whose folder is not one on a local disk.
    NoFolder,
    /// It is something Velocity does not install.
    Blocked(Blocker),
}

impl Withheld {
    /// The name a page has the words for.
    pub const fn code(self) -> &'static str {
        match self {
            Withheld::Policy => "policy",
            Withheld::OtherStore => "other_store",
            Withheld::NoFolder => "no_folder",
            Withheld::Blocked(Blocker::ProxyPermission) => "proxy_permission",
            Withheld::Blocked(Blocker::App) => "app",
            Withheld::Blocked(Blocker::Theme) => "theme",
            Withheld::Blocked(Blocker::ManifestVersion) => "manifest_version",
        }
    }
}

/// An extension of the other browser.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FoundExtension {
    /// Its identifier there (an unpacked one gets another one here).
    pub id: String,
    pub name: String,
    pub version: String,
    pub origin: Origin,
    /// It was switched on there.
    pub enabled: bool,
    /// It was on the toolbar there.
    pub pinned: bool,
    /// Another program on this computer installed it.
    pub by_program: bool,
    /// Why it cannot be taken over, if it cannot.
    pub withheld: Option<Withheld>,
    /// The folder of an unpacked extension. Kept by the host: never told to
    /// a page.
    pub folder: Option<PathBuf>,
}

impl FoundExtension {
    /// Can it be taken over at all?
    pub fn offered(&self) -> bool {
        self.withheld.is_none()
    }
}

/// The extensions of a profile, by name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ExtensionSet {
    pub extensions: Vec<FoundExtension>,
    /// The profile recorded more than [`MAX_EXTENSIONS`]; the rest was not
    /// looked at.
    pub truncated: bool,
}

impl ExtensionSet {
    /// What a page is told of them: names, versions, stores and reasons -
    /// never a path. `installed` is the version of each extension Velocity
    /// has, by identifier.
    pub fn told(&self, installed: &HashMap<&str, &str>) -> Value {
        let limit = crate::extensions::MAX_OFFERS;
        let mut defaults = Vec::new();
        let mut first = Vec::new();
        let mut offered = 0;
        let mut rows = Vec::with_capacity(self.extensions.len());
        for (index, extension) in self.extensions.iter().enumerate() {
            let version = installed.get(extension.id.as_str());
            if extension.offered() {
                offered += 1;
                if first.len() < limit {
                    first.push(index);
                }
                if defaults.len() < limit
                    && matches!(extension.origin, Origin::Store(_))
                    && extension.enabled
                    && !extension.by_program
                    && version.is_none()
                {
                    defaults.push(index);
                }
            }
            rows.push(json!({
                "id": extension.id,
                "name": extension.name,
                "version": extension.version,
                "store": extension.origin.word(),
                "enabled": extension.enabled,
                "pinned": extension.pinned,
                "by_program": extension.by_program,
                "blocked": extension.withheld.map(Withheld::code),
                "installed": version,
            }));
        }
        let mut reply = json!({"truncated": self.truncated,
            "choice":{"offered":offered,"defaults":defaults,"first":first,"limit":limit}});
        reply["extensions"] = Value::Array(rows);
        reply
    }
}

/// Reads which extensions the profile of `source` has. `languages` are the
/// languages their names are wanted in, best first.
pub fn read_extensions(source: &Source, languages: &[&str]) -> Result<ExtensionSet, ImportError> {
    if source.family != Family::Chromium || source.preferences.is_empty() {
        return Err(ImportError::Missing(Part::Extensions));
    }
    let mut documents = Vec::new();
    let mut failure = None;
    for file in &source.preferences {
        let read = files::read_limited(file, MAX_PREFERENCES_BYTES)
            .map_err(|err| err.for_part(Part::Extensions))
            .and_then(|bytes| {
                serde_json::from_slice::<Value>(&bytes)
                    .map_err(|_| ImportError::Malformed(Part::Extensions))
            });
        match read {
            Ok(document) => documents.push(document),
            Err(err) => {
                tracing::debug!(
                    code = err.code(),
                    "a preference file of another browser was not read"
                );
                failure.get_or_insert(err);
            }
        }
    }
    // One of the two is enough; neither is a failure.
    if documents.is_empty() {
        return Err(failure.unwrap_or(ImportError::Missing(Part::Extensions)));
    }
    let settings_of = |document: &Value| -> Option<Map<String, Value>> {
        document
            .get("extensions")?
            .get("settings")?
            .as_object()
            .cloned()
    };
    // The entry of the file that is named first wins: the browser keeps the
    // current, protected record in `Secure Preferences`.
    let mut entries: Vec<(String, Value)> = Vec::new();
    let mut seen = HashSet::new();
    let mut truncated = false;
    for document in &documents {
        let Some(settings) = settings_of(document) else {
            continue;
        };
        for (id, entry) in settings {
            if !is_valid_id(&id) || seen.contains(&id) {
                continue;
            }
            if entries.len() >= MAX_EXTENSIONS {
                truncated = true;
                break;
            }
            seen.insert(id.clone());
            entries.push((id, entry));
        }
    }
    let pinned: HashSet<String> = documents
        .iter()
        .filter_map(|document| {
            document
                .get("extensions")?
                .get("pinned_extensions")?
                .as_array()
        })
        .flatten()
        .filter_map(Value::as_str)
        .filter(|id| is_valid_id(id))
        .map(str::to_string)
        .collect();
    let extensions_dir = source.dir.join("Extensions");
    let mut extensions: Vec<FoundExtension> = entries
        .iter()
        .filter_map(|(id, entry)| read_entry(id, entry, &extensions_dir, &pinned, languages))
        .collect();
    extensions.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.id.cmp(&b.id))
    });
    Ok(ExtensionSet {
        extensions,
        truncated,
    })
}

/// One entry of `extensions.settings`, if it is an extension the user
/// installed that is worth listing.
fn read_entry(
    id: &str,
    entry: &Value,
    extensions_dir: &Path,
    pinned: &HashSet<String>,
    languages: &[&str],
) -> Option<FoundExtension> {
    let entry = entry.as_object()?;
    let number = |key: &str| entry.get(key).and_then(Value::as_i64);
    let flag = |key: &str| entry.get(key).and_then(Value::as_bool).unwrap_or(false);
    let place = number("location")?;
    // The browser's own, those it was installed with, and what was removed.
    if matches!(place, location::COMPONENT | location::EXTERNAL_COMPONENT)
        || flag("was_installed_by_default")
        || flag("was_installed_by_oem")
        || number("state") == Some(STATE_UNINSTALLED)
    {
        return None;
    }
    // What its store or Safe Browsing marked as harmful.
    let blocklisted = ["blacklist", "blocklist"].iter().any(|key| flag(key))
        || ["blacklist_state", "blocklist_state"]
            .iter()
            .any(|key| number(key).is_some_and(|state| state > 0));
    if blocklisted {
        return None;
    }
    let unpacked = matches!(place, location::UNPACKED | location::COMMAND_LINE);
    let known = matches!(
        place,
        location::INTERNAL
            | location::EXTERNAL_PREF
            | location::EXTERNAL_REGISTRY
            | location::EXTERNAL_PREF_DOWNLOAD
            | location::EXTERNAL_POLICY_DOWNLOAD
            | location::EXTERNAL_POLICY
    );
    if !unpacked && !known {
        return None;
    }
    let path = entry.get("path").and_then(Value::as_str).unwrap_or("");
    // A packed extension's files: only by a path of the one shape the
    // browser writes, under its `Extensions` folder.
    let files_dir = if unpacked {
        None
    } else {
        packed_dir(extensions_dir, id, path)
    };
    // The copy in the entry (older versions keep one), else the file.
    let manifest = entry
        .get("manifest")
        .filter(|value| value.is_object())
        .and_then(|copy| serde_json::to_vec(copy).ok())
        .and_then(|bytes| Manifest::parse(&bytes).ok())
        .or_else(|| {
            files_dir
                .as_deref()
                .and_then(|dir| read_file(dir, &["manifest.json"]))
                .and_then(|bytes| Manifest::parse(&bytes).ok())
        });
    let folder = if unpacked { local_folder(path) } else { None };
    // A packed extension without a manifest is one being removed or
    // damaged: there is nothing to say about it, and nothing to fetch.
    if manifest.is_none() && !unpacked {
        return None;
    }
    let folder_name = folder
        .as_deref()
        .and_then(Path::file_name)
        .and_then(|name| name.to_str())
        .map(clean_label)
        .filter(|name| !name.is_empty());
    let name = manifest
        .as_ref()
        .and_then(|manifest| shown_name(manifest, files_dir.as_deref(), languages))
        .or(folder_name)
        .unwrap_or_else(|| id.to_string());
    let origin = if unpacked {
        Origin::Unpacked
    } else {
        manifest
            .as_ref()
            .and_then(|manifest| store_of(manifest.update_url.as_deref()))
            .map_or(Origin::Other, Origin::Store)
    };
    let blocker = manifest
        .as_ref()
        .and_then(|manifest| assess(manifest).blockers.first().copied());
    let withheld = if matches!(
        place,
        location::EXTERNAL_POLICY | location::EXTERNAL_POLICY_DOWNLOAD
    ) {
        Some(Withheld::Policy)
    } else if origin == Origin::Other {
        Some(Withheld::OtherStore)
    } else if unpacked && folder.is_none() {
        Some(Withheld::NoFolder)
    } else {
        blocker.map(Withheld::Blocked)
    };
    // Newer versions keep a list of reasons, older ones a number of bits
    // with `state` beside it.
    let disabled = match entry.get("disable_reasons") {
        Some(Value::Array(reasons)) => !reasons.is_empty(),
        Some(Value::Number(bits)) => bits.as_i64() != Some(0),
        Some(_) => false,
        None => number("state") == Some(STATE_DISABLED),
    };
    Some(FoundExtension {
        id: id.to_string(),
        name,
        version: manifest
            .as_ref()
            .map(|manifest| manifest.version.clone())
            .unwrap_or_default(),
        origin,
        enabled: !disabled,
        pinned: pinned.contains(id),
        by_program: matches!(
            place,
            location::EXTERNAL_PREF
                | location::EXTERNAL_REGISTRY
                | location::EXTERNAL_PREF_DOWNLOAD
        ),
        withheld,
        folder: if withheld.is_none() { folder } else { None },
    })
}

/// The store an update address names: the Chrome Web Store's or Edge
/// Add-ons', told by host and path as the browsers tell them (the scheme
/// does not matter; old manifests have `http`).
pub fn store_of(update_url: Option<&str>) -> Option<Store> {
    let url = url::Url::parse(update_url?).ok()?;
    if !matches!(url.scheme(), "http" | "https") || url.port().is_some() {
        return None;
    }
    match (url.host_str()?, url.path()) {
        ("clients2.google.com", "/service/update2/crx") => Some(Store::ChromeWebStore),
        ("edge.microsoft.com", "/extensionwebstorebase/v1/crx") => Some(Store::EdgeAddons),
        _ => None,
    }
}

/// The directory of a packed extension's files, by the path its entry
/// names: exactly `<id>/<version folder>` (with either slash), under the
/// profile's `Extensions` folder. Anything else - an absolute path, a drive,
/// a step up, another extension's folder, more parts - is not followed.
fn packed_dir(extensions_dir: &Path, id: &str, path: &str) -> Option<PathBuf> {
    let parts: Vec<&str> = path.split(['/', '\\']).collect();
    let [first, second] = parts.as_slice() else {
        return None;
    };
    if *first != id || !is_plain_name(second) {
        return None;
    }
    unlinked(extensions_dir, &[first, second]).filter(|dir| dir.is_dir())
}

/// A name of one folder or file the browser makes: letters, digits, dots,
/// dashes and underscores, not beginning with a dot.
fn is_plain_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && !name.starts_with('.')
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// `base` joined with `parts`, if none of what they name below `base` is a
/// link (or a junction) - which could lead anywhere, including, unlike
/// [`stays_on_this_computer`], somewhere that still passes for local: a
/// fixed, well-known name (an extension's own folder here; a browser's
/// directory in `discover`) is never itself a link in a real install, so
/// any link standing in for one is treated as reason enough on its own,
/// with no need to ask where it leads.
pub(super) fn unlinked(base: &Path, parts: &[&str]) -> Option<PathBuf> {
    let mut path = base.to_path_buf();
    for part in parts {
        if part.is_empty() || *part == "." || *part == ".." || part.contains(['/', '\\', '\0']) {
            return None;
        }
        path.push(part);
        let kind = fs::symlink_metadata(&path).ok()?.file_type();
        if kind.is_symlink() {
            return None;
        }
    }
    Some(path)
}

/// Reads a file below an extension's directory, by plain names only.
fn read_file(dir: &Path, parts: &[&str]) -> Option<Vec<u8>> {
    if !parts.iter().all(|part| is_plain_name(part)) {
        return None;
    }
    let file = unlinked(dir, parts).filter(|file| file.is_file())?;
    files::read_limited(&file, MAX_MANIFEST_BYTES as u64).ok()
}

/// The name of an extension as it shows it in one of `languages`: its own
/// messages resolved where its files are.
fn shown_name(manifest: &Manifest, files_dir: Option<&Path>, languages: &[&str]) -> Option<String> {
    let text = match Manifest::message_key(&manifest.name) {
        None => manifest.name.clone(),
        Some(key) => {
            let dir = files_dir?;
            manifest.locale_files(languages).iter().find_map(|path| {
                let parts: Vec<&str> = path.split('/').collect();
                read_file(dir, &parts).and_then(|bytes| message_from(&bytes, key))
            })?
        }
    };
    let name = clean_label(&text);
    (!name.is_empty()).then_some(name)
}

/// The folder of an unpacked extension as its entry names it, if its path
/// is one of a folder on a disk of this computer: absolute, with no step up,
/// and on Windows on a drive - never a share of another computer, which
/// reading would make this one connect to. Nothing is opened here: that the
/// drive is not a network drive, and that no link on the way leads off this
/// computer, is checked when the folder is about to be read
/// ([`stays_on_this_computer`]).
fn local_folder(path: &str) -> Option<PathBuf> {
    if path.is_empty() || path.len() > 1024 || path.chars().any(char::is_control) {
        return None;
    }
    let folder = PathBuf::from(path);
    if !folder.is_absolute() {
        return None;
    }
    for component in folder.components() {
        match component {
            Component::Prefix(prefix) => {
                use std::path::Prefix::{Disk, VerbatimDisk};
                if !matches!(prefix.kind(), Disk(_) | VerbatimDisk(_)) {
                    return None;
                }
            }
            Component::ParentDir => return None,
            _ => {}
        }
    }
    Some(folder)
}

/// How many links on the way to a folder are looked through before it is
/// given up on (links that lead round in a circle, say).
const MAX_LINKS: usize = 16;

/// Why a path in the folder of an unpacked extension is not read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotRead {
    /// It is not on a disk of this computer: it is on a share or a network
    /// drive, or a link on the way leads to one.
    Elsewhere,
    /// Something on the way to it could not be looked at, or links lead
    /// round in a circle: where it leads is not known, and it is not
    /// followed.
    Unknown,
}

/// Does `path` - in an unpacked extension's folder, about to be read - stay
/// on this computer? Asked before anything there is opened. On Windows its
/// drive must be a disk of this computer, not a drive mapped to a network
/// folder, and no link on the way - a symbolic link or a junction, at the
/// folder or above it - may lead anywhere but such a drive. A link's target
/// is read where the link is, never followed: following one to a network
/// folder would make Windows connect there by itself, bypassing the proxy
/// and with the user's credentials (as a `file:` address of a share would,
/// see `navigation::is_local_file_url`). Other reparse points (OneDrive's
/// files, say) are not links: they stay on their own drive. A path to
/// nothing stays on this computer too - reading it finds it missing.
pub fn stays_on_this_computer(path: &Path) -> Result<(), NotRead> {
    stays_local(path, &drive_is_local)
}

/// [`stays_on_this_computer`], with what is local up to `starts_local`: it
/// is asked about the path as written, and about each path a link leads to,
/// before anything of it is opened.
fn stays_local(path: &Path, starts_local: &dyn Fn(&Path) -> bool) -> Result<(), NotRead> {
    let mut path = plain(path);
    let mut links = 0;
    'path: loop {
        if !starts_local(&path) {
            return Err(NotRead::Elsewhere);
        }
        let parts: Vec<Component<'_>> = path.components().collect();
        let Some((mut at, first)) = start_of(&parts) else {
            return Err(NotRead::Elsewhere);
        };
        for (index, part) in parts.iter().enumerate().skip(first) {
            let Component::Normal(name) = part else {
                // A plain path has no steps; whatever else is there is not
                // followed.
                return Err(NotRead::Unknown);
            };
            at.push(name);
            let kind = match fs::symlink_metadata(&at) {
                Ok(metadata) => metadata.file_type(),
                Err(err) if err.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(_) => return Err(NotRead::Unknown),
            };
            if !kind.is_symlink() {
                continue;
            }
            links += 1;
            if links > MAX_LINKS {
                return Err(NotRead::Unknown);
            }
            let Ok(target) = fs::read_link(&at) else {
                return Err(NotRead::Unknown);
            };
            // A relative target is read from the folder the link is in, as
            // Windows reads it; the rest of the path goes on from the target.
            let mut next = at.parent().map(Path::to_path_buf).unwrap_or_default();
            next.push(target);
            next.extend(&parts[index + 1..]);
            path = plain(&next);
            continue 'path;
        }
        return Ok(());
    }
}

/// `path` without `.`, and with each `..` taking away the name before it -
/// the way Windows reads the target of a link.
fn plain(path: &Path) -> PathBuf {
    let mut plain = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                plain.pop();
            }
            other => plain.push(other),
        }
    }
    plain
}

/// Where a path begins - on Windows a drive (`C:\`), elsewhere the root - and
/// the index of its first name; None for anything else (a share, a device).
#[cfg(windows)]
fn start_of(parts: &[Component<'_>]) -> Option<(PathBuf, usize)> {
    use std::path::Prefix::{Disk, VerbatimDisk};
    match parts {
        [Component::Prefix(prefix), Component::RootDir, ..]
            if matches!(prefix.kind(), Disk(_) | VerbatimDisk(_)) =>
        {
            let mut start = PathBuf::from(prefix.as_os_str());
            start.push(Component::RootDir);
            Some((start, 2))
        }
        _ => None,
    }
}

#[cfg(not(windows))]
fn start_of(parts: &[Component<'_>]) -> Option<(PathBuf, usize)> {
    match parts {
        [Component::RootDir, ..] => Some((PathBuf::from("/"), 1)),
        _ => None,
    }
}

/// Is the drive `path` is on a disk of this computer? Windows says what kind
/// of drive a letter is without going to it.
#[cfg(windows)]
fn drive_is_local(path: &Path) -> bool {
    use std::path::Prefix::{Disk, VerbatimDisk};
    use windows::{core::HSTRING, Win32::Storage::FileSystem::GetDriveTypeW};
    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return false;
    };
    let (Disk(letter) | VerbatimDisk(letter)) = prefix.kind() else {
        return false;
    };
    let root = HSTRING::from(format!("{}:\\", char::from(letter)));
    // SAFETY: a plain query, given a valid string that ends in NUL.
    let kind = unsafe { GetDriveTypeW(&root) };
    // DRIVE_REMOVABLE, DRIVE_FIXED, DRIVE_CDROM and DRIVE_RAMDISK are this
    // computer's. DRIVE_REMOTE is not, nor is a drive that is not there
    // (DRIVE_NO_ROOT_DIR) or one Windows does not know (DRIVE_UNKNOWN).
    matches!(kind, 2 | 3 | 5 | 6)
}

/// There are no drives to tell apart.
#[cfg(not(windows))]
fn drive_is_local(_: &Path) -> bool {
    true
}

/// The extensions read from each listed profile, and the ones handed over
/// to the page of extensions - what the pages may name, by identifier. A
/// path never crosses the bridge: the host keeps the folders of unpacked
/// extensions and reads one only for the page of extensions, when asked.
#[derive(Debug, Default)]
pub struct ExtensionChoices {
    /// By the id of the profile they were read from.
    read: HashMap<String, Vec<FoundExtension>>,
    handover: Option<Handover>,
    /// The folders of the unpacked extensions the page of extensions took,
    /// by their identifier in the other browser.
    folders: HashMap<String, PathBuf>,
}

/// Extensions the user chose to take over, for the page of extensions to
/// fetch and offer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Handover {
    /// The browser they come from, as it is shown.
    pub browser: String,
    pub items: Vec<FoundExtension>,
}

impl Handover {
    /// What the page of extensions is told: each one's name, where it is to
    /// be fetched from, and whether it was on and on the toolbar there. The
    /// folder of an unpacked one is not among it.
    pub fn told(&self) -> Value {
        let mut stores = Vec::new();
        let mut folders = Vec::new();
        let mut items = Vec::with_capacity(self.items.len());
        for (i, item) in self.items.iter().enumerate() {
            match item.origin {
                Origin::Store(_) => stores.push(i),
                Origin::Unpacked => folders.push(i),
                Origin::Other => {}
            }
            items.push(json!({
                "id": item.id, "name": item.name, "version": item.version,
                "store": item.origin.word(), "enabled": item.enabled, "pinned": item.pinned,
            }));
        }
        let mut reply = json!({"browser": self.browser, "stores":stores, "folders":folders});
        reply["items"] = Value::Array(items);
        reply
    }
}

/// Why extensions could not be handed over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoverError {
    /// The profile's extensions were not read, or the profile is gone.
    NotRead,
    /// None asked for, or more than may be offered together.
    Count,
    /// An extension that is not in the list read, or that is not offered.
    NotOffered,
}

impl ExtensionChoices {
    /// Keeps what was read from the profile listed under `source`.
    pub fn set(&mut self, source: &str, extensions: Vec<FoundExtension>) {
        self.read.insert(source.to_string(), extensions);
    }

    /// What was read from the profile listed under `source`.
    pub fn get(&self, source: &str) -> Option<&[FoundExtension]> {
        self.read.get(source).map(Vec::as_slice)
    }

    /// Forgets what was read from profiles no longer listed.
    pub fn retain_sources(&mut self, listed: &HashSet<&str>) {
        self.read
            .retain(|source, _| listed.contains(source.as_str()));
    }

    /// Hands the extensions `ids` of the profile listed under `source` over
    /// to the page of extensions - each must be one read from it that can
    /// be taken over - replacing what was handed over before and not taken.
    /// At most `max` at once. Returns how many were handed over.
    pub fn hand_over(
        &mut self,
        source: &str,
        browser: &str,
        ids: &[String],
        max: usize,
    ) -> Result<usize, HandoverError> {
        let read = self.read.get(source).ok_or(HandoverError::NotRead)?;
        let mut wanted = HashSet::new();
        let mut ordered = Vec::new();
        for id in ids {
            if wanted.insert(id.as_str()) {
                if wanted.len() > max {
                    return Err(HandoverError::Count);
                }
                ordered.push(id.as_str());
            }
        }
        if ordered.is_empty() {
            return Err(HandoverError::Count);
        }
        let mut available = HashMap::with_capacity(ordered.len());
        for item in read {
            if item.offered() && wanted.contains(item.id.as_str()) {
                available.entry(item.id.as_str()).or_insert(item);
                if available.len() == ordered.len() {
                    break;
                }
            }
        }
        let items: Vec<_> = ordered
            .into_iter()
            .map(|id| {
                available
                    .get(id)
                    .copied()
                    .cloned()
                    .ok_or(HandoverError::NotOffered)
            })
            .collect::<Result<_, _>>()?;
        let count = items.len();
        self.handover = Some(Handover {
            browser: browser.to_string(),
            items,
        });
        Ok(count)
    }

    /// Takes what was handed over, once. The folders of its unpacked
    /// extensions stay with the host, for [`folder`](Self::folder).
    pub fn take(&mut self) -> Option<Handover> {
        let handover = self.handover.take()?;
        self.folders = handover
            .items
            .iter()
            .filter_map(|item| Some((item.id.clone(), item.folder.clone()?)))
            .collect();
        Some(handover)
    }

    /// The folder of the unpacked extension `id` of what was taken last.
    pub fn folder(&self, id: &str) -> Option<&Path> {
        self.folders.get(id).map(PathBuf::as_path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn import_projection_bounds_selection_and_excludes_blocked_and_installed_defaults() {
        let mut extensions: Vec<_> = (0..500)
            .map(|id| FoundExtension {
                id: id.to_string(),
                name: format!("Extension {id}"),
                version: "1".into(),
                origin: Origin::Store(Store::ChromeWebStore),
                enabled: true,
                pinned: false,
                by_program: false,
                withheld: None,
                folder: None,
            })
            .collect();
        extensions[0].withheld = Some(Withheld::Policy);
        extensions[1].by_program = true;
        extensions[2].enabled = false;
        extensions[3].origin = Origin::Unpacked;
        let set = ExtensionSet {
            extensions,
            truncated: false,
        };
        let reply = set.told(&HashMap::from([("4", "1")]));
        let choice = &reply["choice"];
        assert_eq!(choice["offered"], 499);
        assert_eq!(choice["first"], json!((1..=32).collect::<Vec<_>>()));
        assert_eq!(choice["defaults"], json!((5..=36).collect::<Vec<_>>()));
        assert!(choice.to_string().len() < 256);
        let mut choices = ExtensionChoices::default();
        choices.set("profile", set.extensions);
        let ids = ["499", "3", "499", "5"].map(str::to_string);
        assert_eq!(choices.hand_over("profile", "Browser", &ids, 32), Ok(3));
        let batch = choices.take().unwrap().told();
        assert_eq!(batch["stores"], json!([0, 2]));
        assert_eq!(batch["folders"], json!([1]));
        assert_eq!(batch["items"][0]["id"], "499");
        assert_eq!(
            choices.hand_over("profile", "Browser", &["0".into()], 32),
            Err(HandoverError::NotOffered)
        );
    }

    #[test]
    fn an_unpacked_extensions_folder_must_be_on_a_disk_of_this_computer() {
        for refused in [
            "",
            "relative",
            "..",
            "dev/ext",
            "..\\..\\Windows",
            "\\\\server\\share\\ext",
            "\\\\?\\UNC\\server\\share\\ext",
            "\\\\.\\pipe\\name",
        ] {
            assert_eq!(local_folder(refused), None, "{refused}");
        }
        if cfg!(windows) {
            for accepted in ["C:\\Users\\me\\dev\\ext", "\\\\?\\D:\\ext"] {
                assert_eq!(
                    local_folder(accepted),
                    Some(PathBuf::from(accepted)),
                    "{accepted}"
                );
            }
            assert_eq!(local_folder("C:\\Users\\..\\Windows"), None);
            assert_eq!(local_folder("//server/share/ext"), None);
        } else {
            assert_eq!(
                local_folder("/home/me/dev/ext"),
                Some(PathBuf::from("/home/me/dev/ext"))
            );
            assert_eq!(local_folder("/home/me/../root"), None);
            assert_eq!(local_folder("/home/me/dev\next"), None);
        }
    }

    /// The way to an unpacked extension's folder is looked at link by link
    /// before anything is read: a link that leads off this computer - here,
    /// anywhere under `away` - is not followed, at the folder or above it,
    /// directly or by way of another link.
    #[cfg(unix)]
    #[test]
    fn a_folder_is_read_only_if_no_link_on_the_way_leads_off_this_computer() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let (here, away) = (base.join("here"), base.join("away"));
        fs::create_dir_all(here.join("dev/ext")).unwrap();
        fs::create_dir_all(away.join("share/ext")).unwrap();
        let asked = std::cell::RefCell::new(Vec::new());
        let local = |path: &Path| {
            asked.borrow_mut().push(path.to_path_buf());
            !path.starts_with(&away)
        };
        let stays = |path: &Path| stays_local(path, &local);
        assert_eq!(stays(&here.join("dev/ext/manifest.json")), Ok(()));
        // A folder that is not there: nothing is connected to for it.
        assert_eq!(stays(&here.join("gone/ext")), Ok(()));
        // Links to another folder here, by an absolute or a relative target.
        symlink(here.join("dev"), here.join("absolute")).unwrap();
        symlink("dev", here.join("relative")).unwrap();
        symlink("../here/./dev", here.join("roundabout")).unwrap();
        for through in ["absolute", "relative", "roundabout"] {
            assert_eq!(
                stays(&here.join(through).join("ext/manifest.json")),
                Ok(()),
                "{through}"
            );
        }
        // Links that lead away.
        symlink(away.join("share"), here.join("mapped")).unwrap();
        symlink("mapped", here.join("again")).unwrap();
        symlink(away.join("share/ext"), here.join("dev/linked")).unwrap();
        fs::create_dir_all(here.join("own")).unwrap();
        symlink(
            away.join("share/ext/manifest.json"),
            here.join("own/manifest.json"),
        )
        .unwrap();
        for refused in [
            "mapped/ext/manifest.json",
            "again/ext/manifest.json",
            "dev/linked/manifest.json",
            "dev/linked",
            "own/manifest.json",
        ] {
            asked.borrow_mut().clear();
            assert_eq!(
                stays(&here.join(refused)),
                Err(NotRead::Elsewhere),
                "{refused}"
            );
            // What it leads to was asked about - and given up on - before
            // anything of it was opened.
            let last = asked.borrow().last().cloned().unwrap();
            assert!(last.starts_with(&away), "{refused}: {last:?}");
        }
        // Links that go round in a circle are given up on.
        symlink(here.join("loop-b"), here.join("loop-a")).unwrap();
        symlink(here.join("loop-a"), here.join("loop-b")).unwrap();
        assert_eq!(stays(&here.join("loop-a/ext")), Err(NotRead::Unknown));
        // Where it starts counts too (on Windows: a drive mapped to a
        // network folder).
        assert_eq!(stays(&away.join("share/ext")), Err(NotRead::Elsewhere));
        assert_eq!(stays(Path::new("relative/ext")), Err(NotRead::Elsewhere));
        // Steps are read as Windows reads a link's target.
        assert_eq!(plain(Path::new("/a/./b/../c")), PathBuf::from("/a/c"));
        assert_eq!(plain(Path::new("/../a")), PathBuf::from("/a"));
    }

    #[cfg(windows)]
    #[test]
    fn on_windows_a_folder_on_a_share_or_behind_a_link_to_one_is_not_read() {
        let dir = tempfile::tempdir().unwrap();
        // On a drive of this computer.
        assert_eq!(
            stays_on_this_computer(&dir.path().join("ext").join("manifest.json")),
            Ok(())
        );
        assert!(drive_is_local(Path::new("C:\\")));
        // Shares and devices are not drives.
        for path in [
            "\\\\server\\share\\ext",
            "\\\\?\\UNC\\server\\share\\ext",
            "\\\\.\\pipe\\ext",
            "\\\\?\\Volume{00000000-0000-0000-0000-000000000000}\\ext",
        ] {
            assert_eq!(
                stays_on_this_computer(Path::new(path)),
                Err(NotRead::Elsewhere),
                "{path}"
            );
        }
        // A link to a share, at the folder or above it: its target is read,
        // not followed. Making one takes a right (developer mode, or an
        // administrator); without it, there is no link to look at.
        let link = dir.path().join("linked");
        match std::os::windows::fs::symlink_dir("\\\\server.invalid\\share\\ext", &link) {
            Ok(()) => {
                for path in [link.clone(), link.join("manifest.json")] {
                    assert_eq!(
                        stays_on_this_computer(&path),
                        Err(NotRead::Elsewhere),
                        "{path:?}"
                    );
                }
            }
            Err(err) => eprintln!("no symbolic link could be made ({err})"),
        }
    }

    #[test]
    fn names_of_the_browsers_own_folders() {
        for plain in ["1.2.3_0", "2024.11.3.1_0", "messages.json", "en_US", "a-b"] {
            assert!(is_plain_name(plain), "{plain}");
        }
        for odd in [
            "", ".", "..", ".hidden", "a b", "a:b", "C:", "a\\b", "a/b", "ü",
        ] {
            assert!(!is_plain_name(odd), "{odd}");
        }
    }

    #[test]
    fn unlinked_rejects_traversal_and_separator_components() {
        let dir = tempfile::tempdir().unwrap();
        assert!(unlinked(dir.path(), &["."]).is_none());
        assert!(unlinked(dir.path(), &[".."]).is_none());
        assert!(unlinked(dir.path(), &["a/b"]).is_none());
        assert!(unlinked(dir.path(), &["a\\b"]).is_none());
        assert!(unlinked(dir.path(), &["a\0b"]).is_none());
        assert!(unlinked(dir.path(), &[""]).is_none());
    }
}
