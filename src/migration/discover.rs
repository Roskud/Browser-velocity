//! Finding the profiles of other browsers on this computer.
//!
//! Every browser keeps its profiles at a fixed place under the user's
//! application-data directories. This module looks at those places and
//! nowhere else, reads the two small files that name the profiles
//! (`Local State` of the Chromium family, `profiles.ini` of Firefox), and
//! checks which of the files an import reads are there. It opens no
//! bookmark and no history, no record of extensions, and nothing that holds
//! passwords or cookies.

use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
};

use serde_json::Value;

use super::{
    chromium::ACCOUNT_FILE,
    clean_label,
    extensions::{stays_on_this_computer, unlinked, PREFERENCE_FILES},
    files, Family, Source,
};

/// Most profiles listed for one browser.
const MAX_PROFILES_PER_BROWSER: usize = 32;
/// Most entries of a directory looked at.
const MAX_DIR_ENTRIES: usize = 512;
/// The largest `Local State` read (it also holds things that have nothing
/// to do with profiles, and grows).
const MAX_LOCAL_STATE_BYTES: u64 = 32 * 1024 * 1024;
/// The largest `profiles.ini` read.
const MAX_PROFILES_INI_BYTES: u64 = 1024 * 1024;

/// The directories other browsers keep their data under. Each is optional:
/// a platform has some of them and not the others.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Roots {
    /// Windows: `%LOCALAPPDATA%`.
    pub local: Option<PathBuf>,
    /// Windows: `%APPDATA%`.
    pub roaming: Option<PathBuf>,
    /// Linux: `$XDG_CONFIG_HOME` or `~/.config`.
    pub config: Option<PathBuf>,
    /// Linux: the home directory.
    pub home: Option<PathBuf>,
}

impl Roots {
    /// The directories of the user this process runs as.
    pub fn of_this_user() -> Roots {
        let var = |name: &str| {
            std::env::var_os(name)
                .filter(|value| !value.is_empty())
                .map(PathBuf::from)
                .filter(|path| path.is_absolute())
        };
        if cfg!(windows) {
            Roots {
                local: var("LOCALAPPDATA"),
                roaming: var("APPDATA"),
                ..Roots::default()
            }
        } else {
            let home = var("HOME");
            Roots {
                config: var("XDG_CONFIG_HOME").or_else(|| home.as_ref().map(|h| h.join(".config"))),
                home,
                ..Roots::default()
            }
        }
    }

    fn get(&self, base: Base) -> Option<&Path> {
        match base {
            Base::Local => self.local.as_deref(),
            Base::Roaming => self.roaming.as_deref(),
            Base::Config => self.config.as_deref(),
            Base::Home => self.home.as_deref(),
        }
    }
}

#[derive(Clone, Copy)]
enum Base {
    Local,
    Roaming,
    Config,
    Home,
}

struct Known {
    browser: &'static str,
    short: &'static str,
    family: Family,
    /// Where its data is, under one of the roots.
    places: &'static [(Base, &'static [&'static str])],
}

use Base::{Config, Home, Local, Roaming};

/// The browsers that are looked for, in the order they are listed.
const KNOWN: &[Known] = &[
    Known {
        browser: "Google Chrome",
        short: "Chrome",
        family: Family::Chromium,
        places: &[
            (Local, &["Google", "Chrome", "User Data"]),
            (Config, &["google-chrome"]),
        ],
    },
    Known {
        browser: "Microsoft Edge",
        short: "Edge",
        family: Family::Chromium,
        places: &[
            (Local, &["Microsoft", "Edge", "User Data"]),
            (Config, &["microsoft-edge"]),
        ],
    },
    Known {
        browser: "Microsoft Edge Beta",
        short: "Edge Beta",
        family: Family::Chromium,
        places: &[
            (Local, &["Microsoft", "Edge Beta", "User Data"]),
            (Config, &["microsoft-edge-beta"]),
        ],
    },
    Known {
        browser: "Microsoft Edge Dev",
        short: "Edge Dev",
        family: Family::Chromium,
        places: &[
            (Local, &["Microsoft", "Edge Dev", "User Data"]),
            (Config, &["microsoft-edge-dev"]),
        ],
    },
    Known {
        browser: "Microsoft Edge Canary",
        short: "Edge Canary",
        family: Family::Chromium,
        places: &[(Local, &["Microsoft", "Edge SxS", "User Data"])],
    },
    Known {
        browser: "Google Chrome Beta",
        short: "Chrome Beta",
        family: Family::Chromium,
        places: &[
            (Local, &["Google", "Chrome Beta", "User Data"]),
            (Config, &["google-chrome-beta"]),
        ],
    },
    Known {
        browser: "Google Chrome Dev",
        short: "Chrome Dev",
        family: Family::Chromium,
        places: &[
            (Local, &["Google", "Chrome Dev", "User Data"]),
            (Config, &["google-chrome-unstable"]),
        ],
    },
    Known {
        browser: "Google Chrome Canary",
        short: "Chrome Canary",
        family: Family::Chromium,
        places: &[(Local, &["Google", "Chrome SxS", "User Data"])],
    },
    Known {
        browser: "Yandex Browser",
        short: "Yandex",
        family: Family::Chromium,
        places: &[
            (Local, &["Yandex", "YandexBrowser", "User Data"]),
            (Config, &["yandex-browser"]),
        ],
    },
    Known {
        browser: "Opera",
        short: "Opera",
        family: Family::Chromium,
        places: &[
            (Roaming, &["Opera Software", "Opera Stable"]),
            (Config, &["opera"]),
        ],
    },
    Known {
        browser: "Opera GX",
        short: "Opera GX",
        family: Family::Chromium,
        places: &[(Roaming, &["Opera Software", "Opera GX Stable"])],
    },
    Known {
        browser: "Brave",
        short: "Brave",
        family: Family::Chromium,
        places: &[
            (Local, &["BraveSoftware", "Brave-Browser", "User Data"]),
            (Config, &["BraveSoftware", "Brave-Browser"]),
        ],
    },
    Known {
        browser: "Brave Beta",
        short: "Brave Beta",
        family: Family::Chromium,
        places: &[
            (Local, &["BraveSoftware", "Brave-Browser-Beta", "User Data"]),
            (Config, &["BraveSoftware", "Brave-Browser-Beta"]),
        ],
    },
    Known {
        browser: "Brave Nightly",
        short: "Brave Nightly",
        family: Family::Chromium,
        places: &[
            (
                Local,
                &["BraveSoftware", "Brave-Browser-Nightly", "User Data"],
            ),
            (Config, &["BraveSoftware", "Brave-Browser-Nightly"]),
        ],
    },
    Known {
        browser: "Vivaldi",
        short: "Vivaldi",
        family: Family::Chromium,
        places: &[(Local, &["Vivaldi", "User Data"]), (Config, &["vivaldi"])],
    },
    Known {
        browser: "Chromium",
        short: "Chromium",
        family: Family::Chromium,
        places: &[
            (Local, &["Chromium", "User Data"]),
            (Config, &["chromium"]),
            (Home, &["snap", "chromium", "common", "chromium"]),
        ],
    },
    Known {
        browser: "Mozilla Firefox",
        short: "Firefox",
        family: Family::Firefox,
        places: &[
            (Roaming, &["Mozilla", "Firefox"]),
            (Home, &[".mozilla", "firefox"]),
            (Config, &["mozilla", "firefox"]),
            (Home, &["snap", "firefox", "common", ".mozilla", "firefox"]),
            (
                Home,
                &[".var", "app", "org.mozilla.firefox", ".mozilla", "firefox"],
            ),
        ],
    },
];

/// The profiles of other browsers found under `roots` that have bookmarks
/// or history an import could read.
pub fn discover(roots: &Roots) -> Vec<Source> {
    let mut found = Vec::new();
    for known in KNOWN {
        let mut profiles: Vec<Source> = Vec::new();
        for (base, parts) in known.places {
            let Some(root) = roots.get(*base) else {
                continue;
            };
            // `parts` are this module's own fixed names, but a browser
            // need never have been installed for a local attacker to have
            // already planted a link or a junction under one of them
            // (`%LOCALAPPDATA%\Google`, say) ahead of a real install -
            // nothing below is read unless every step from `root` to the
            // profiles' own directory is a real directory, not a link to
            // one (not even to another real directory of this computer:
            // unlike a Firefox profile a user moved on purpose, nothing
            // about one of these fixed, well-known names is ever supposed
            // to be a link in a real install).
            let Some(dir) = unlinked(root, parts) else {
                continue;
            };
            if !dir.is_dir() {
                continue;
            }
            let here = match known.family {
                Family::Chromium => chromium_profiles(known, &dir),
                Family::Firefox => firefox_profiles(known, &dir),
            };
            for source in here {
                if !profiles.iter().any(|listed| listed.dir == source.dir) {
                    profiles.push(source);
                }
            }
        }
        profiles.truncate(MAX_PROFILES_PER_BROWSER);
        let sole = profiles.len() == 1;
        for profile in &mut profiles {
            profile.sole = sole;
        }
        found.append(&mut profiles);
    }
    found
}

/// The sub-directories of `dir`, by name - never one reached only through
/// a link or a junction, which a symlink-following `Path::is_dir` would
/// otherwise happily follow (the entry itself is checked with
/// [`fs::symlink_metadata`], which reports what it is, not what it leads
/// to). A directory that cannot be listed has none.
fn sub_directories(dir: &Path) -> Vec<(String, PathBuf)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut found: Vec<(String, PathBuf)> = entries
        .take(MAX_DIR_ENTRIES)
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let path = entry.path();
            let name = entry.file_name().to_str()?.to_string();
            let real_dir = fs::symlink_metadata(&path).is_ok_and(|meta| meta.is_dir());
            real_dir.then_some((name, path))
        })
        .collect();
    found.sort();
    found
}

/// Whether a fixed, well-known leaf name (`Bookmarks`, `History`,
/// `Cookies`, `places.sqlite`, ...) names a real file - never one reached
/// only through a link or a junction, which a symlink-following
/// `Path::is_file` would otherwise happily follow: on Windows, resolving a
/// link to a UNC path makes the OS connect there by itself, with the
/// user's own credentials, merely to answer "is it there" for the profile
/// picker, before any import was ever asked for.
fn real_file(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_file())
}

/// Whether `path` is a directory of its own - not a link or a junction to
/// one, which the directory's contents would be read through.
fn real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
}

/// The profiles in a user-data directory of the Chromium family.
fn chromium_profiles(known: &Known, user_data: &Path) -> Vec<Source> {
    let state = LocalState::read(user_data);
    let names = &state.names;
    let mut profiles = Vec::new();
    let mut add = |dir: &Path, name: &str| {
        let bookmarks = dir.join("Bookmarks");
        let has_bookmarks = real_file(&bookmarks) || real_file(&dir.join(ACCOUNT_FILE));
        let history = dir.join("History");
        let has_history = real_file(&history);
        if !has_bookmarks && !has_history {
            return;
        }
        // Newer versions keep an encrypted copy of the bookmarks beside the
        // readable file. Should a browser keep only that one, the user is
        // told why its bookmarks are not offered.
        let bookmarks_encrypted = !has_bookmarks && has_encrypted_bookmarks(dir);
        // Newer versions keep the cookies under "Network", which must be a
        // directory of its own for the file to be looked for in it.
        let mut candidates = Vec::new();
        if real_dir(&dir.join("Network")) {
            candidates.push(dir.join("Network").join("Cookies"));
        }
        candidates.push(dir.join("Cookies"));
        let cookies = candidates.into_iter().find(|file| real_file(file));
        let local_state = Some(user_data.join("Local State")).filter(|file| real_file(file));
        // Where the profile records its extensions (only looked at when the
        // user picks the profile).
        let preferences = PREFERENCE_FILES
            .iter()
            .map(|file| dir.join(file))
            .filter(|file| real_file(file))
            .collect();
        let shown = names.get(name).cloned().unwrap_or_default();
        // When the profile was last used: as the browser says, else when its
        // history was last written.
        let last_used = state
            .active
            .get(name)
            .copied()
            .or_else(|| modified_secs(&history))
            .unwrap_or(0.0);
        profiles.push(Source {
            family: known.family,
            browser: known.browser,
            short: known.short,
            profile: if shown.is_empty() {
                clean_label(name)
            } else {
                shown
            },
            sole: false,
            dir: dir.to_path_buf(),
            bookmarks: has_bookmarks.then_some(bookmarks),
            bookmarks_encrypted,
            history: has_history.then_some(history),
            cookies,
            cookies_app_bound: state.app_bound,
            local_state,
            preferences,
            session: chromium_session(dir),
            last_used,
        });
    };
    // A browser that keeps a single profile right in this directory.
    add(user_data, "Default");
    let mut directories = sub_directories(user_data);
    // The first profile first, then the others in the order of their
    // numbers ("Profile 2" before "Profile 10").
    directories.sort_by_key(|(name, _)| (name != "Default", name.len(), name.clone()));
    for (name, dir) in &directories {
        // Not profiles of the user's, whatever files they have.
        if matches!(name.as_str(), "System Profile" | "Guest Profile") {
            continue;
        }
        add(dir, name);
    }
    profiles
}

/// Does the profile directory hold bookmarks in the encrypted form
/// (`EncryptedBookmarks...`)?
fn has_encrypted_bookmarks(profile: &Path) -> bool {
    let Ok(entries) = fs::read_dir(profile) else {
        return false;
    };
    entries
        .take(4 * MAX_DIR_ENTRIES)
        .filter_map(Result::ok)
        .any(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| name.starts_with("EncryptedBookmarks"))
        })
}

/// What a browser of the Chromium family says about its profiles in its
/// `Local State`.
#[derive(Default)]
struct LocalState {
    /// The names it shows for its profiles, by directory name.
    names: HashMap<String, String>,
    /// When each profile was last used, in seconds since 1970.
    active: HashMap<String, f64>,
    /// It encrypts cookies with a key only it can use (app-bound encryption,
    /// Chrome and Edge from version 127): they cannot be imported.
    app_bound: bool,
}

impl LocalState {
    fn read(user_data: &Path) -> LocalState {
        let mut found = LocalState::default();
        let Ok(bytes) = files::read_limited(&user_data.join("Local State"), MAX_LOCAL_STATE_BYTES)
        else {
            return found;
        };
        let Ok(state) = serde_json::from_slice::<Value>(&bytes) else {
            return found;
        };
        found.app_bound =
            super::cookies::inspect_local_state(&bytes).is_some_and(|keys| keys.has_app_bound_key);
        let Some(cache) = state
            .get("profile")
            .and_then(|profile| profile.get("info_cache"))
            .and_then(Value::as_object)
        else {
            return found;
        };
        for (directory, info) in cache.iter().take(MAX_DIR_ENTRIES) {
            if let Some(name) = info.get("name").and_then(Value::as_str) {
                let name = clean_label(name);
                if !name.is_empty() {
                    found.names.insert(directory.clone(), name);
                }
            }
            if let Some(active) = info
                .get("active_time")
                .and_then(Value::as_f64)
                .filter(|time| time.is_finite() && *time > 0.0)
            {
                found.active.insert(directory.clone(), active);
            }
        }
        found
    }
}

/// When a file was last written, in seconds since 1970 - `None` for a path
/// that is itself a link, same as [`real_file`] and for the same reason.
fn modified_secs(file: &Path) -> Option<f64> {
    let metadata = fs::symlink_metadata(file).ok()?;
    if !metadata.is_file() {
        return None;
    }
    let modified = metadata.modified().ok()?;
    Some(
        modified
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64(),
    )
}

/// Resolves a Firefox `profiles.ini` entry relative to `base`, rejecting
/// parent traversal (`..`) and drive-rooted components (e.g. `C:\...`) when
/// `IsRelative=1`.
fn resolve_firefox_profile_dir(base: &Path, path: &str, relative: bool) -> Option<PathBuf> {
    if path.is_empty() || path.chars().any(char::is_control) {
        return None;
    }
    if !relative {
        return Some(PathBuf::from(path));
    }
    let parts: Vec<&str> = path
        .split(['/', '\\'])
        .filter(|part| !part.is_empty())
        .collect();
    if parts.is_empty() || parts.iter().any(|part| *part == ".." || part.contains(':')) {
        return None;
    }
    let joined = parts
        .into_iter()
        .fold(base.to_path_buf(), |dir, part| dir.join(part));
    joined.starts_with(base).then_some(joined)
}

/// The profiles of a Firefox data directory (the one with `profiles.ini`).
fn firefox_profiles(known: &Known, base: &Path) -> Vec<Source> {
    let mut profiles: Vec<Source> = Vec::new();
    let mut add = |dir: PathBuf, name: Option<String>| {
        let places = dir.join("places.sqlite");
        if !real_file(&places) || profiles.iter().any(|listed| listed.dir == dir) {
            return;
        }
        let name = name.filter(|name| !name.is_empty()).unwrap_or_else(|| {
            // "abcd1234.default-release": the part after the random one.
            let directory = dir
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            let readable = directory
                .split_once('.')
                .map_or(directory, |(_, rest)| rest);
            clean_label(readable)
        });
        let cookies = Some(dir.join("cookies.sqlite")).filter(|file| real_file(file));
        // Where Firefox keeps the tabs of its last session. The directory
        // on the way must be a real one too: a link in it would be followed
        // on the way to the file, whatever the file's own name.
        let backups = dir.join("sessionstore-backups");
        let session = real_dir(&backups)
            .then(|| backups.join("recovery.jsonlz4"))
            .filter(|file| real_file(file));
        profiles.push(Source {
            family: known.family,
            browser: known.browser,
            short: known.short,
            profile: name,
            sole: false,
            last_used: modified_secs(&places).unwrap_or(0.0),
            dir,
            cookies,
            cookies_app_bound: false,
            local_state: None,
            // Firefox's extensions are of another kind and are not taken
            // over.
            preferences: Vec::new(),
            session,
            bookmarks: Some(places.clone()),
            bookmarks_encrypted: false,
            history: Some(places),
        });
    };
    // The profiles the browser knows about, in its order - profiles.ini is
    // not signed or otherwise protected, so its Path= is treated as fully
    // untrusted: never let it walk out of `base` (a relative "..") or name
    // a drive that is not of this computer (an absolute path that turns
    // out to be a UNC share), the same way an unpacked extension's own
    // files are confined.
    for listed in read_profiles_ini(base) {
        let Some(dir) = resolve_firefox_profile_dir(base, &listed.path, listed.relative) else {
            continue;
        };
        if dir.is_absolute() && stays_on_this_computer(&dir).is_ok() {
            add(dir, Some(clean_label(&listed.name)));
        }
    }
    // ...and those that lie where profiles usually do, should the list be
    // missing or out of date.
    let profiles_dir = base.join("Profiles");
    for parent in [profiles_dir.clone(), base.to_path_buf()] {
        // The listing of a link would be read through it: only a directory
        // of its own is listed.
        if parent != profiles_dir || real_dir(&parent) {
            for (_, dir) in sub_directories(&parent) {
                add(dir, None);
            }
        }
    }
    profiles
}

struct ListedProfile {
    name: String,
    path: String,
    relative: bool,
}

/// The `[Profile...]` sections of `profiles.ini`.
fn read_profiles_ini(base: &Path) -> Vec<ListedProfile> {
    let Ok(bytes) = files::read_limited(&base.join("profiles.ini"), MAX_PROFILES_INI_BYTES) else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(&bytes);
    let mut listed = Vec::new();
    let mut current: Option<ListedProfile> = None;
    let finish = |profile: Option<ListedProfile>, listed: &mut Vec<ListedProfile>| {
        if let Some(profile) = profile.filter(|profile| !profile.path.is_empty()) {
            if listed.len() < MAX_PROFILES_PER_BROWSER {
                listed.push(profile);
            }
        }
    };
    for line in text.lines() {
        let line = line.trim();
        if let Some(section) = line.strip_prefix('[') {
            finish(current.take(), &mut listed);
            if section.to_ascii_lowercase().starts_with("profile") {
                current = Some(ListedProfile {
                    name: String::new(),
                    path: String::new(),
                    // What the browser assumes when the key is missing.
                    relative: true,
                });
            }
            continue;
        }
        let (Some(profile), Some((key, value))) = (current.as_mut(), line.split_once('=')) else {
            continue;
        };
        let value = value.trim();
        match key.trim().to_ascii_lowercase().as_str() {
            "name" => profile.name = value.to_string(),
            "path" => profile.path = value.to_string(),
            "isrelative" => profile.relative = value != "0",
            _ => {}
        }
    }
    finish(current.take(), &mut listed);
    listed
}

/// The newest `Sessions/Session_*` file inside a Chromium profile directory.
fn chromium_session(dir: &Path) -> Option<PathBuf> {
    let sessions = dir.join("Sessions");
    if !real_dir(&sessions) {
        return None;
    }
    let entries = fs::read_dir(&sessions).ok()?;
    let mut best: Option<(Option<std::time::SystemTime>, String, PathBuf)> = None;
    for entry in entries.take(4 * MAX_DIR_ENTRIES).flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name.starts_with("Session_") {
            continue;
        }
        let path = entry.path();
        let Ok(meta) = fs::symlink_metadata(&path) else {
            continue;
        };
        if !meta.file_type().is_file() || stays_on_this_computer(&path).is_err() {
            continue;
        }
        let modified = meta.modified().ok();
        let replace = match &best {
            None => true,
            Some((best_mod, best_name, _)) => (modified, &name) > (*best_mod, best_name),
        };
        if replace {
            best = Some((modified, name, path));
        }
    }
    best.map(|(_, _, path)| path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_profiles_ini_cannot_escape_base_via_drive_or_dotdot() {
        let base = if cfg!(windows) {
            Path::new(r"C:\Users\me\AppData\Roaming\Mozilla\Firefox")
        } else {
            Path::new("/home/me/.mozilla/firefox")
        };
        assert!(resolve_firefox_profile_dir(base, "../outside", true).is_none());
        assert!(resolve_firefox_profile_dir(base, "Profiles/../../outside", true).is_none());
        assert!(resolve_firefox_profile_dir(base, r"C:\Windows\Temp", true).is_none());
        assert!(resolve_firefox_profile_dir(base, "D:other", true).is_none());
        assert!(resolve_firefox_profile_dir(base, "", true).is_none());
        assert!(resolve_firefox_profile_dir(base, "Profiles/bad\0dir", true).is_none());
        assert!(resolve_firefox_profile_dir(base, "C:\\Bad\0Profile", false).is_none());
        assert!(resolve_firefox_profile_dir(base, "C:\\Bad\nProfile", false).is_none());
        assert!(resolve_firefox_profile_dir(base, "", false).is_none());

        let ok = resolve_firefox_profile_dir(base, "Profiles/abc.default-release", true).unwrap();
        assert!(ok.starts_with(base));
        assert!(ok.ends_with("abc.default-release"));

        let abs = resolve_firefox_profile_dir(base, r"C:\Custom\Profile", false).unwrap();
        assert_eq!(abs, PathBuf::from(r"C:\Custom\Profile"));
    }
}
