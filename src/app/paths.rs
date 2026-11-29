//! Where Velocity keeps its data.
//!
//! ```text
//! <root>/                       %LOCALAPPDATA%\Velocity Browser
//!   global.db                   profile registry, launch metrics
//!   logs/velocity.log
//!   profiles/<profile-id>/
//!     velocity.db               history, bookmarks, settings, proxies, ...
//!     instance.lock             held by the running instance of the profile
//!     instance.json             how to reach that instance
//!     webview/<context>/        WebView2 user data folder per network context
//!     filters/                  downloaded filter lists
//! ```
//!
//! Each profile owns its directory outright, which is what makes profiles
//! genuinely isolated: separate database, separate WebView2 user data
//! (cookies, cache, storage), separate proxy configuration.

use std::path::{Path, PathBuf};

/// Environment variable overriding the data root (portable installs, tests).
pub const DATA_DIR_ENV: &str = "VELOCITY_DATA_DIR";

#[derive(Clone, Debug)]
pub struct AppPaths {
    root: PathBuf,
}

impl AppPaths {
    /// Resolves the data root: explicit override, then `VELOCITY_DATA_DIR`,
    /// then the platform default.
    pub fn resolve(override_dir: Option<&Path>) -> std::io::Result<AppPaths> {
        let root = match override_dir {
            Some(dir) => dir.to_path_buf(),
            None => match std::env::var_os(DATA_DIR_ENV) {
                Some(dir) if !dir.is_empty() => PathBuf::from(dir),
                _ => default_root().ok_or_else(|| {
                    std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "could not determine the user data directory",
                    )
                })?,
            },
        };
        let root = if root.is_absolute() {
            root
        } else {
            std::env::current_dir()?.join(root)
        };
        Ok(AppPaths { root })
    }

    pub fn at(root: impl Into<PathBuf>) -> AppPaths {
        AppPaths { root: root.into() }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn global_db(&self) -> PathBuf {
        self.root.join("global.db")
    }

    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    pub fn profiles_dir(&self) -> PathBuf {
        self.root.join("profiles")
    }

    /// Paths of a profile. `None` if the id is not a valid profile id, which
    /// keeps arbitrary strings from ever becoming path components.
    pub fn profile(&self, id: &str) -> Option<ProfilePaths> {
        is_valid_profile_id(id).then(|| ProfilePaths {
            dir: self.profiles_dir().join(id),
        })
    }
}

/// Profile ids are short lowercase slugs: safe as a directory name on every
/// file system and never interpretable as a path.
pub fn is_valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 40
        && id
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
}

#[derive(Clone, Debug)]
pub struct ProfilePaths {
    dir: PathBuf,
}

impl ProfilePaths {
    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn db(&self) -> PathBuf {
        self.dir.join("velocity.db")
    }

    pub fn lock_file(&self) -> PathBuf {
        self.dir.join("instance.lock")
    }

    pub fn instance_file(&self) -> PathBuf {
        self.dir.join("instance.json")
    }

    pub fn filters_dir(&self) -> PathBuf {
        self.dir.join("filters")
    }

    /// WebView2 user data folder for a network context (`default`,
    /// `proxy:<id>`, ...). Contexts with different proxy settings need
    /// separate folders because WebView2 ties browser arguments to the folder.
    pub fn webview_dir(&self, context: &str) -> PathBuf {
        let safe: String = context
            .chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' {
                    c.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .take(48)
            .collect();
        let safe = if safe.is_empty() {
            "default".to_string()
        } else {
            safe
        };
        self.webview_root().join(safe)
    }

    /// Parent of this profile's WebView2 user data folders.
    pub fn webview_root(&self) -> PathBuf {
        self.dir.join("webview")
    }

    /// The separate stores of proxy-bound tabs that exist on disk: the proxy
    /// id and the folder (the folder of context `proxy:<id>`).
    pub fn proxy_stores(&self) -> Vec<(i64, PathBuf)> {
        let Ok(entries) = std::fs::read_dir(self.webview_root()) else {
            return Vec::new();
        };
        let mut stores: Vec<(i64, PathBuf)> = entries
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let id = name.strip_prefix("proxy-")?.parse::<i64>().ok()?;
                let is_dir = entry.file_type().ok()?.is_dir();
                (is_dir && id > 0).then(|| (id, entry.path()))
            })
            .collect();
        stores.sort();
        stores
    }
}

#[cfg(windows)]
fn default_root() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|base| PathBuf::from(base).join(crate::PRODUCT_NAME))
}

#[cfg(not(windows))]
fn default_root() -> Option<PathBuf> {
    if let Some(base) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(base).join("velocity-browser"));
    }
    std::env::var_os("HOME")
        .filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join(".local/share/velocity-browser"))
}

/// The user's Downloads folder (best effort).
pub fn default_download_dir() -> Option<PathBuf> {
    #[cfg(windows)]
    let home = std::env::var_os("USERPROFILE");
    #[cfg(not(windows))]
    let home = std::env::var_os("HOME");
    home.filter(|v| !v.is_empty())
        .map(|home| PathBuf::from(home).join("Downloads"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_id_validation() {
        for ok in ["default", "work", "p-2", "a1b2c3", "x"] {
            assert!(is_valid_profile_id(ok), "{ok}");
        }
        for bad in [
            "",
            "..",
            ".",
            "a/b",
            "a\\b",
            "Work",
            "with space",
            "-lead",
            "trail-",
            "nul.txt",
            "a:b",
            "ünï",
            &"x".repeat(41),
        ] {
            assert!(!is_valid_profile_id(bad), "{bad}");
        }
    }

    #[test]
    fn proxy_stores_are_found_by_folder_name() {
        let root = std::env::temp_dir().join(format!(
            "velocity-paths-test-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        let _ = std::fs::remove_dir_all(&root);
        let paths = AppPaths::at(&root);
        let profile = paths.profile("default").unwrap();
        assert!(profile.proxy_stores().is_empty(), "no folder yet");
        for context in ["default", "proxy:7", "proxy:12"] {
            std::fs::create_dir_all(profile.webview_dir(context)).unwrap();
        }
        // Things that only look similar are not stores.
        std::fs::create_dir_all(profile.webview_root().join("proxy-x")).unwrap();
        std::fs::create_dir_all(profile.webview_root().join("proxy-0")).unwrap();
        std::fs::write(profile.webview_root().join("proxy-9"), b"a file").unwrap();
        let stores = profile.proxy_stores();
        assert_eq!(
            stores,
            vec![
                (7, profile.webview_dir("proxy:7")),
                (12, profile.webview_dir("proxy:12")),
            ]
        );
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn layout() {
        let paths = AppPaths::at("/data");
        assert_eq!(paths.global_db(), PathBuf::from("/data/global.db"));
        let profile = paths.profile("work").unwrap();
        assert_eq!(
            profile.db(),
            PathBuf::from("/data/profiles/work/velocity.db")
        );
        assert_eq!(
            profile.webview_dir("default"),
            PathBuf::from("/data/profiles/work/webview/default")
        );
        assert_eq!(
            profile.webview_dir("proxy:12"),
            PathBuf::from("/data/profiles/work/webview/proxy-12")
        );
        assert!(paths.profile("../escape").is_none());
    }

    #[test]
    fn webview_dir_is_always_one_component() {
        let profile = AppPaths::at("/data").profile("p").unwrap();
        for context in ["../../x", "a/b\\c", "..", "", "C:\\Windows", "con text"] {
            let dir = profile.webview_dir(context);
            assert_eq!(
                dir.parent().unwrap(),
                Path::new("/data/profiles/p/webview"),
                "{context}"
            );
            let name = dir.file_name().unwrap().to_string_lossy().into_owned();
            assert!(!name.contains('.') && !name.is_empty());
        }
    }

    #[test]
    fn explicit_override_wins() {
        // An absolute path is used as given. (`/custom/root` would not do
        // here: on Windows it is relative to the current drive.)
        let absolute = std::env::temp_dir().join("velocity-custom-root");
        assert!(absolute.is_absolute());
        let paths = AppPaths::resolve(Some(&absolute)).unwrap();
        assert_eq!(paths.root(), absolute.as_path());
        // Anything else is anchored to the working directory, so the data
        // root never silently moves when the process changes directory.
        let relative = AppPaths::resolve(Some(Path::new("relative-dir"))).unwrap();
        assert!(relative.root().is_absolute());
        assert!(relative.root().ends_with("relative-dir"));
    }
}
