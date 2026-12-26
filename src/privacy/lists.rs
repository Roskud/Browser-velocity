//! Filter lists the browser subscribes to: which there are, where they are
//! kept, when they are fetched again, and how the filter is made of them.
//!
//! A list is fetched by the browser itself (through the route its settings
//! give the list's host, as updates are), checked to be a list and not a
//! page of an error, and kept in the profile, `filter-lists/<id>.txt`. The
//! filter is the built-in rules, the lists switched on and the user's own
//! rules, compiled off the window's thread and put in place as a whole.

use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

use serde::{Deserialize, Serialize};

use super::filter::{FilterSet, ListStats, MAX_LIST_BYTES};

/// A list the browser offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct ListInfo {
    pub id: &'static str,
    /// Its own name, as its authors give it.
    pub name: &'static str,
    pub url: &'static str,
    /// Switched on in a new profile.
    pub default_on: bool,
}

/// The lists, in the order they are offered.
pub const CATALOG: &[ListInfo] = &[
    ListInfo {
        id: "easylist",
        name: "EasyList",
        url: "https://easylist.to/easylist/easylist.txt",
        default_on: true,
    },
    ListInfo {
        id: "ruadlist",
        name: "RuAdList",
        url: "https://easylist-downloads.adblockplus.org/advblock.txt",
        default_on: true,
    },
    ListInfo {
        id: "adguardru",
        name: "AdGuard Russian",
        url: "https://filters.adtidy.org/extension/ublock/filters/1.txt",
        default_on: true,
    },
    ListInfo {
        id: "ublock",
        name: "uBlock Filters",
        url: "https://ublockorigin.github.io/uAssets/filters/filters.txt",
        default_on: true,
    },
    ListInfo {
        id: "ublockquick",
        name: "uBlock Quick Fixes",
        url: "https://ublockorigin.github.io/uAssets/filters/quick-fixes.txt",
        default_on: true,
    },
    ListInfo {
        id: "easyprivacy",
        name: "EasyPrivacy",
        url: "https://easylist.to/easylist/easyprivacy.txt",
        default_on: false,
    },
    ListInfo {
        id: "cookies",
        name: "EasyList Cookie",
        url: "https://secure.fanboy.co.nz/fanboy-cookiemonster.txt",
        default_on: false,
    },
];

/// Database key (in `settings`) of which lists are on and what is known of
/// them.
pub const LISTS_KEY: &str = "privacy.lists";

/// A list is fetched again once it is this old.
pub const REFRESH_AFTER_MS: i64 = 4 * 24 * 60 * 60 * 1000;

pub fn info(id: &str) -> Option<&'static ListInfo> {
    CATALOG.iter().find(|list| list.id == id)
}

/// What is known of one list.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListMeta {
    /// When it was last fetched (ms since the epoch), 0 never.
    pub updated_ms: i64,
    /// How many of its rules the filter took.
    pub rules: usize,
    /// Why the last fetch failed, if it did.
    pub error: Option<String>,
}

/// Which lists are on, and what is known of each.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ListsState {
    pub enabled: Vec<String>,
    pub meta: BTreeMap<String, ListMeta>,
}

impl Default for ListsState {
    fn default() -> Self {
        ListsState {
            enabled: CATALOG
                .iter()
                .filter(|list| list.default_on)
                .map(|list| list.id.to_string())
                .collect(),
            meta: BTreeMap::new(),
        }
    }
}

impl ListsState {
    /// Reads the stored state; what is not a list of the catalog is left
    /// out.
    pub fn from_json(json: &str) -> ListsState {
        let mut state: ListsState = serde_json::from_str(json).unwrap_or_default();
        state.enabled.retain(|id| info(id).is_some());
        state
            .enabled
            .sort_by_key(|id| CATALOG.iter().position(|list| list.id == id));
        state.enabled.dedup();
        state.meta.retain(|id, _| info(id).is_some());
        state
    }

    pub fn to_json(&self) -> String {
        serde_json::to_string(self).unwrap_or_default()
    }

    pub fn is_on(&self, id: &str) -> bool {
        self.enabled.iter().any(|on| on == id)
    }

    /// Switches a list of the catalog on or off; false for another id.
    pub fn set(&mut self, id: &str, on: bool) -> bool {
        if info(id).is_none() {
            return false;
        }
        self.enabled.retain(|enabled| enabled != id);
        if on {
            self.enabled.push(id.to_string());
            // In the catalog's order, whatever order they were switched on in.
            self.enabled
                .sort_by_key(|id| CATALOG.iter().position(|list| list.id == id));
        }
        true
    }

    /// The lists that are on and due to be fetched (never, or long ago).
    pub fn stale(&self, now_ms: i64) -> Vec<String> {
        self.enabled
            .iter()
            .filter(|id| {
                self.meta
                    .get(*id)
                    .is_none_or(|meta| now_ms.saturating_sub(meta.updated_ms) >= REFRESH_AFTER_MS)
            })
            .cloned()
            .collect()
    }
}

/// Where the lists are kept.
pub fn dir(profile_dir: &Path) -> PathBuf {
    profile_dir.join("filter-lists")
}

fn file(dir: &Path, id: &str) -> PathBuf {
    dir.join(format!("{id}.txt"))
}

/// Is a fetched body a filter list, not a page of an error or a portal?
pub fn looks_like_list(text: &str) -> bool {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let head: String = text.chars().take(2048).collect();
    let lower = head.to_ascii_lowercase();
    if lower.contains("<html") || lower.contains("<!doctype") || lower.contains("<body") {
        return false;
    }
    let rules = text
        .lines()
        .take(5000)
        .filter(|line| line.starts_with("||") || line.contains("##") || line.starts_with("@@"))
        .count();
    head.starts_with("[Adblock") || head.starts_with("! ") || rules >= 20
}

/// Keeps a fetched list (whole, or not at all).
pub fn store(dir: &Path, id: &str, text: &str) -> std::io::Result<()> {
    use std::io::Write;
    std::fs::create_dir_all(dir)?;
    let path = file(dir, id);
    let temporary = path.with_extension("txt.part");
    let written = (|| -> std::io::Result<()> {
        let mut out = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .open(&temporary)?;
        out.write_all(text.as_bytes())?;
        out.flush()?;
        out.sync_all()?;
        drop(out);
        std::fs::rename(&temporary, &path)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&temporary);
    }
    written
}

/// The kept text of the lists given, those there are. Reads at most
/// `MAX_LIST_BYTES` per file without duplicating valid UTF-8 buffers.
pub fn read(dir: &Path, ids: &[String]) -> Vec<(String, String)> {
    use std::io::Read;
    ids.iter()
        .filter_map(|id| {
            let file = std::fs::File::open(file(dir, id)).ok()?;
            let cap = file.metadata().ok().map_or(0, |m| {
                usize::try_from(m.len().min(MAX_LIST_BYTES as u64)).unwrap_or(MAX_LIST_BYTES)
            });
            let mut bytes = Vec::with_capacity(cap);
            file.take(MAX_LIST_BYTES as u64)
                .read_to_end(&mut bytes)
                .ok()?;
            let text = String::from_utf8(bytes)
                .unwrap_or_else(|err| String::from_utf8_lossy(err.as_bytes()).into_owned());
            Some((id.clone(), text))
        })
        .collect()
}

/// The filter: built-in rules, then the lists, then the user's own rules.
/// Says how many rules each list gave, and what the user's rules were.
pub fn compile(
    lists: &[(String, String)],
    custom: &str,
) -> (FilterSet, Vec<(String, usize)>, ListStats) {
    let mut set = FilterSet::builtin();
    let mut counts = Vec::new();
    for (id, text) in lists {
        let stats = set.add_list(text);
        counts.push((
            id.clone(),
            stats.blocked + stats.allowed + stats.network + stats.cosmetic,
        ));
    }
    let stats = set.add_list(custom);
    (set, counts, stats)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_catalog_is_well_formed() {
        let mut ids = std::collections::HashSet::new();
        for list in CATALOG {
            assert!(ids.insert(list.id), "{} twice", list.id);
            assert!(list.url.starts_with("https://"), "{}", list.id);
            assert!(
                list.id.bytes().all(|b| b.is_ascii_lowercase()),
                "{}",
                list.id
            );
        }
        let state = ListsState::default();
        assert_eq!(
            state.enabled,
            vec!["easylist", "ruadlist", "adguardru", "ublock", "ublockquick"]
        );
    }

    #[test]
    fn lists_are_switched_and_their_state_kept() {
        let mut state = ListsState::default();
        assert!(state.set("easyprivacy", true));
        assert!(state.set("easylist", false));
        assert!(!state.set("unknown", true));
        assert_eq!(
            state.enabled,
            vec![
                "ruadlist",
                "adguardru",
                "ublock",
                "ublockquick",
                "easyprivacy"
            ]
        );
        state.meta.insert(
            "ruadlist".into(),
            ListMeta {
                updated_ms: 1000,
                rules: 5,
                error: None,
            },
        );
        let back = ListsState::from_json(&state.to_json());
        assert_eq!(back, state);
        // Not of the catalog: left out.
        let odd = ListsState::from_json(r#"{"enabled":["easylist","evil"],"meta":{"evil":{}}}"#);
        assert_eq!(odd.enabled, vec!["easylist"]);
        assert!(odd.meta.is_empty());
        // Garbage: the defaults.
        assert_eq!(ListsState::from_json("not json"), ListsState::default());
    }

    #[test]
    fn stale_lists_are_those_never_or_long_ago_fetched() {
        let mut state = ListsState::default();
        let now = 10 * REFRESH_AFTER_MS;
        assert_eq!(
            state.stale(now),
            vec!["easylist", "ruadlist", "adguardru", "ublock", "ublockquick"]
        );
        state.meta.insert(
            "easylist".into(),
            ListMeta {
                updated_ms: now - 1000,
                ..Default::default()
            },
        );
        assert_eq!(
            state.stale(now),
            vec!["ruadlist", "adguardru", "ublock", "ublockquick"]
        );
    }

    #[test]
    fn only_lists_are_taken_for_lists() {
        assert!(looks_like_list(
            "[Adblock Plus 2.0]\n! Title: EasyList\n||ads.example^\n"
        ));
        assert!(!looks_like_list(
            "<!DOCTYPE html><html><body>Captive portal</body></html>"
        ));
        assert!(!looks_like_list("just some text"));
        let many: String = (0..30).map(|i| format!("||ad{i}.example^\n")).collect();
        assert!(looks_like_list(&many));
    }

    #[test]
    fn lists_are_kept_and_compiled_with_the_users_rules() {
        let dir = std::env::temp_dir().join(format!("velocity-lists-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        store(
            &dir,
            "easylist",
            "[Adblock Plus 2.0]\n||ads.example^\n||site.example/banner/\n",
        )
        .unwrap();
        let read = read(&dir, &["easylist".into(), "ruadlist".into()]);
        assert_eq!(read.len(), 1);
        let (set, counts, custom) = compile(&read, "||mine.example^");
        assert_eq!(counts, vec![("easylist".to_string(), 2)]);
        assert_eq!(custom.blocked, 1);
        assert!(set.should_block(
            "ads.example",
            "page.example",
            super::super::filter::RequestKind::Subresource
        ));
        assert!(set.should_block(
            "mine.example",
            "page.example",
            super::super::filter::RequestKind::Subresource
        ));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_large_list_compiles_quickly() {
        let text: String = (0..60_000)
            .map(|i| match i % 3 {
                0 => format!("||ads{i}.example^\n"),
                1 => format!("/banner{i}/*/img^$image\n"),
                _ => format!("example{i}.com##.ad-{i}\n"),
            })
            .collect();
        let started = std::time::Instant::now();
        let (set, counts, _) = compile(&[("easylist".into(), text)], "");
        assert_eq!(counts[0].1, 60_000);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(5),
            "{:?}",
            started.elapsed()
        );
        // And a request is decided quickly with all of them.
        let started = std::time::Instant::now();
        for i in 0..10_000 {
            let url = format!("https://cdn.example/assets/img{i}.png?x=1");
            set.should_block_url(
                &url,
                "cdn.example",
                "https://page.example/",
                "page.example",
                crate::privacy::netrules::Kind::Image,
            );
        }
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "{:?}",
            started.elapsed()
        );
    }

    #[test]
    fn bom_lists_are_accepted_and_non_consecutive_duplicates_are_removed() {
        assert!(looks_like_list(
            "\u{feff}[Adblock Plus 2.0]\n||ads.example^\n"
        ));
        assert!(looks_like_list(
            "\u{feff}! Title: Quick Fixes\n||ads.example^\n"
        ));
        let state = ListsState::from_json(
            r#"{"enabled":["ruadlist","easylist","ruadlist","bogus","easylist"],"meta":{}}"#,
        );
        assert_eq!(state.enabled, vec!["easylist", "ruadlist"]);
    }

    #[test]
    fn read_bounds_file_bytes_and_handles_invalid_utf8() {
        let dir = std::env::temp_dir().join(format!(
            "velocity-lists-read-{}",
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            file(&dir, "easylist"),
            b"||ads.example^\n\xff\xfe||bad.example^\n",
        )
        .unwrap();
        let loaded = read(&dir, &["easylist".to_string(), "missing".to_string()]);
        assert_eq!(loaded.len(), 1);
        assert!(loaded[0].1.contains("||ads.example^"));
        assert!(loaded[0].1.contains("||bad.example^"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn store_replaces_list_atomically_and_stale_handles_backwards_clock() {
        let dir = tempfile::tempdir().unwrap();
        store(dir.path(), "easylist", "||first.example^\n").unwrap();
        assert!(!dir.path().join("easylist.txt.part").exists());
        store(dir.path(), "easylist", "||second.example^\n").unwrap();
        assert!(!dir.path().join("easylist.txt.part").exists());
        assert_eq!(
            read(dir.path(), &["easylist".to_string()])[0].1,
            "||second.example^\n"
        );

        let mut state = ListsState::default();
        state.meta.insert(
            "easylist".into(),
            ListMeta {
                updated_ms: i64::MAX,
                ..Default::default()
            },
        );
        assert!(!state.stale(i64::MIN).iter().any(|id| id == "easylist"));
    }
}
