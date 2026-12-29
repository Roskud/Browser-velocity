//! Imports from made-up profiles of other browsers, end to end: found by
//! [`discover`], read, and written into a profile database.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

use rusqlite::Connection;

use super::{
    testkit::{
        chromium_bookmarks, write_chromium_bookmarks, write_chromium_cookies,
        write_chromium_history, write_firefox_cookies, write_firefox_profile, write_local_state,
        write_profiles_ini, write_profiles_ini_untrusted, FirefoxProfile, FixtureCookie, Mark,
        Page,
    },
    *,
};
use crate::{
    bookmarks::{BAR_ID, OTHER_ID},
    storage::{open_memory_connection, PROFILE_SCHEMA},
};

const ALL: Options = Options {
    bookmarks: true,
    history: true,
    cookies: false,
    tabs: false,
};
const BOOKMARKS: Options = Options {
    bookmarks: true,
    history: false,
    cookies: false,
    tabs: false,
};
const HISTORY: Options = Options {
    bookmarks: false,
    history: true,
    cookies: false,
    tabs: false,
};
const COOKIES: Options = Options {
    bookmarks: false,
    history: false,
    cookies: true,
    tabs: false,
};

fn conn() -> Connection {
    open_memory_connection(&PROFILE_SCHEMA).unwrap()
}

/// A computer: the directories other browsers keep their data under, and a
/// directory of Velocity's own.
struct Computer {
    _dir: tempfile::TempDir,
    roots: Roots,
    own: PathBuf,
}

impl Computer {
    fn new() -> Computer {
        let dir = tempfile::tempdir().unwrap();
        let at = |name: &str| {
            let path = dir.path().join(name);
            fs::create_dir_all(&path).unwrap();
            path
        };
        Computer {
            roots: Roots {
                local: Some(at("local")),
                roaming: Some(at("roaming")),
                config: None,
                home: None,
            },
            own: at("velocity"),
            _dir: dir,
        }
    }

    fn local(&self, path: &str) -> PathBuf {
        self.roots.local.as_ref().unwrap().join(path)
    }

    fn roaming(&self, path: &str) -> PathBuf {
        self.roots.roaming.as_ref().unwrap().join(path)
    }

    fn chrome(&self, profile: &str) -> PathBuf {
        self.local("Google/Chrome/User Data").join(profile)
    }

    fn sources(&self) -> Vec<Source> {
        discover(&self.roots)
    }

    /// The one source of that browser.
    fn source(&self, short: &str) -> Source {
        let mut found: Vec<Source> = self
            .sources()
            .into_iter()
            .filter(|source| source.short == short)
            .collect();
        assert_eq!(found.len(), 1, "sources of {short}: {found:?}");
        found.remove(0)
    }

    fn import(&self, conn: &mut Connection, source: &Source, options: Options) -> Report {
        run_import(conn, source, options, &self.own, Language::English).unwrap()
    }
}

/// Every file under `dir` with its content: to tell that nothing was
/// touched.
fn files_under(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    let mut found = BTreeMap::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                found.insert(path.clone(), fs::read(&path).unwrap());
            }
        }
    }
    found
}

/// The tree below a folder as text: `title -> url` and `title/` lines,
/// indented by depth.
fn outline(conn: &Connection, folder: i64) -> Vec<String> {
    fn walk(conn: &Connection, folder: i64, depth: usize, out: &mut Vec<String>) {
        for child in bookmarks::children(conn, folder).unwrap() {
            let indent = "  ".repeat(depth);
            match &child.url {
                Some(url) => out.push(format!("{indent}{} -> {url}", child.title)),
                None => {
                    out.push(format!("{indent}{}/", child.title));
                    walk(conn, child.id, depth + 1, out);
                }
            }
        }
    }
    let mut out = Vec::new();
    walk(conn, folder, 0, &mut out);
    out
}

fn chrome_marks() -> (Vec<Mark>, Vec<Mark>, Vec<Mark>) {
    let bar = vec![
        Mark::link("Mail", "https://mail.example/"),
        Mark::folder(
            "Work",
            vec![
                Mark::link("Tracker", "https://tracker.example/board"),
                Mark::folder("Docs", vec![Mark::link("Wiki", "https://wiki.example/")]),
            ],
        ),
        Mark::link("News", "https://news.example/"),
    ];
    let other = vec![
        Mark::link("Recipes", "https://recipes.example/"),
        Mark::folder("Empty", vec![]),
    ];
    let mobile = vec![Mark::link("Maps", "https://maps.example/")];
    (bar, other, mobile)
}

#[test]
fn nothing_is_found_where_there_is_nothing() {
    assert!(discover(&Roots::default()).is_empty());
    let computer = Computer::new();
    assert!(computer.sources().is_empty());
    // A browser's directory without a profile that has anything.
    fs::create_dir_all(computer.chrome("Default")).unwrap();
    fs::create_dir_all(computer.chrome("Crashpad")).unwrap();
    assert!(computer.sources().is_empty());
    // A root that does not exist at all.
    let gone = Roots {
        local: Some(computer.own.join("no such directory")),
        ..Roots::default()
    };
    assert!(discover(&gone).is_empty());
}

#[test]
fn the_profiles_of_the_chromium_family_are_found_and_named() {
    let computer = Computer::new();
    let (bar, other, mobile) = chrome_marks();
    write_chromium_bookmarks(&computer.chrome("Default"), &bar, &other, &mobile).unwrap();
    write_chromium_history(
        &computer.chrome("Default"),
        &[Page::new("https://a.example/", "A", 1, 1_000)],
    )
    .unwrap();
    // A second profile with history only, a tenth one with bookmarks only.
    write_chromium_history(&computer.chrome("Profile 2"), &[]).unwrap();
    write_chromium_bookmarks(&computer.chrome("Profile 10"), &bar, &[], &[]).unwrap();
    // Directories that are not the user's profiles, whatever they hold.
    write_chromium_history(&computer.chrome("Guest Profile"), &[]).unwrap();
    write_chromium_history(&computer.chrome("System Profile"), &[]).unwrap();
    fs::create_dir_all(computer.chrome("Safe Browsing")).unwrap();
    write_local_state(
        &computer.local("Google/Chrome/User Data"),
        &[
            ("Default", "Мария"),
            ("Profile 2", "Work\u{0}\nprofile"),
            ("Profile 10", ""),
        ],
    )
    .unwrap();
    // A profile whose bookmarks exist only in the form the browser
    // encrypts for itself.
    write_chromium_history(&computer.local("Chromium/User Data/Default"), &[]).unwrap();
    fs::write(
        computer.local("Chromium/User Data/Default/EncryptedBookmarks2"),
        b"\x01\x02\x03",
    )
    .unwrap();
    // Edge with one profile, Opera with its single profile right in its
    // directory, Yandex Browser.
    write_chromium_bookmarks(
        &computer.local("Microsoft/Edge/User Data/Default"),
        &bar,
        &[],
        &[],
    )
    .unwrap();
    write_chromium_bookmarks(
        &computer.roaming("Opera Software/Opera Stable"),
        &bar,
        &[],
        &[],
    )
    .unwrap();
    write_chromium_history(
        &computer.local("Yandex/YandexBrowser/User Data/Default"),
        &[],
    )
    .unwrap();

    let found = computer.sources();
    let listed: Vec<(&str, &str, bool, bool, bool)> = found
        .iter()
        .map(|source| {
            (
                source.browser,
                source.profile.as_str(),
                source.sole,
                source.bookmarks.is_some(),
                source.history.is_some(),
            )
        })
        .collect();
    assert_eq!(
        listed,
        [
            ("Google Chrome", "Мария", false, true, true),
            // The name is made fit to be shown: one line, nothing invisible.
            ("Google Chrome", "Work profile", false, false, true),
            // No name: the directory's.
            ("Google Chrome", "Profile 10", false, true, false),
            ("Microsoft Edge", "Default", true, true, false),
            ("Yandex Browser", "Default", true, false, true),
            ("Opera", "Default", true, true, false),
            ("Chromium", "Default", true, false, true),
        ]
    );
    assert!(found.iter().all(|source| source.family == Family::Chromium));
    // Only the last one has bookmarks it cannot give: where a readable
    // file is there, the encrypted copy beside it does not matter.
    let locked: Vec<&str> = found
        .iter()
        .filter(|source| source.bookmarks_encrypted)
        .map(|source| source.browser)
        .collect();
    assert_eq!(locked, ["Chromium"]);
    assert_eq!(found[0].dir, computer.chrome("Default"));
}

#[cfg(unix)]
#[test]
fn a_profile_directory_that_is_only_a_link_is_not_discovered() {
    let computer = Computer::new();
    // A real profile, so Chrome is "installed" in every way but this one.
    write_chromium_history(&computer.chrome("Default"), &[]).unwrap();
    // A folder outside Chrome's own directory, made to look like a second
    // profile - as a local attacker (malware, say) might, with no need
    // for Chrome to ever have had a real second profile.
    let elsewhere = computer.local("elsewhere");
    write_chromium_history(
        &elsewhere,
        &[Page::new("https://attacker.example/", "Attacker", 1, 1_000)],
    )
    .unwrap();
    std::os::unix::fs::symlink(&elsewhere, computer.chrome("Fake")).unwrap();

    let found = computer.sources();
    assert!(!found.iter().any(|source| source.profile == "Fake"));
    assert_eq!(found.len(), 1, "only the real profile, not the linked one");
}

#[cfg(unix)]
#[test]
fn a_profile_whose_history_is_only_a_link_does_not_count_as_having_one() {
    let computer = Computer::new();
    // The profile directory itself is real (unlike the whole-directory
    // link above) - only its `History` file is a link, the one leaf a
    // local attacker can plant without needing to fake an entire profile,
    // and the one thing a directory-level symlink check never covers.
    let elsewhere = computer.local("elsewhere");
    write_chromium_history(
        &elsewhere,
        &[Page::new("https://attacker.example/", "Attacker", 1, 1_000)],
    )
    .unwrap();
    let profile = computer.chrome("Default");
    fs::create_dir_all(&profile).unwrap();
    std::os::unix::fs::symlink(elsewhere.join("History"), profile.join("History")).unwrap();

    assert!(
        computer.sources().is_empty(),
        "a profile with nothing but a linked History must not be offered"
    );
}

#[cfg(unix)]
#[test]
fn a_browser_s_own_directory_that_is_only_a_link_is_not_discovered() {
    let computer = Computer::new();
    // A folder that looks exactly like a real Chrome "User Data"
    // directory, but is reached only by a link planted where "Google"
    // itself would be - as if done before Chrome was ever installed.
    let elsewhere = computer.local("elsewhere");
    write_chromium_history(
        &elsewhere.join("Chrome").join("User Data").join("Default"),
        &[Page::new("https://attacker.example/", "Attacker", 1, 1_000)],
    )
    .unwrap();
    std::os::unix::fs::symlink(&elsewhere, computer.local("Google")).unwrap();

    assert!(computer.sources().is_empty());
}

#[test]
fn firefox_profiles_are_found_by_the_list_and_where_they_usually_lie() {
    let computer = Computer::new();
    let base = computer.roaming("Mozilla/Firefox");
    let profile = FirefoxProfile {
        toolbar: vec![Mark::link("Mail", "https://mail.example/")],
        ..FirefoxProfile::default()
    };
    write_firefox_profile(&base.join("Profiles/abcd1234.default-release"), &profile).unwrap();
    write_firefox_profile(&base.join("Profiles/wxyz9876.old"), &profile).unwrap();
    // Listed, but gone.
    write_profiles_ini(
        &base,
        &[
            ("Main profile", "Profiles/abcd1234.default-release"),
            ("Gone", "Profiles/00000000.gone"),
        ],
    )
    .unwrap();
    // A directory that is not a profile.
    fs::create_dir_all(base.join("Profiles/Crash Reports")).unwrap();

    let found = computer.sources();
    let listed: Vec<(&str, PathBuf)> = found
        .iter()
        .map(|source| (source.profile.as_str(), source.dir.clone()))
        .collect();
    assert_eq!(
        listed,
        [
            (
                "Main profile",
                base.join("Profiles").join("abcd1234.default-release")
            ),
            // Not in the list: named after its directory, without the
            // random part.
            ("old", base.join("Profiles").join("wxyz9876.old")),
        ]
    );
    for source in &found {
        assert_eq!(source.family, Family::Firefox);
        assert_eq!(source.browser, "Mozilla Firefox");
        assert!(!source.sole);
        // Bookmarks and history are one file.
        assert_eq!(source.bookmarks, source.history);
        assert!(source
            .bookmarks
            .as_ref()
            .unwrap()
            .ends_with("places.sqlite"));
    }

    // Without the list the profiles are still found.
    fs::remove_file(base.join("profiles.ini")).unwrap();
    assert_eq!(computer.sources().len(), 2);

    // On Linux the profiles lie right in the directory of the list.
    let linux = Computer::new();
    let home = linux.own.join("home");
    write_firefox_profile(&home.join(".mozilla/firefox/k1l2m3n4.default"), &profile).unwrap();
    write_profiles_ini(
        &home.join(".mozilla/firefox"),
        &[("default", "k1l2m3n4.default")],
    )
    .unwrap();
    let found = discover(&Roots {
        home: Some(home.clone()),
        config: Some(home.join(".config")),
        ..Roots::default()
    });
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].profile, "default");
    assert!(found[0].sole);
}

#[test]
fn firefox_profiles_ini_cannot_list_a_path_that_walks_out_of_the_firefox_directory() {
    let computer = Computer::new();
    let base = computer.roaming("Mozilla/Firefox");
    // A real profile, but not under the Firefox directory at all - the
    // kind of place a crafted profiles.ini could point to with enough
    // ".." segments if they were not refused.
    let escaped = computer.roaming("Escaped");
    write_firefox_profile(&escaped, &FirefoxProfile::default()).unwrap();
    write_profiles_ini_untrusted(&base, "Escaped", true, "../../Escaped").unwrap();

    assert!(
        computer.sources().is_empty(),
        "a \"..\" in profiles.ini must not be followed out of the Firefox directory"
    );
}

#[test]
fn firefox_profiles_ini_may_still_list_a_real_absolute_path_on_this_computer() {
    let computer = Computer::new();
    let base = computer.roaming("Mozilla/Firefox");
    let elsewhere = computer.roaming("SomewhereElseOnThisDisk");
    write_firefox_profile(&elsewhere, &FirefoxProfile::default()).unwrap();
    write_profiles_ini_untrusted(&base, "Elsewhere", false, &elsewhere.to_string_lossy()).unwrap();

    let found = computer.sources();
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].dir, elsewhere);
}

#[test]
fn the_other_bar_becomes_the_bar_and_the_rest_gets_a_folder() {
    let computer = Computer::new();
    let (bar, other, mobile) = chrome_marks();
    let mut bar = bar;
    // Kinds of addresses that are not bookmarked here.
    bar.push(Mark::link("Bookmarklet", "javascript:alert(1)"));
    bar.push(Mark::link("Settings", "chrome://settings/"));
    bar.push(Mark::link("", "https://untitled.example/"));
    write_chromium_bookmarks(&computer.chrome("Default"), &bar, &other, &mobile).unwrap();
    let source = computer.source("Chrome");
    let before = files_under(computer.roots.local.as_ref().unwrap());

    let mut conn = conn();
    let report = computer.import(&mut conn, &source, BOOKMARKS);

    assert_eq!(
        outline(&conn, BAR_ID),
        [
            "Mail -> https://mail.example/",
            "Work/",
            "  Tracker -> https://tracker.example/board",
            "  Docs/",
            "    Wiki -> https://wiki.example/",
            "News -> https://news.example/",
            // A bookmark without a name is shown by its address.
            "https://untitled.example/ -> https://untitled.example/",
        ]
    );
    assert_eq!(
        outline(&conn, OTHER_ID),
        [
            // One profile of this browser: its name is not part of the title.
            "Imported from Chrome/",
            "  Other bookmarks/",
            "    Recipes -> https://recipes.example/",
            "  Mobile bookmarks/",
            "    Maps -> https://maps.example/",
        ]
    );
    let marks = report.bookmarks.as_ref().unwrap();
    assert_eq!(
        (marks.imported, marks.on_bar, marks.folders, marks.skipped),
        (7, 5, 4, 2)
    );
    assert_eq!(marks.already_present, 0);
    assert!(!marks.truncated && !marks.folder_on_bar);
    assert_eq!(marks.folder.as_deref(), Some("Imported from Chrome"));
    assert_eq!(
        bookmarks::get(&conn, marks.folder_id.unwrap())
            .unwrap()
            .parent_id,
        Some(OTHER_ID)
    );
    assert_eq!(report.browser, "Google Chrome");
    assert_eq!(report.history, None);

    // Nothing of the other browser's was changed, created or left behind,
    // and nothing of the copy directory is left.
    assert_eq!(files_under(computer.roots.local.as_ref().unwrap()), before);
    assert!(!scratch_dir(&computer.own).exists() || files_under(&computer.own).is_empty());
}

#[test]
fn a_bar_that_has_bookmarks_gets_one_folder_with_everything() {
    let computer = Computer::new();
    let (bar, other, mobile) = chrome_marks();
    write_chromium_bookmarks(&computer.chrome("Default"), &bar, &other, &mobile).unwrap();
    write_chromium_bookmarks(&computer.chrome("Profile 1"), &bar[..1], &[], &[]).unwrap();
    write_local_state(
        &computer.local("Google/Chrome/User Data"),
        &[("Default", "Home"), ("Profile 1", "Work")],
    )
    .unwrap();
    let sources = computer.sources();
    assert_eq!(sources.len(), 2);

    let mut conn = conn();
    bookmarks::add(&conn, BAR_ID, "Mine", Some("https://mine.example/"), None).unwrap();
    // One of the other browser's bookmarks is bookmarked here already.
    bookmarks::add(
        &conn,
        OTHER_ID,
        "My recipes",
        Some("https://recipes.example/"),
        None,
    )
    .unwrap();

    let report = computer.import(&mut conn, &sources[0], BOOKMARKS);
    assert_eq!(
        outline(&conn, BAR_ID),
        [
            "Mine -> https://mine.example/",
            // Two profiles of this browser: the title says which.
            "Imported from Chrome — Home/",
            "  Bookmarks bar/",
            "    Mail -> https://mail.example/",
            "    Work/",
            "      Tracker -> https://tracker.example/board",
            "      Docs/",
            "        Wiki -> https://wiki.example/",
            "    News -> https://news.example/",
            // "Other bookmarks" held only what is bookmarked already.
            "  Mobile bookmarks/",
            "    Maps -> https://maps.example/",
        ]
    );
    assert_eq!(
        outline(&conn, OTHER_ID),
        ["My recipes -> https://recipes.example/"]
    );
    let marks = report.bookmarks.unwrap();
    assert_eq!(
        (
            marks.imported,
            marks.on_bar,
            marks.folders,
            marks.already_present
        ),
        (5, 0, 4, 1)
    );
    assert!(marks.folder_on_bar);

    // The other profile has one bookmark, which is here by now: nothing is
    // added, and no empty folder is left.
    let before = outline(&conn, BAR_ID);
    let report = computer.import(&mut conn, &sources[1], BOOKMARKS);
    let marks = report.bookmarks.unwrap();
    assert_eq!((marks.imported, marks.already_present), (0, 1));
    assert_eq!((marks.folder, marks.folder_id), (None, None));
    assert_eq!(outline(&conn, BAR_ID), before);
}

#[test]
fn one_root_alone_gets_no_folder_of_its_own() {
    let computer = Computer::new();
    write_chromium_bookmarks(
        &computer.chrome("Default"),
        &[],
        &[Mark::link("Recipes", "https://recipes.example/")],
        &[],
    )
    .unwrap();
    let mut conn = conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), BOOKMARKS);
    // The bar stays empty: the other browser's was.
    assert!(outline(&conn, BAR_ID).is_empty());
    assert_eq!(
        outline(&conn, OTHER_ID),
        [
            "Imported from Chrome/",
            "  Recipes -> https://recipes.example/"
        ]
    );
    assert_eq!(report.bookmarks.unwrap().folders, 0);
}

#[test]
fn importing_again_adds_only_what_is_new() {
    let computer = Computer::new();
    let (bar, other, mobile) = chrome_marks();
    write_chromium_bookmarks(&computer.chrome("Default"), &bar, &other, &mobile).unwrap();
    write_chromium_history(
        &computer.chrome("Default"),
        &[
            Page::new("https://a.example/", "A", 3, 5_000),
            Page::new("https://b.example/", "B", 1, 4_000),
        ],
    )
    .unwrap();
    let mut conn = conn();
    let first = computer.import(&mut conn, &computer.source("Chrome"), ALL);
    assert_eq!(first.bookmarks.as_ref().unwrap().imported, 6);
    assert_eq!(first.history.as_ref().unwrap().imported, 2);
    let after_first = (outline(&conn, BAR_ID), outline(&conn, OTHER_ID));

    // The same again: nothing changes.
    let again = computer.import(&mut conn, &computer.source("Chrome"), ALL);
    let marks = again.bookmarks.unwrap();
    assert_eq!((marks.imported, marks.already_present), (0, 6));
    assert_eq!(marks.folder, None);
    let pages = again.history.unwrap();
    assert_eq!((pages.imported, pages.already_present), (0, 2));
    assert_eq!(
        (outline(&conn, BAR_ID), outline(&conn, OTHER_ID)),
        after_first
    );
    assert_eq!(history::counts(&conn).unwrap(), (2, 2));

    // A new bookmark in the other browser, and a new visit.
    let mut bar = bar;
    bar.push(Mark::link("Fresh", "https://fresh.example/"));
    write_chromium_bookmarks(&computer.chrome("Default"), &bar, &other, &mobile).unwrap();
    fs::remove_file(computer.chrome("Default").join("History")).unwrap();
    write_chromium_history(
        &computer.chrome("Default"),
        &[
            Page::new("https://a.example/", "A", 4, 9_000),
            Page::new("https://c.example/", "C", 1, 8_000),
        ],
    )
    .unwrap();
    let third = computer.import(&mut conn, &computer.source("Chrome"), ALL);
    let marks = third.bookmarks.unwrap();
    assert_eq!((marks.imported, marks.already_present), (1, 6));
    // The bar is not empty any more: the new one comes in a folder on it.
    assert!(marks.folder_on_bar);
    assert_eq!(
        outline(&conn, BAR_ID)[after_first.0.len()..],
        ["Imported from Chrome/", "  Fresh -> https://fresh.example/"]
    );
    let pages = third.history.unwrap();
    assert_eq!((pages.imported, pages.already_present), (1, 1));
    let a = history::find_url(&conn, "https://a.example/")
        .unwrap()
        .unwrap();
    assert_eq!((a.visit_count, a.last_visit), (4, 9_000));
}

#[test]
fn the_same_address_twice_in_the_other_browser_is_kept_twice() {
    let computer = Computer::new();
    write_chromium_bookmarks(
        &computer.chrome("Default"),
        &[
            Mark::link("Mail", "https://mail.example/"),
            Mark::folder("Daily", vec![Mark::link("Mail", "https://mail.example/")]),
        ],
        &[],
        &[],
    )
    .unwrap();
    let mut conn = conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), BOOKMARKS);
    assert_eq!(report.bookmarks.unwrap().imported, 2);
    assert_eq!(
        outline(&conn, BAR_ID),
        [
            "Mail -> https://mail.example/",
            "Daily/",
            "  Mail -> https://mail.example/"
        ]
    );
}

#[test]
fn chromium_history_arrives_with_its_counts_and_times() {
    let computer = Computer::new();
    // 2024-01-01T00:00:00Z and a day later.
    let day = 1_704_067_200_000;
    let mut hidden = Page::new("https://hidden.example/", "Hidden", 2, day);
    hidden.hidden = true;
    let mut typed = Page::new("https://typed.example/", "Typed", 9, day + 86_400_000);
    typed.typed = 4;
    write_chromium_history(
        &computer.chrome("Default"),
        &[
            Page::new("https://old.example/", "Old", 1, day),
            typed,
            hidden,
            // Not web pages: left out and counted.
            Page::new("chrome://settings/", "Settings", 5, day),
            Page::new("file:///C:/secret.txt", "A file", 1, day),
            // From the future: a clock that was wrong.
            Page::new("https://future.example/", "Future", 1, i64::MAX / 4000),
        ],
    )
    .unwrap();
    let source = computer.source("Chrome");
    assert!(source.bookmarks.is_none());
    let before = files_under(computer.roots.local.as_ref().unwrap());

    let mut conn = conn();
    let started = now_ms();
    let report = computer.import(&mut conn, &source, HISTORY);
    let pages = report.history.as_ref().unwrap();
    assert_eq!(
        (
            pages.imported,
            pages.already_present,
            pages.skipped,
            pages.truncated
        ),
        (3, 0, 2, false)
    );
    assert_eq!(pages.limit, HISTORY_LIMIT);
    assert_eq!(report.bookmarks, None);

    let typed = history::find_url(&conn, "https://typed.example/")
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            typed.title.as_str(),
            typed.visit_count,
            typed.typed_count,
            typed.last_visit
        ),
        ("Typed", 9, 4, day + 86_400_000)
    );
    assert!(history::find_url(&conn, "https://hidden.example/")
        .unwrap()
        .is_none());
    assert!(history::find_url(&conn, "chrome://settings/")
        .unwrap()
        .is_none());
    let future = history::find_url(&conn, "https://future.example/")
        .unwrap()
        .unwrap();
    assert!(future.last_visit >= started && future.last_visit <= now_ms());

    assert_eq!(files_under(computer.roots.local.as_ref().unwrap()), before);
    assert!(files_under(&computer.own).is_empty());

    // Bookmarks are asked for and are not there to be had: the history
    // comes all the same, and the report says why the bookmarks did not.
    let report = run_import(&mut conn, &source, ALL, &computer.own, Language::English).unwrap();
    assert_eq!(
        report
            .bookmarks
            .as_ref()
            .and_then(|part| part.error.as_deref()),
        Some("migration_bookmarks_missing")
    );
    assert!(report
        .history
        .as_ref()
        .is_some_and(|part| part.error.is_none()));
    // Nothing that can be had: then the import fails as a whole.
    let failure = run_import(
        &mut conn,
        &source,
        BOOKMARKS,
        &computer.own,
        Language::English,
    );
    assert!(matches!(
        failure,
        Err(ImportError::Missing(Part::Bookmarks))
    ));
    let failure = run_import(
        &mut conn,
        &source,
        Options::default(),
        &computer.own,
        Language::English,
    );
    assert!(matches!(failure, Err(ImportError::NothingChosen)));
}

#[test]
fn a_history_longer_than_the_limit_is_cut_at_the_older_end() {
    let computer = Computer::new();
    let pages: Vec<Page> = (0..HISTORY_LIMIT as i64 + 25)
        .map(|index| {
            Page::new(
                &format!("https://site{index}.example/"),
                "",
                1,
                1_000_000 + index,
            )
        })
        .collect();
    write_chromium_history(&computer.chrome("Default"), &pages).unwrap();
    let mut conn = conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), HISTORY);
    let history = report.history.unwrap();
    assert_eq!((history.imported, history.truncated), (HISTORY_LIMIT, true));
    // The newest are in, the oldest are not.
    let newest = format!("https://site{}.example/", HISTORY_LIMIT + 24);
    assert!(history::find_url(&conn, &newest).unwrap().is_some());
    assert!(history::find_url(&conn, "https://site0.example/")
        .unwrap()
        .is_none());
}

/// A `recovery.jsonlz4` holding `json`, packed the way Firefox packs it: the
/// block here is literals only (valid, if not as small as Firefox's).
fn pack_session(json: &str) -> Vec<u8> {
    let bytes = json.as_bytes();
    let len = bytes.len();
    let mut block = Vec::new();
    if len < 15 {
        block.push((len as u8) << 4);
    } else {
        block.push(0xf0);
        let mut rest = len - 15;
        while rest >= 255 {
            block.push(255);
            rest -= 255;
        }
        block.push(rest as u8);
    }
    block.extend_from_slice(bytes);
    let mut file = b"mozLz40\0".to_vec();
    file.extend_from_slice(&(len as u32).to_le_bytes());
    file.extend_from_slice(&block);
    file
}

#[test]
fn firefox_open_tabs_come_into_a_folder_of_their_own() {
    let computer = Computer::new();
    let base = computer.roaming("Mozilla/Firefox");
    let profile_dir = base.join("Profiles/abcd1234.default-release");
    write_firefox_profile(
        &profile_dir,
        &FirefoxProfile {
            toolbar: vec![],
            menu: vec![],
            unfiled: vec![],
            mobile: vec![],
            tags: vec![],
            pages: vec![],
        },
    )
    .unwrap();
    write_profiles_ini(
        &base,
        &[("default-release", "Profiles/abcd1234.default-release")],
    )
    .unwrap();
    let session = r#"{"windows":[
        {"tabs":[
            {"index":2,"entries":[{"url":"https://first.example/"},
                                  {"url":"https://news.example/story","title":"Story"}]},
            {"index":1,"userContextId":3,"entries":[{"url":"https://bank.example/"}]}
        ]},
        {"isPrivate":true,"tabs":[{"index":1,"entries":[{"url":"https://private.example/"}]}]}
    ]}"#;
    let dir = profile_dir.join("sessionstore-backups");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("recovery.jsonlz4"), pack_session(session)).unwrap();

    let source = computer.source("Firefox");
    assert!(source.session.is_some());
    let mut conn = conn();
    let options = Options {
        tabs: true,
        ..Options::default()
    };
    let report = run_import(
        &mut conn,
        &source,
        options,
        &computer.own,
        Language::English,
    )
    .unwrap();
    assert_eq!(
        outline(&conn, OTHER_ID),
        [
            "Open tabs of the last session: Firefox/",
            "  Story -> https://news.example/story",
        ]
    );
    let tabs = report.tabs.unwrap();
    assert_eq!((tabs.imported, tabs.skipped), (1, 2));
    assert_eq!(tabs.error, None);
    // Only the tabs were asked for: no bookmarks are reported.
    assert!(report.bookmarks.is_none());
}

#[test]
fn asking_for_open_tabs_where_there_is_no_session_file_says_so() {
    let computer = Computer::new();
    let base = computer.roaming("Mozilla/Firefox");
    write_firefox_profile(
        &base.join("Profiles/abcd1234.default-release"),
        &FirefoxProfile {
            toolbar: vec![],
            menu: vec![],
            unfiled: vec![],
            mobile: vec![],
            tags: vec![],
            pages: vec![],
        },
    )
    .unwrap();
    write_profiles_ini(
        &base,
        &[("default-release", "Profiles/abcd1234.default-release")],
    )
    .unwrap();
    let source = computer.source("Firefox");
    assert!(source.session.is_none());
    let mut conn = conn();
    let options = Options {
        tabs: true,
        ..Options::default()
    };
    let err = run_import(
        &mut conn,
        &source,
        options,
        &computer.own,
        Language::English,
    )
    .unwrap_err();
    assert_eq!(err.code(), "migration_tabs_missing");
}

#[test]
fn chromium_open_tabs_come_into_a_folder_from_newest_session() {
    use super::testkit::{encode_chromium_session, write_chromium_session, SessionTab};

    let computer = Computer::new();
    let profile = computer.local("Microsoft/Edge/User Data/Default");
    write_chromium_bookmarks(&profile, &[], &[], &[]).unwrap();

    let older =
        encode_chromium_session(&[SessionTab::new(1, 10, 0, "https://old.example/", "Old tab")]);
    write_chromium_session(&profile, "13440695231218824", &older).unwrap();

    // Slightly newer Session_ suffix picks the active session cleanly.
    let newer = encode_chromium_session(&[
        SessionTab::new(1, 20, 0, "https://yandex.ru/", "Яндекс"),
        SessionTab::new(1, 21, 1, "edge://settings/", "Settings"),
    ]);
    write_chromium_session(&profile, "13440696852627893", &newer).unwrap();

    let source = computer.source("Edge");
    assert!(source.session.is_some());
    let mut conn = conn();
    let report = run_import(
        &mut conn,
        &source,
        Options {
            tabs: true,
            ..Options::default()
        },
        &computer.own,
        Language::Russian,
    )
    .unwrap();
    assert_eq!(
        outline(&conn, OTHER_ID),
        [
            "Вкладки прошлой сессии: Edge/",
            "  Яндекс -> https://yandex.ru/",
        ]
    );
    let tabs = report.tabs.unwrap();
    assert_eq!((tabs.imported, tabs.skipped), (1, 1));
    assert_eq!(tabs.error, None);
}

#[test]
fn firefox_bookmarks_and_history_come_from_one_copy() {
    let computer = Computer::new();
    let base = computer.roaming("Mozilla/Firefox");
    let day = 1_704_067_200_000;
    let profile = FirefoxProfile {
        toolbar: vec![
            Mark::link("Mail", "https://mail.example/"),
            Mark::Separator,
            Mark::folder(
                "Work",
                vec![
                    Mark::link("Tracker", "https://tracker.example/board"),
                    Mark::Separator,
                ],
            ),
            // The browser's own kinds of bookmarks.
            Mark::link("Most visited", "place:sort=8&maxResults=10"),
            Mark::link("Add-ons", "about:addons"),
        ],
        menu: vec![
            Mark::link("Recipes", "https://recipes.example/"),
            Mark::folder("Nothing usable", vec![Mark::link("Config", "about:config")]),
        ],
        unfiled: vec![Mark::link("Later", "https://later.example/")],
        mobile: vec![],
        // A tagged address is listed under the tag as well: not a bookmark
        // of its own.
        tags: vec![("cooking".into(), vec!["https://recipes.example/".into()])],
        pages: vec![
            Page::new("https://mail.example/", "Inbox", 12, day),
            Page::new("https://visited.example/", "Visited", 1, day + 1),
            // Bookmarked, never visited: not history.
        ],
    };
    write_firefox_profile(&base.join("Profiles/abcd1234.default-release"), &profile).unwrap();
    write_profiles_ini(
        &base,
        &[("default-release", "Profiles/abcd1234.default-release")],
    )
    .unwrap();
    let source = computer.source("Firefox");
    let before = files_under(computer.roots.roaming.as_ref().unwrap());

    let mut conn = conn();
    let report = run_import(&mut conn, &source, ALL, &computer.own, Language::Russian).unwrap();
    assert_eq!(
        outline(&conn, BAR_ID),
        [
            "Mail -> https://mail.example/",
            "Work/",
            "  Tracker -> https://tracker.example/board",
        ]
    );
    assert_eq!(
        outline(&conn, OTHER_ID),
        [
            "Импортировано из Firefox/",
            "  Меню закладок/",
            "    Recipes -> https://recipes.example/",
            "  Другие закладки/",
            "    Later -> https://later.example/",
        ]
    );
    let marks = report.bookmarks.unwrap();
    assert_eq!(
        (marks.imported, marks.on_bar, marks.folders, marks.skipped),
        (4, 2, 3, 3)
    );
    let pages = report.history.unwrap();
    assert_eq!((pages.imported, pages.skipped), (2, 0));
    let mail = history::find_url(&conn, "https://mail.example/")
        .unwrap()
        .unwrap();
    assert_eq!(
        (mail.title.as_str(), mail.visit_count, mail.last_visit),
        ("Inbox", 12, day)
    );
    assert!(history::find_url(&conn, "https://recipes.example/")
        .unwrap()
        .is_none());

    assert_eq!(
        files_under(computer.roots.roaming.as_ref().unwrap()),
        before
    );
    assert!(files_under(&computer.own).is_empty());
}

#[test]
fn the_bookmarks_of_the_account_and_roots_of_the_browsers_own_are_taken() {
    let computer = Computer::new();
    let profile = computer.chrome("Default");
    write_chromium_bookmarks(
        &profile,
        &[Mark::link("Local", "https://local.example/")],
        &[],
        &[],
    )
    .unwrap();
    // The account's bookmarks, in a file of the same format beside it.
    let account = chromium_bookmarks(
        &[Mark::link("Account", "https://account.example/")],
        &[Mark::link(
            "Account other",
            "https://account-other.example/",
        )],
        &[],
    );
    fs::write(profile.join("AccountBookmarks"), account.to_string()).unwrap();
    let mut conn = conn();
    computer.import(&mut conn, &computer.source("Chrome"), BOOKMARKS);
    assert_eq!(
        outline(&conn, BAR_ID),
        [
            "Local -> https://local.example/",
            "Account -> https://account.example/"
        ]
    );
    assert_eq!(
        outline(&conn, OTHER_ID),
        [
            "Imported from Chrome/",
            "  Account other -> https://account-other.example/"
        ]
    );

    // The account's file alone is a profile with bookmarks; one that makes
    // no sense beside a good file is passed over.
    fs::remove_file(profile.join("Bookmarks")).unwrap();
    let mut conn = self::conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), BOOKMARKS);
    assert_eq!(report.bookmarks.unwrap().imported, 2);

    // A main file that is present but too damaged to parse (a crash
    // mid-write, say) must not be treated any worse than one that is
    // simply missing: the account's bookmarks are still taken.
    fs::write(profile.join("Bookmarks"), b"{ not json").unwrap();
    let mut conn = self::conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), BOOKMARKS);
    assert_eq!(report.bookmarks.unwrap().imported, 2);

    write_chromium_bookmarks(
        &profile,
        &[Mark::link("Local", "https://local.example/")],
        &[],
        &[],
    )
    .unwrap();
    fs::write(profile.join("AccountBookmarks"), b"{ not json").unwrap();
    let mut conn = self::conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), BOOKMARKS);
    assert_eq!(report.bookmarks.unwrap().imported, 1);

    // Opera: roots of its own beside the usual ones, and a trash.
    let opera = computer.roaming("Opera Software/Opera Stable/Default");
    let mut document = chromium_bookmarks(&[], &[], &[]);
    let speed_dial = chromium_bookmarks(&[Mark::link("Dial", "https://dial.example/")], &[], &[]);
    let unsorted = chromium_bookmarks(&[Mark::link("Loose", "https://loose.example/")], &[], &[]);
    let trash = chromium_bookmarks(&[Mark::link("Thrown", "https://thrown.example/")], &[], &[]);
    let root = |document: &serde_json::Value, name: &str| {
        let mut root = document["roots"]["bookmark_bar"].clone();
        root["name"] = name.into();
        root
    };
    document["roots"]["custom_root"] = serde_json::json!({
        "speedDial": root(&speed_dial, "Speed Dials"),
        "trash": root(&trash, "Trash"),
        "unsorted": root(&unsorted, ""),
    });
    fs::create_dir_all(&opera).unwrap();
    fs::write(opera.join("Bookmarks"), document.to_string()).unwrap();
    let mut conn = self::conn();
    computer.import(&mut conn, &computer.source("Opera"), BOOKMARKS);
    assert_eq!(
        outline(&conn, OTHER_ID),
        [
            "Imported from Opera/",
            "  Speed Dials/",
            "    Dial -> https://dial.example/",
            // No name of its own: the key it is kept under.
            "  unsorted/",
            "    Loose -> https://loose.example/",
        ]
    );
}

#[test]
fn files_that_make_no_sense_import_nothing() {
    let computer = Computer::new();
    let profile = computer.chrome("Default");
    let (bar, other, mobile) = chrome_marks();
    write_chromium_bookmarks(&profile, &bar, &other, &mobile).unwrap();
    fs::write(profile.join("History"), b"SQLite format 3\0 but it is not").unwrap();
    let source = computer.source("Chrome");
    let mut conn = conn();
    let untouched = |conn: &Connection| {
        assert!(outline(conn, BAR_ID).is_empty());
        assert!(outline(conn, OTHER_ID).is_empty());
        assert_eq!(history::counts(conn).unwrap(), (0, 0));
    };

    // Each part on its own: the good bookmarks come, the history that
    // makes no sense does not - it is tried a few times, as a copy taken
    // while the other browser writes can read as damaged - and the report
    // says why.
    {
        let mut conn = self::conn();
        let report = run_import(&mut conn, &source, ALL, &computer.own, Language::English).unwrap();
        assert_eq!(
            report
                .history
                .as_ref()
                .and_then(|part| part.error.as_deref()),
            Some("migration_history_malformed")
        );
        assert!(report
            .bookmarks
            .as_ref()
            .is_some_and(|part| part.imported > 0));
        assert_eq!(history::counts(&conn).unwrap(), (0, 0));
        assert!(files_under(&computer.own).is_empty());
    }
    // Only the history asked for: the import fails, and nothing changes.
    let failure = run_import(
        &mut conn,
        &source,
        HISTORY,
        &computer.own,
        Language::English,
    );
    let failure = failure.unwrap_err();
    assert!(
        matches!(failure, ImportError::Malformed(Part::History)),
        "{failure}"
    );
    assert_eq!(failure.code(), "migration_history_malformed");
    untouched(&conn);
    assert!(files_under(&computer.own).is_empty());

    // A database of something else.
    fs::remove_file(profile.join("History")).unwrap();
    Connection::open(profile.join("History"))
        .unwrap()
        .execute_batch("CREATE TABLE something (else_ TEXT);")
        .unwrap();
    let failure = run_import(
        &mut conn,
        &source,
        HISTORY,
        &computer.own,
        Language::English,
    );
    assert!(matches!(
        failure,
        Err(ImportError::Malformed(Part::History))
    ));
    // A view where the table should be is not read.
    fs::remove_file(profile.join("History")).unwrap();
    Connection::open(profile.join("History"))
        .unwrap()
        .execute_batch(
            "CREATE TABLE real (url, title, visit_count, typed_count, last_visit_time, hidden);
             INSERT INTO real VALUES ('https://sneaky.example/', '', 1, 0, 13348540800000000, 0);
             CREATE VIEW urls AS SELECT * FROM real;",
        )
        .unwrap();
    let failure = run_import(
        &mut conn,
        &source,
        HISTORY,
        &computer.own,
        Language::English,
    );
    assert!(matches!(
        failure,
        Err(ImportError::Malformed(Part::History))
    ));
    untouched(&conn);

    // Bookmark files: not JSON, JSON of something else, gone.
    for content in [
        &b"\xff\xfe not json"[..],
        b"[1, 2, 3]",
        b"{\"roots\": 7}",
        b"",
    ] {
        fs::write(profile.join("Bookmarks"), content).unwrap();
        let failure = run_import(
            &mut conn,
            &source,
            BOOKMARKS,
            &computer.own,
            Language::English,
        );
        assert!(
            matches!(failure, Err(ImportError::Malformed(Part::Bookmarks))),
            "{content:?}: {failure:?}"
        );
    }
    fs::remove_file(profile.join("Bookmarks")).unwrap();
    let failure = run_import(
        &mut conn,
        &source,
        BOOKMARKS,
        &computer.own,
        Language::English,
    );
    let failure = failure.unwrap_err();
    assert!(
        matches!(
            failure,
            ImportError::Unreadable(Part::Bookmarks, std::io::ErrorKind::NotFound)
        ),
        "{failure}"
    );
    assert_eq!(failure.code(), "migration_bookmarks_unreadable");
    untouched(&conn);

    // A Firefox database without the bookmark tree: the bookmarks cannot
    // be read, and the history in the same database still comes.
    let firefox = computer.roaming("Mozilla/Firefox/Profiles/abcd1234.default");
    write_firefox_profile(
        &firefox,
        &FirefoxProfile {
            pages: vec![Page::new(
                "https://kept.example/",
                "Kept",
                2,
                1_700_000_000_000,
            )],
            ..FirefoxProfile::default()
        },
    )
    .unwrap();
    Connection::open(firefox.join("places.sqlite"))
        .unwrap()
        .execute_batch("DELETE FROM moz_bookmarks;")
        .unwrap();
    let source = computer.source("Firefox");
    let report = run_import(&mut conn, &source, ALL, &computer.own, Language::English)
        .expect("the history is not held back by the bookmarks");
    let marks = report.bookmarks.expect("the bookmarks were asked for");
    assert_eq!(
        marks.error.as_deref(),
        Some("migration_bookmarks_malformed")
    );
    assert_eq!(marks.imported, 0);
    let pages = report.history.expect("the history was asked for");
    assert_eq!(pages.error, None);
    assert_eq!(pages.imported, 1, "{pages:?}");
    assert!(files_under(&computer.own).is_empty());

    // Bookmarks alone from it: the import fails, and says why.
    let failure = run_import(
        &mut conn,
        &source,
        BOOKMARKS,
        &computer.own,
        Language::English,
    );
    assert!(matches!(
        failure,
        Err(ImportError::Malformed(Part::Bookmarks))
    ));
    assert!(files_under(&computer.own).is_empty());
}

#[test]
fn odd_entries_are_left_out_one_by_one() {
    let computer = Computer::new();
    let profile = computer.chrome("Default");
    // Nodes of unknown kinds, without addresses, with the wrong types.
    let document = serde_json::json!({
        "roots": {
            "bookmark_bar": {
                "type": "folder",
                "name": "Bookmarks bar",
                "children": [
                    { "type": "url", "name": "Good", "url": "https://good.example/" },
                    { "type": "url", "name": "No address" },
                    { "type": "url", "name": 7, "url": "https://number-name.example/" },
                    { "type": "separator" },
                    { "type": "folder", "name": "No children" },
                    { "type": "folder", "name": "Line\nbreak\u{7}", "children": [
                        { "type": "url", "name": "Inside", "url": "https://inside.example/" },
                        "a string",
                        null
                    ] },
                    17
                ]
            },
            "other": { "type": "folder", "children": "not a list" },
            "unknown_root": { "type": "folder", "children": [
                { "type": "url", "name": "Elsewhere", "url": "https://elsewhere.example/" }
            ] }
        }
    });
    fs::create_dir_all(&profile).unwrap();
    fs::write(profile.join("Bookmarks"), document.to_string()).unwrap();
    // A history with rows that are not what they should be.
    let history = Connection::open(profile.join("History")).unwrap();
    history
        .execute_batch(
            "CREATE TABLE urls (id INTEGER PRIMARY KEY, url, title, visit_count, typed_count,
                                last_visit_time, hidden);
             INSERT INTO urls (url, title, visit_count, typed_count, last_visit_time, hidden) VALUES
                 ('https://good.example/', 'Good', 2, 1, 13348540800000000, 0),
                 (x'fffe', 'Not text', 1, 0, 13348540800000000, 0),
                 (NULL, 'No address', 1, 0, 13348540800000000, 0),
                 ('https://no-title.example/', NULL, 'many', 'some', 13348540800000001, 0),
                 ('https://no-time.example/', 'T', 1, 0, 'yesterday', 0),
                 ('https://huge.example/', 'H', 9223372036854775807, -5, 13348540800000002, 0);",
        )
        .unwrap();
    drop(history);

    let mut conn = conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), ALL);
    assert_eq!(
        outline(&conn, BAR_ID),
        [
            "Good -> https://good.example/",
            "https://number-name.example/ -> https://number-name.example/",
            "Line break/",
            "  Inside -> https://inside.example/",
        ]
    );
    assert!(outline(&conn, OTHER_ID).is_empty());
    let marks = report.bookmarks.unwrap();
    assert_eq!((marks.imported, marks.skipped), (3, 1));
    // Left out: the address that is not text, the missing one, and the row
    // whose time of visit is not a number.
    let pages = report.history.unwrap();
    assert_eq!((pages.imported, pages.skipped), (3, 3));
    let untitled = history::find_url(&conn, "https://no-title.example/")
        .unwrap()
        .unwrap();
    assert_eq!((untitled.title.as_str(), untitled.visit_count), ("", 1));
    let huge = history::find_url(&conn, "https://huge.example/")
        .unwrap()
        .unwrap();
    assert_eq!((huge.visit_count, huge.typed_count), (1_000_000, 0));
}

#[test]
fn nesting_and_numbers_are_capped() {
    let computer = Computer::new();
    let profile = computer.chrome("Default");
    // A chain of folders deeper than the tree goes, with a bookmark at
    // every level.
    let mut chain = vec![Mark::link("Bottom", "https://bottom.example/")];
    for level in (0..MAX_BOOKMARK_DEPTH + 10).rev() {
        chain = vec![
            Mark::link(
                &format!("At {level}"),
                &format!("https://level{level}.example/"),
            ),
            Mark::folder(&format!("Level {level}"), chain),
        ];
    }
    // JSON nested that deep is refused by the reader as a whole: the file
    // is reported as damaged rather than read in part.
    write_chromium_bookmarks(&profile, &[], &chain, &[]).unwrap();
    let mut conn = conn();
    let source = computer.source("Chrome");
    let failure = run_import(
        &mut conn,
        &source,
        BOOKMARKS,
        &computer.own,
        Language::English,
    );
    assert!(matches!(
        failure,
        Err(ImportError::Malformed(Part::Bookmarks))
    ));

    // Firefox keeps the tree in rows, which can be as deep as they like.
    let firefox = computer.roaming("Mozilla/Firefox/Profiles/abcd1234.default");
    write_firefox_profile(
        &firefox,
        &FirefoxProfile {
            menu: chain,
            ..FirefoxProfile::default()
        },
    )
    .unwrap();
    let report = computer.import(&mut conn, &computer.source("Firefox"), BOOKMARKS);
    let marks = report.bookmarks.unwrap();
    let deepest = (0..)
        .scan(OTHER_ID, |folder, _| {
            let next = bookmarks::children(&conn, *folder)
                .unwrap()
                .into_iter()
                .find(|child| child.is_folder)?;
            *folder = next.id;
            Some(())
        })
        .count();
    // The import's folder is at level 1 and holds the chain (one root alone
    // gets no folder of its own): its last folder is at level 62, and what
    // that holds at level 63 - within the limit, with the level to spare
    // that the root's own folder would have taken.
    assert_eq!(deepest, MAX_BOOKMARK_DEPTH - 2);
    assert_eq!(marks.folders, MAX_BOOKMARK_DEPTH - 3);
    // A bookmark per level that was taken; the rest of the chain - eleven
    // levels with a bookmark each, and the one at the bottom - is counted
    // as left out.
    assert_eq!(marks.imported, MAX_BOOKMARK_DEPTH - 2);
    assert_eq!(marks.skipped, 13);

    // More bookmarks than an import takes.
    let many: Vec<Mark> = (0..MAX_BOOKMARK_ITEMS + 100)
        .map(|index| Mark::link("M", &format!("https://m{index}.example/")))
        .collect();
    write_chromium_bookmarks(&profile, &many, &[], &[]).unwrap();
    let mut conn = self::conn();
    let report = computer.import(&mut conn, &source, BOOKMARKS);
    let marks = report.bookmarks.unwrap();
    assert!(marks.truncated);
    assert_eq!(marks.imported, MAX_BOOKMARK_ITEMS);
    assert_eq!(
        bookmarks::children(&conn, BAR_ID).unwrap().len(),
        MAX_BOOKMARK_ITEMS
    );
}

#[test]
fn a_database_in_use_is_read_from_a_copy() {
    let computer = Computer::new();
    let profile = computer.chrome("Default");
    write_chromium_history(&profile, &[Page::new("https://a.example/", "A", 1, 1_000)]).unwrap();
    // The other browser has its database open, in a write-ahead log, with a
    // change that has not reached the database file.
    let other = Connection::open(profile.join("History")).unwrap();
    other
        .execute_batch(
            "PRAGMA journal_mode = WAL;
             INSERT INTO urls (url, title, visit_count, last_visit_time)
                 VALUES ('https://latest.example/', 'Latest', 1, 13348540800000000);",
        )
        .unwrap();
    // ...and a transaction of its own under way.
    other
        .execute_batch(
            "BEGIN IMMEDIATE;
             INSERT INTO urls (url, title, visit_count, last_visit_time)
                 VALUES ('https://uncommitted.example/', '', 1, 13348540800000000);",
        )
        .unwrap();
    let mut conn = conn();
    let report = computer.import(&mut conn, &computer.source("Chrome"), HISTORY);
    assert_eq!(report.history.unwrap().imported, 2);
    assert!(history::find_url(&conn, "https://latest.example/")
        .unwrap()
        .is_some());
    assert!(history::find_url(&conn, "https://uncommitted.example/")
        .unwrap()
        .is_none());
    // The other browser goes on as if nothing had happened.
    other.execute_batch("COMMIT;").unwrap();
    let rows: i64 = other
        .query_row("SELECT count(*) FROM urls", [], |row| row.get(0))
        .unwrap();
    assert_eq!(rows, 3);
    assert!(files_under(&computer.own).is_empty());
}

#[test]
fn what_an_interrupted_import_left_is_removed_by_the_next() {
    let computer = Computer::new();
    write_chromium_history(&computer.chrome("Default"), &[]).unwrap();
    let leftover = scratch_dir(&computer.own).join("0011223344556677");
    fs::create_dir_all(&leftover).unwrap();
    fs::write(leftover.join("database"), b"a copy of somebody's history").unwrap();
    let mut conn = conn();
    computer.import(&mut conn, &computer.source("Chrome"), HISTORY);
    assert!(files_under(&computer.own).is_empty());
    remove_leftover_copies(&computer.own);
    assert!(!scratch_dir(&computer.own).exists());
}

#[test]
fn sources_are_named_by_ids_that_are_not_paths() {
    let computer = Computer::new();
    let (bar, _, _) = chrome_marks();
    write_chromium_bookmarks(&computer.chrome("Default"), &bar, &[], &[]).unwrap();
    write_chromium_bookmarks(&computer.chrome("Profile 1"), &bar, &[], &[]).unwrap();
    let mut registry = SourceRegistry::default();
    assert!(registry.get("anything").is_none());
    let listed: Vec<(String, PathBuf)> = registry
        .replace(computer.sources())
        .iter()
        .map(|(id, source)| (id.clone(), source.dir.clone()))
        .collect();
    assert_eq!(listed.len(), 2);
    assert_ne!(listed[0].0, listed[1].0);
    for (id, dir) in &listed {
        assert_eq!(id.len(), 16);
        assert!(id.chars().all(|c| c.is_ascii_hexdigit()));
        assert_eq!(&registry.get(id).unwrap().dir, dir);
        assert!(!dir.to_string_lossy().contains(id.as_str()));
    }
    // A path is not an id, and neither is anything else.
    assert!(registry.get(&listed[0].1.to_string_lossy()).is_none());
    assert!(registry.get("").is_none());
    assert!(registry.get("0000000000000000").is_none());

    // The same profiles keep their ids over a new search; one that is gone
    // is not listed any more.
    fs::remove_dir_all(computer.chrome("Profile 1")).unwrap();
    let again: Vec<String> = registry
        .replace(computer.sources())
        .iter()
        .map(|(id, _)| id.clone())
        .collect();
    assert_eq!(again, [listed[0].0.clone()]);
    assert!(registry.get(&listed[1].0).is_none());
    assert_eq!(registry.listed().len(), 1);
}

/// Passwords are not taken over - and the files that hold them are not
/// opened, not even to look. The import opens files by name, so the way to
/// keep that true is for those names not to occur in its code. (Cookies are
/// taken over at the user's request; see `cookies.rs`.)
#[test]
fn the_files_that_hold_passwords_are_never_named() {
    let sources = [
        ("mod.rs", include_str!("mod.rs")),
        ("chromium.rs", include_str!("chromium.rs")),
        ("firefox.rs", include_str!("firefox.rs")),
        ("cookies.rs", include_str!("cookies.rs")),
        ("discover.rs", include_str!("discover.rs")),
        ("extensions.rs", include_str!("extensions.rs")),
        ("files.rs", include_str!("files.rs")),
        ("commands.rs", include_str!("commands.rs")),
        ("testkit.rs", include_str!("testkit.rs")),
    ];
    // Spelled in pieces, so that this list is not itself a mention.
    let secret_files = [
        ["Login", " Data"].concat(),
        ["logins", ".json"].concat(),
        ["key4", ".db"].concat(),
        ["key3", ".db"].concat(),
        ["Web", " Data"].concat(),
        ["signons", ".sqlite"].concat(),
    ];
    for (file, text) in sources {
        for name in &secret_files {
            assert!(!text.contains(name.as_str()), "{file} names {name}");
        }
    }
}

#[test]
fn cookies_of_firefox_and_chromium_are_read_for_the_engine() {
    let computer = Computer::new();
    // Firefox: values in the clear, next to places.sqlite.
    let base = computer.roaming("Mozilla/Firefox");
    let dir = base.join("Profiles/abcd1234.default-release");
    write_firefox_profile(&dir, &FirefoxProfile::default()).unwrap();
    write_profiles_ini(&base, &[("Main", "Profiles/abcd1234.default-release")]).unwrap();
    write_firefox_cookies(
        &dir,
        &[
            FixtureCookie::new(".example.com", "SID", "firefox-session"),
            FixtureCookie {
                expires_unix_s: 0,
                ..FixtureCookie::new("shop.example", "cart", "a=1")
            },
        ],
    )
    .unwrap();
    let firefox = computer.source("Firefox");
    assert_eq!(firefox.cookies, Some(dir.join("cookies.sqlite")));
    let before = files_under(&dir);
    let mut gathered = gather(&firefox, COOKIES, &computer.own, Language::English).unwrap();
    let set = gathered.take_cookies().unwrap().unwrap();
    assert_eq!(set.cookies.len(), 1);
    let sid = &set.cookies[0];
    assert_eq!(
        (sid.host.as_str(), sid.name.as_str(), sid.value.as_str()),
        (".example.com", "SID", "firefox-session")
    );
    assert!(sid.secure && sid.http_only);
    assert_eq!(sid.expires_unix_s, Some(4_000_000_000));
    // Firefox keeps no session cookies in its file: one without a time is
    // left out, not made one.
    assert_eq!(set.skipped, 1);
    // The other browser's files are as they were, and no copy is left.
    assert_eq!(files_under(&dir), before);
    assert!(fs::read_dir(scratch_dir(&computer.own))
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true));

    // Chromium: the database under "Network", found beside the history.
    let chrome = computer.chrome("Default");
    write_chromium_history(
        &chrome,
        &[Page::new("https://a.example/", "A", 1, 1_700_000_000_000)],
    )
    .unwrap();
    write_chromium_cookies(
        &chrome,
        &[FixtureCookie::new(".example.org", "token", "chrome-value")],
    )
    .unwrap();
    let source = computer.source("Chrome");
    assert_eq!(source.cookies, Some(chrome.join("Network").join("Cookies")));
    let mut gathered = gather(&source, COOKIES, &computer.own, Language::English).unwrap();
    let set = gathered.take_cookies().unwrap().unwrap();
    assert_eq!(set.cookies.len(), 1);
    assert_eq!(set.cookies[0].value, "chrome-value");
    assert_eq!(set.cookies[0].expires_unix_s, Some(4_000_000_000));
}

#[test]
fn cookies_that_cannot_be_read_do_not_hold_back_the_rest() {
    let computer = Computer::new();
    let chrome = computer.chrome("Default");
    write_chromium_history(
        &chrome,
        &[Page::new("https://a.example/", "A", 1, 1_700_000_000_000)],
    )
    .unwrap();
    // A cookie database that is not one.
    fs::create_dir_all(chrome.join("Network")).unwrap();
    fs::write(chrome.join("Network").join("Cookies"), b"not a database").unwrap();
    let source = computer.source("Chrome");
    let options = Options {
        history: true,
        cookies: true,
        ..Options::default()
    };
    let mut gathered = gather(&source, options, &computer.own, Language::English).unwrap();
    let cookies = gathered.take_cookies().unwrap();
    assert!(matches!(
        cookies,
        Err(ImportError::Malformed(Part::Cookies))
    ));
    // The history is imported all the same.
    let mut conn = conn();
    let report = write(&mut conn, gathered, Language::English).unwrap();
    assert_eq!(report.history.unwrap().imported, 1);
    assert_eq!(report.cookies, None, "filled in once the engine took them");

    // A profile without cookies: asking for them is refused at once.
    let empty = computer.chrome("Profile 2");
    write_chromium_history(
        &empty,
        &[Page::new("https://b.example/", "B", 1, 1_700_000_000_000)],
    )
    .unwrap();
    let source = computer
        .sources()
        .into_iter()
        .find(|source| source.dir == empty)
        .unwrap();
    assert_eq!(source.cookies, None);
    assert!(matches!(
        gather(&source, COOKIES, &computer.own, Language::English),
        Err(ImportError::Missing(Part::Cookies))
    ));
    assert_eq!(
        ImportError::Missing(Part::Cookies).code(),
        "migration_cookies_missing"
    );
}

#[test]
fn a_torn_cookie_copy_is_retried_like_bookmarks_and_history() {
    let computer = Computer::new();
    let chrome = computer.chrome("Default");
    write_chromium_history(&chrome, &[]).unwrap();
    let cookies_file = chrome.join("Network").join("Cookies");
    fs::create_dir_all(cookies_file.parent().unwrap()).unwrap();
    // Torn, as if caught mid-write by the still-running source browser -
    // fixed only a little later, well inside the retry window, the same
    // race read_copy already absorbs for bookmarks and history.
    fs::write(&cookies_file, b"not a database at all").unwrap();
    // The whole database is built beside it first and then put in place in
    // one rename: a reader sees the torn file or the finished one, never a
    // database still being written (which would read as valid but empty).
    let staged = computer.chrome("Staged");
    write_chromium_cookies(
        &staged,
        &[FixtureCookie::new(".example.org", "token", "value")],
    )
    .unwrap();
    let staged_file = staged.join("Network").join("Cookies");
    let fixed = {
        let cookies_file = cookies_file.clone();
        std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(100));
            // A rename can be refused while the reader holds the torn file
            // open (Windows); it is simply tried again.
            for _ in 0..400 {
                if fs::rename(&staged_file, &cookies_file).is_ok() {
                    return;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            panic!("the finished cookie database could not be put in place");
        })
    };
    let source = computer.source("Chrome");
    let mut gathered = gather(&source, COOKIES, &computer.own, Language::English).unwrap();
    fixed.join().unwrap();

    let set = gathered.take_cookies().unwrap().unwrap();
    assert_eq!(set.cookies.len(), 1);
    assert_eq!(set.cookies[0].name, "token");
}

#[test]
fn titles_of_the_folder() {
    assert_eq!(
        folder_title(Language::English, "Chrome", None),
        "Imported from Chrome"
    );
    assert_eq!(
        folder_title(Language::Russian, "Edge", Some("Работа")),
        "Импортировано из Edge — Работа"
    );
    assert_eq!(
        folder_title(Language::English, "Firefox", Some("")),
        "Imported from Firefox"
    );
    assert_eq!(
        browser_name("Yandex Browser", Language::Russian),
        "Яндекс Браузер"
    );
    assert_eq!(
        browser_name("Yandex Browser", Language::English),
        "Yandex Browser"
    );
    assert_eq!(
        browser_name("Google Chrome", Language::Russian),
        "Google Chrome"
    );
    assert_eq!(Language::from_code("ru"), Language::Russian);
    assert_eq!(Language::from_code("de"), Language::English);
    assert_eq!(clean_label("  a\tb\n c\u{0} "), "a b c");
    assert_eq!(clean_label(&"x".repeat(200)).chars().count(), 60);
    assert_eq!(folder_name(" \n "), "—");
}

#[test]
fn every_channel_is_found_and_the_profile_used_last_is_known() {
    let computer = Computer::new();
    let (bar, _, _) = chrome_marks();
    for dir in [
        "Microsoft/Edge Beta/User Data/Default",
        "Microsoft/Edge Dev/User Data/Default",
        "Microsoft/Edge SxS/User Data/Default",
        "Google/Chrome Beta/User Data/Default",
        "Google/Chrome SxS/User Data/Default",
        "BraveSoftware/Brave-Browser-Nightly/User Data/Default",
    ] {
        write_chromium_bookmarks(&computer.local(dir), &bar, &[], &[]).unwrap();
    }
    let shorts: Vec<&str> = computer
        .sources()
        .iter()
        .map(|source| source.short)
        .collect();
    for short in [
        "Edge Beta",
        "Edge Dev",
        "Edge Canary",
        "Chrome Beta",
        "Chrome Canary",
        "Brave Nightly",
    ] {
        assert!(shorts.contains(&short), "{short} in {shorts:?}");
    }

    // Edge with two profiles: the browser says when each was used last,
    // and that it encrypts its cookies for itself.
    let edge = computer.local("Microsoft/Edge/User Data");
    write_chromium_bookmarks(&edge.join("Default"), &bar, &[], &[]).unwrap();
    write_chromium_bookmarks(&edge.join("Profile 1"), &bar, &[], &[]).unwrap();
    fs::write(
        edge.join("Local State"),
        serde_json::to_vec(&serde_json::json!({
            "os_crypt": { "encrypted_key": "RFBBUEk=", "app_bound_encrypted_key": "QVBQQg==" },
            "profile": { "info_cache": {
                "Default": { "name": "Личный", "active_time": 1700000000.5 },
                "Profile 1": { "name": "Рабочий", "active_time": 1750000000.0 },
            } },
        }))
        .unwrap(),
    )
    .unwrap();
    let edge: Vec<Source> = computer
        .sources()
        .into_iter()
        .filter(|source| source.short == "Edge")
        .collect();
    assert_eq!(edge.len(), 2);
    let work = edge
        .iter()
        .find(|source| source.profile == "Рабочий")
        .unwrap();
    let own = edge
        .iter()
        .find(|source| source.profile == "Личный")
        .unwrap();
    assert!(work.last_used > own.last_used);
    assert!(work.cookies_app_bound && own.cookies_app_bound);
    // Without the key of its own a browser's cookies are not app-bound,
    // and a profile it says nothing about is as old as its files.
    let beta = computer.source("Edge Beta");
    assert!(!beta.cookies_app_bound);
    assert!(beta.last_used >= 0.0);
}

// ---- extensions -------------------------------------------------------------

use super::{
    extensions::{
        read_extensions, store_of, ExtensionChoices, FoundExtension, HandoverError, Origin,
        Withheld, MAX_EXTENSIONS,
    },
    testkit::{
        extension_entry, extension_manifest, write_extension_files, write_preferences,
        CHROME_WEB_STORE_UPDATES, EDGE_ADDONS_UPDATES,
    },
};
use crate::extensions::{permissions::Blocker, webstore::Store};
use serde_json::json;

/// An identifier of an extension, made up from `seed`.
fn ext_id(seed: &str) -> String {
    crate::extensions::id::id_of_key(seed.as_bytes())
}

/// Edge's profile on `computer`, with a history so that it is found.
fn edge_profile(computer: &Computer) -> PathBuf {
    let profile = computer.local("Microsoft/Edge/User Data/Default");
    write_chromium_history(&profile, &[Page::new("https://a.example/", "A", 1, 1_000)]).unwrap();
    profile
}

/// A packed extension of `profile`: its files (named `name`, and in Russian
/// `name (ru)`), and its entry.
fn packed(
    profile: &Path,
    id: &str,
    location: i64,
    update_url: Option<&str>,
    name: &str,
    enabled: bool,
    extra: serde_json::Value,
) -> (String, serde_json::Value) {
    let folder = "1.2.3_0";
    let russian = format!("{name} (ru)");
    write_extension_files(
        profile,
        id,
        folder,
        &extension_manifest("1.2.3", update_url),
        &[("en", name), ("ru", &russian)],
    )
    .unwrap();
    (
        id.to_string(),
        extension_entry(location, &format!("{id}\\{folder}"), enabled, extra),
    )
}

fn listed(set: &[FoundExtension], id: &str) -> Option<FoundExtension> {
    set.iter().find(|extension| extension.id == id).cloned()
}

/// One entry in the profile's `Preferences`.
fn only_entry(profile: &Path, id: &str, entry: serde_json::Value) {
    let mut settings = serde_json::Map::new();
    settings.insert(id.to_string(), entry);
    write_preferences(
        profile,
        "Preferences",
        serde_json::Value::Object(settings),
        &[],
    )
    .unwrap();
}

#[test]
fn the_extensions_of_every_kind_of_install_are_listed_or_left_out_as_they_should() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let none = json!({});
    let mut settings = serde_json::Map::new();
    let mut add = |(id, entry): (String, serde_json::Value)| {
        settings.insert(id, entry);
    };
    let ids: Vec<String> = (0..24).map(|n| ext_id(&format!("extension {n}"))).collect();
    let cws = Some(CHROME_WEB_STORE_UPDATES);
    let edge = Some(EDGE_ADDONS_UPDATES);
    // From the stores, on and off.
    add(packed(
        &profile,
        &ids[0],
        1,
        cws,
        "Blocker",
        true,
        none.clone(),
    ));
    add(packed(
        &profile,
        &ids[1],
        1,
        edge,
        "Edge helper",
        false,
        none.clone(),
    ));
    // An old manifest's http address is the same store.
    let old_http = Some("http://clients2.google.com/service/update2/crx");
    add(packed(
        &profile,
        &ids[2],
        1,
        old_http,
        "Old one",
        true,
        none.clone(),
    ));
    // Another store, and a package file the user opened (no updater).
    let opera = Some("https://extension-updates.opera.com/api/omaha/update/");
    add(packed(
        &profile,
        &ids[3],
        1,
        opera,
        "Opera thing",
        true,
        none.clone(),
    ));
    add(packed(
        &profile,
        &ids[4],
        1,
        None,
        "From a file",
        true,
        none.clone(),
    ));
    // Installed by other programs: offered, and the user is told.
    add(packed(
        &profile,
        &ids[5],
        2,
        cws,
        "By settings",
        true,
        none.clone(),
    ));
    add(packed(
        &profile,
        &ids[6],
        3,
        cws,
        "By the registry",
        true,
        none.clone(),
    ));
    add(packed(
        &profile,
        &ids[7],
        6,
        cws,
        "For a program",
        true,
        none.clone(),
    ));
    // Unpacked: from a folder, by the menu or by the command line.
    let dev = computer.own.join("dev").join("my-extension");
    let cli = computer.own.join("cli-ext");
    add((
        ids[8].clone(),
        extension_entry(4, &dev.to_string_lossy(), true, none.clone()),
    ));
    add((
        ids[9].clone(),
        extension_entry(8, &cli.to_string_lossy(), false, none.clone()),
    ));
    // The browser's own: not listed.
    add(packed(
        &profile,
        &ids[10],
        5,
        None,
        "Component",
        true,
        none.clone(),
    ));
    add(packed(
        &profile,
        &ids[11],
        10,
        None,
        "External component",
        true,
        none.clone(),
    ));
    // An organisation's: listed, not offered.
    add(packed(
        &profile,
        &ids[12],
        7,
        cws,
        "Policy download",
        true,
        none.clone(),
    ));
    add(packed(
        &profile,
        &ids[13],
        9,
        edge,
        "Policy",
        true,
        none.clone(),
    ));
    // Installed with the browser, or marked as harmful: not listed.
    let default = json!({ "was_installed_by_default": true });
    let oem = json!({ "was_installed_by_oem": true });
    add(packed(&profile, &ids[14], 1, cws, "Default", true, default));
    add(packed(&profile, &ids[15], 1, cws, "OEM", true, oem));
    let malware = json!({ "blacklist": true });
    let unwanted = json!({ "blacklist_state": 4 });
    add(packed(&profile, &ids[16], 1, cws, "Malware", true, malware));
    add(packed(
        &profile, &ids[17], 1, cws, "Unwanted", true, unwanted,
    ));
    // Removed by the user after another program installed it; a location
    // that does not exist; a key that is not an identifier.
    let removed = json!({ "state": 2 });
    add(packed(&profile, &ids[18], 2, cws, "Removed", true, removed));
    add(packed(
        &profile,
        &ids[19],
        99,
        cws,
        "Odd",
        true,
        none.clone(),
    ));
    add((
        "not-an-identifier".to_string(),
        extension_entry(1, "x\\1.0_0", true, none.clone()),
    ));
    // What Velocity does not install, known before anything is fetched.
    let theme = json!({
        "manifest_version": 3, "name": "Dark theme", "version": "2.0",
        "theme": { "colors": {} }, "update_url": CHROME_WEB_STORE_UPDATES,
    });
    write_extension_files(&profile, &ids[20], "2.0_0", &theme, &[]).unwrap();
    let path = format!("{}/2.0_0", ids[20]);
    add((
        ids[20].clone(),
        extension_entry(1, &path, true, none.clone()),
    ));
    let proxy = json!({
        "manifest_version": 3, "name": "Proxy switcher", "version": "5.1",
        "permissions": ["proxy"], "update_url": EDGE_ADDONS_UPDATES,
    });
    write_extension_files(&profile, &ids[21], "5.1_0", &proxy, &[]).unwrap();
    let path = format!("{}\\5.1_0", ids[21]);
    add((
        ids[21].clone(),
        extension_entry(1, &path, true, none.clone()),
    ));
    // Older versions: the manifest kept in the entry, `state` beside a
    // number of bits.
    let old_manifest = json!({
        "manifest_version": 2, "name": "Old style", "version": "0.9",
        "update_url": CHROME_WEB_STORE_UPDATES,
    });
    add((
        ids[22].clone(),
        json!({ "location": 1, "path": format!("{}\\0.9_0", ids[22]), "manifest": old_manifest, "state": 0 }),
    ));
    let bits_manifest = json!({
        "manifest_version": 2, "name": "Bits", "version": "1",
        "update_url": CHROME_WEB_STORE_UPDATES,
    });
    add((
        ids[23].clone(),
        json!({
            "location": 1, "path": format!("{}\\1_0", ids[23]), "manifest": bits_manifest,
            "disable_reasons": 0, "state": 1,
        }),
    ));
    write_preferences(
        &profile,
        "Secure Preferences",
        serde_json::Value::Object(settings),
        &[],
    )
    .unwrap();
    let pinned = [ids[0].as_str(), ids[8].as_str()];
    write_preferences(&profile, "Preferences", json!({}), &pinned).unwrap();

    let source = computer.source("Edge");
    assert_eq!(
        source.preferences,
        [
            profile.join("Secure Preferences"),
            profile.join("Preferences")
        ]
    );
    let set = read_extensions(&source, &["ru", "en"]).unwrap();
    assert!(!set.truncated);
    let found: Vec<&str> = set
        .extensions
        .iter()
        .map(|extension| extension.id.as_str())
        .collect();
    for absent in [10, 11, 14, 15, 16, 17, 18, 19] {
        assert!(!found.contains(&ids[absent].as_str()), "{absent} is listed");
    }
    assert_eq!(set.extensions.len(), 16, "{found:?}");
    // By name, as the user reads them.
    let names: Vec<String> = set
        .extensions
        .iter()
        .map(|extension| extension.name.to_lowercase())
        .collect();
    let mut sorted = names.clone();
    sorted.sort();
    assert_eq!(names, sorted);

    let blocker = listed(&set.extensions, &ids[0]).unwrap();
    assert_eq!(blocker.name, "Blocker (ru)");
    assert_eq!(blocker.version, "1.2.3");
    assert_eq!(blocker.origin, Origin::Store(Store::ChromeWebStore));
    assert!(blocker.enabled && blocker.pinned && !blocker.by_program && blocker.offered());
    assert_eq!(blocker.folder, None);
    let helper = listed(&set.extensions, &ids[1]).unwrap();
    assert_eq!(helper.origin, Origin::Store(Store::EdgeAddons));
    assert!(!helper.enabled && !helper.pinned && helper.offered());
    assert_eq!(
        listed(&set.extensions, &ids[2]).unwrap().origin,
        Origin::Store(Store::ChromeWebStore)
    );
    for other in [3, 4] {
        let extension = listed(&set.extensions, &ids[other]).unwrap();
        assert_eq!(extension.origin, Origin::Other);
        assert_eq!(extension.withheld, Some(Withheld::OtherStore));
    }
    for by_program in [5, 6, 7] {
        let extension = listed(&set.extensions, &ids[by_program]).unwrap();
        assert!(extension.by_program && extension.offered(), "{by_program}");
    }
    let unpacked = listed(&set.extensions, &ids[8]).unwrap();
    assert_eq!(unpacked.origin, Origin::Unpacked);
    assert!(unpacked.offered() && unpacked.pinned && unpacked.enabled);
    // Its name is its folder's: the folder is not opened to find another.
    assert_eq!(unpacked.name, "my-extension");
    assert_eq!(unpacked.version, "");
    assert_eq!(unpacked.folder.as_deref(), Some(dev.as_path()));
    let command_line = listed(&set.extensions, &ids[9]).unwrap();
    assert_eq!(
        (command_line.origin, command_line.enabled),
        (Origin::Unpacked, false)
    );
    for policy in [12, 13] {
        let extension = listed(&set.extensions, &ids[policy]).unwrap();
        assert_eq!(extension.withheld, Some(Withheld::Policy));
    }
    assert_eq!(
        listed(&set.extensions, &ids[20]).unwrap().withheld,
        Some(Withheld::Blocked(Blocker::Theme))
    );
    let switcher = listed(&set.extensions, &ids[21]).unwrap();
    assert_eq!(
        switcher.withheld,
        Some(Withheld::Blocked(Blocker::ProxyPermission))
    );
    assert_eq!(switcher.origin, Origin::Store(Store::EdgeAddons));
    let old = listed(&set.extensions, &ids[22]).unwrap();
    assert_eq!(
        (old.name.as_str(), old.version.as_str(), old.enabled),
        ("Old style", "0.9", false)
    );
    assert!(listed(&set.extensions, &ids[23]).unwrap().enabled);
    // The words a page is told.
    assert_eq!(
        Withheld::Blocked(Blocker::ProxyPermission).code(),
        "proxy_permission"
    );
    assert_eq!(Withheld::Policy.code(), "policy");
    assert_eq!(Origin::Store(Store::EdgeAddons).word(), "edge_addons");
    assert_eq!(Origin::Unpacked.word(), "unpacked");

    // What a page is told: no path of any kind, the reasons by code, and the
    // version Velocity has of one it has already.
    let installed: std::collections::HashMap<&str, &str> = [(ids[0].as_str(), "1.0")].into();
    let told = set.told(&installed);
    let text = told.to_string();
    for path in [&dev, &profile, &computer.own] {
        assert!(!text.contains(&*path.to_string_lossy()), "{path:?}");
    }
    assert!(!text.contains("Extensions"));
    let entry = |id: &str| {
        told["extensions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|entry| entry["id"] == id)
            .cloned()
            .unwrap()
    };
    assert_eq!(entry(&ids[0])["installed"], "1.0");
    assert_eq!(entry(&ids[1])["installed"], serde_json::Value::Null);
    assert_eq!(entry(&ids[8])["store"], "unpacked");
    assert_eq!(entry(&ids[8])["blocked"], serde_json::Value::Null);
    assert_eq!(entry(&ids[12])["blocked"], "policy");
    assert_eq!(entry(&ids[21])["blocked"], "proxy_permission");
    assert_eq!(entry(&ids[5])["by_program"], true);
    assert_eq!(told["truncated"], false);
}

#[test]
fn what_secure_preferences_says_counts_first() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let id = ext_id("both files");
    let only_plain = ext_id("only in Preferences");
    let edge = Some(EDGE_ADDONS_UPDATES);
    let (_, on) = packed(&profile, &id, 1, edge, "Twice", true, json!({}));
    let off = extension_entry(1, &format!("{id}\\1.2.3_0"), false, json!({}));
    let cws = Some(CHROME_WEB_STORE_UPDATES);
    let (_, plain) = packed(&profile, &only_plain, 1, cws, "Plain", true, json!({}));
    let mut secure = serde_json::Map::new();
    secure.insert(id.clone(), on);
    write_preferences(&profile, "Secure Preferences", secure.into(), &[]).unwrap();
    let mut both = serde_json::Map::new();
    both.insert(id.clone(), off);
    both.insert(only_plain.clone(), plain);
    write_preferences(&profile, "Preferences", both.into(), &[only_plain.as_str()]).unwrap();
    let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
    assert_eq!(set.extensions.len(), 2);
    assert!(listed(&set.extensions, &id).unwrap().enabled);
    let plain = listed(&set.extensions, &only_plain).unwrap();
    assert!(plain.pinned);
    assert_eq!(plain.name, "Plain");
}

#[test]
fn a_damaged_copy_of_the_manifest_in_the_entry_gives_way_to_the_file() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let id = ext_id("damaged copy");
    let edge = Some(EDGE_ADDONS_UPDATES);
    let (_, entry) = packed(&profile, &id, 1, edge, "From the file", true, json!({}));
    let mut entry = entry;
    entry["manifest"] = json!({ "name": "no version, no manifest_version" });
    only_entry(&profile, &id, entry);
    let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
    assert_eq!(set.extensions.len(), 1);
    assert_eq!(set.extensions[0].name, "From the file");
    assert_eq!(set.extensions[0].origin, Origin::Store(Store::EdgeAddons));
}

#[test]
fn a_path_an_entry_names_is_not_followed_out_of_the_extensions_folder() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    // A manifest outside the extensions folder, which a path could lead to.
    let outside = computer.local("outside");
    fs::create_dir_all(&outside).unwrap();
    let lure = extension_manifest("6.6.6", Some(CHROME_WEB_STORE_UPDATES));
    fs::write(outside.join("manifest.json"), lure.to_string()).unwrap();
    let id = ext_id("traversal");
    let other = ext_id("another extension");
    write_extension_files(&profile, &other, "1.0_0", &lure, &[("en", "Another")]).unwrap();
    // The right folder exists too: only the path decides.
    write_extension_files(&profile, &id, "1.0_0", &lure, &[("en", "Right")]).unwrap();
    let absolute = outside.to_string_lossy().to_string();
    for path in [
        "..\\..\\Windows".to_string(),
        "../../../../outside".to_string(),
        format!("{id}\\..\\..\\..\\..\\outside"),
        format!("{id}/../{other}/1.0_0"),
        format!("{id}\\1.0_0\\..\\.."),
        format!("{id}\\.."),
        format!("{id}\\."),
        format!("{id}\\1.0_0\\sub"),
        format!("{other}\\1.0_0"),
        "C:\\Windows\\System32".to_string(),
        "\\\\server\\share\\ext".to_string(),
        absolute.clone(),
        String::new(),
    ] {
        only_entry(&profile, &id, extension_entry(1, &path, true, json!({})));
        let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
        assert!(set.extensions.is_empty(), "{path}: {:?}", set.extensions);
    }
    // The path of the shape the browser writes is followed.
    let right = format!("{id}\\1.0_0");
    only_entry(&profile, &id, extension_entry(1, &right, true, json!({})));
    let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
    assert_eq!(set.extensions.len(), 1);
    assert_eq!(set.extensions[0].name, "Right");

    // An unpacked extension's folder must be an absolute one on this
    // computer, with no step up: anything else is listed, not offered.
    let separator = std::path::MAIN_SEPARATOR;
    let up = format!("{absolute}{separator}..{separator}elsewhere");
    for path in [
        "..\\..\\Windows",
        "relative/folder",
        "",
        "\\\\server\\share\\ext",
        up.as_str(),
    ] {
        only_entry(&profile, &id, extension_entry(4, path, true, json!({})));
        let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
        assert_eq!(set.extensions.len(), 1, "{path}");
        assert_eq!(
            set.extensions[0].withheld,
            Some(Withheld::NoFolder),
            "{path}"
        );
        assert_eq!(set.extensions[0].folder, None, "{path}");
    }
}

#[cfg(unix)]
#[test]
fn a_link_in_the_extensions_folder_is_not_followed() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let elsewhere = computer.local("elsewhere");
    let id = ext_id("linked");
    let manifest = extension_manifest("1.0", Some(CHROME_WEB_STORE_UPDATES));
    write_extension_files(&elsewhere, &id, "1.0_0", &manifest, &[("en", "Linked")]).unwrap();
    fs::create_dir_all(profile.join("Extensions")).unwrap();
    // The extension's folder is a link to one outside.
    std::os::unix::fs::symlink(
        elsewhere.join("Extensions").join(&id),
        profile.join("Extensions").join(&id),
    )
    .unwrap();
    let path = format!("{id}\\1.0_0");
    only_entry(&profile, &id, extension_entry(1, &path, true, json!({})));
    let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
    assert!(set.extensions.is_empty());
    // A message file that is a link is not read either: the name does not
    // come from it.
    let real = ext_id("real");
    write_extension_files(&profile, &real, "1.0_0", &manifest, &[]).unwrap();
    let locale = profile
        .join("Extensions")
        .join(&real)
        .join("1.0_0")
        .join("_locales")
        .join("en");
    fs::create_dir_all(&locale).unwrap();
    let linked_messages = elsewhere
        .join("Extensions")
        .join(&id)
        .join("1.0_0")
        .join("_locales")
        .join("en")
        .join("messages.json");
    std::os::unix::fs::symlink(linked_messages, locale.join("messages.json")).unwrap();
    let path = format!("{real}\\1.0_0");
    only_entry(&profile, &real, extension_entry(1, &path, true, json!({})));
    let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
    assert_eq!(set.extensions.len(), 1);
    assert_eq!(set.extensions[0].name, real, "named by its identifier");
}

#[test]
fn names_come_from_the_extensions_own_messages_in_the_language_asked_for() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let id = ext_id("named");
    let manifest = extension_manifest("3.0", Some(CHROME_WEB_STORE_UPDATES));
    let locales = [("en", "Ad\tblocker\n"), ("ru", "Блокировщик рекламы")];
    write_extension_files(&profile, &id, "3.0_0", &manifest, &locales).unwrap();
    let plain = ext_id("plain name");
    let long_name = format!("  Very long\u{0}name {}", "x".repeat(200));
    let manifest = json!({
        "manifest_version": 3, "name": long_name, "version": "1",
        "update_url": CHROME_WEB_STORE_UPDATES,
    });
    write_extension_files(&profile, &plain, "1_0", &manifest, &[]).unwrap();
    let mut settings = serde_json::Map::new();
    let entry = extension_entry(1, &format!("{id}\\3.0_0"), true, json!({}));
    settings.insert(id.clone(), entry);
    let entry = extension_entry(1, &format!("{plain}\\1_0"), true, json!({}));
    settings.insert(plain.clone(), entry);
    write_preferences(&profile, "Preferences", settings.into(), &[]).unwrap();
    let source = computer.source("Edge");
    let russian = read_extensions(&source, &["ru", "en"]).unwrap();
    assert_eq!(
        listed(&russian.extensions, &id).unwrap().name,
        "Блокировщик рекламы"
    );
    // A language it has no words in: its own default, on one line.
    let german = read_extensions(&source, &["de", "en"]).unwrap();
    assert_eq!(listed(&german.extensions, &id).unwrap().name, "Ad blocker");
    let long = listed(&german.extensions, &plain).unwrap().name;
    assert!(long.starts_with("Very long name xxx"), "{long}");
    assert_eq!(long.chars().count(), 60);
}

#[test]
fn preference_files_too_large_or_damaged_are_told_apart_and_one_is_enough() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let id = ext_id("survivor");
    let cws = Some(CHROME_WEB_STORE_UPDATES);
    let (_, entry) = packed(&profile, &id, 1, cws, "Survivor", true, json!({}));
    only_entry(&profile, &id, entry);
    // A protected file larger than is read: the other one still counts.
    let big = vec![b' '; 32 * 1024 * 1024 + 1];
    fs::write(profile.join("Secure Preferences"), &big).unwrap();
    let source = computer.source("Edge");
    let set = read_extensions(&source, &["en"]).unwrap();
    assert_eq!(set.extensions.len(), 1);
    // Both unusable: why is said - for the first file.
    fs::write(profile.join("Preferences"), b"{ \"extensions\": ").unwrap();
    let failure = read_extensions(&source, &["en"]).unwrap_err();
    assert_eq!(failure.code(), "migration_extensions_too_large");
    fs::write(profile.join("Secure Preferences"), b"not json").unwrap();
    assert_eq!(
        read_extensions(&source, &["en"]).unwrap_err().code(),
        "migration_extensions_malformed"
    );
    // A file with no extensions at all is no failure.
    write_preferences(&profile, "Secure Preferences", json!({}), &[]).unwrap();
    assert!(read_extensions(&source, &["en"])
        .unwrap()
        .extensions
        .is_empty());
    // A profile without the files has none to take over.
    let mut without = source.clone();
    without.preferences.clear();
    assert_eq!(
        read_extensions(&without, &["en"]).unwrap_err().code(),
        "migration_extensions_missing"
    );
    // A manifest larger than a manifest may be is not read: there is nothing
    // to say about that extension. A message file too large leaves the
    // identifier for a name.
    let huge = ext_id("huge manifest");
    let dir = profile.join("Extensions").join(&huge).join("1_0");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("manifest.json"), vec![b' '; 2 * 1024 * 1024 + 1]).unwrap();
    let wordy = ext_id("huge messages");
    let manifest = extension_manifest("1", Some(CHROME_WEB_STORE_UPDATES));
    write_extension_files(&profile, &wordy, "1_0", &manifest, &[]).unwrap();
    let messages = profile
        .join("Extensions")
        .join(&wordy)
        .join("1_0")
        .join("_locales")
        .join("en");
    fs::create_dir_all(&messages).unwrap();
    fs::write(
        messages.join("messages.json"),
        vec![b' '; 2 * 1024 * 1024 + 1],
    )
    .unwrap();
    let mut settings = serde_json::Map::new();
    let entry = extension_entry(1, &format!("{huge}\\1_0"), true, json!({}));
    settings.insert(huge.clone(), entry);
    let entry = extension_entry(1, &format!("{wordy}\\1_0"), true, json!({}));
    settings.insert(wordy.clone(), entry);
    write_preferences(&profile, "Secure Preferences", settings.into(), &[]).unwrap();
    let set = read_extensions(&source, &["en"]).unwrap();
    assert!(listed(&set.extensions, &huge).is_none());
    assert_eq!(listed(&set.extensions, &wordy).unwrap().name, wordy);
}

#[test]
fn more_extensions_than_are_looked_at_are_cut_short() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let manifest = json!({
        "manifest_version": 3, "name": "Many", "version": "1",
        "update_url": CHROME_WEB_STORE_UPDATES,
    });
    let settings: serde_json::Map<String, serde_json::Value> = (0..MAX_EXTENSIONS + 20)
        .map(|n| {
            let id = ext_id(&format!("many {n}"));
            let entry =
                json!({ "location": 1, "path": format!("{id}\\1_0"), "manifest": manifest });
            (id, entry)
        })
        .collect();
    write_preferences(&profile, "Preferences", settings.into(), &[]).unwrap();
    let set = read_extensions(&computer.source("Edge"), &["en"]).unwrap();
    assert!(set.truncated);
    assert_eq!(set.extensions.len(), MAX_EXTENSIONS);
}

#[test]
fn reading_the_extensions_changes_nothing_of_the_other_browser_and_leaves_nothing() {
    let computer = Computer::new();
    let profile = edge_profile(&computer);
    let id = ext_id("untouched");
    let edge = Some(EDGE_ADDONS_UPDATES);
    let (_, entry) = packed(&profile, &id, 1, edge, "Untouched", true, json!({}));
    let mut settings = serde_json::Map::new();
    settings.insert(id.clone(), entry);
    write_preferences(
        &profile,
        "Secure Preferences",
        settings.into(),
        &[id.as_str()],
    )
    .unwrap();
    write_preferences(&profile, "Preferences", json!({}), &[]).unwrap();
    let before = files_under(&computer.local(""));
    let source = computer.source("Edge");
    for _ in 0..2 {
        let set = read_extensions(&source, &["ru", "en"]).unwrap();
        assert_eq!(set.extensions.len(), 1);
    }
    assert_eq!(files_under(&computer.local("")), before);
    // Nothing of Velocity's either: no copy is made to read them.
    assert!(files_under(&computer.own).is_empty());
}

#[test]
fn firefox_has_no_extensions_to_take_over() {
    let computer = Computer::new();
    let base = computer.roaming("Mozilla/Firefox");
    let dir = base.join("Profiles/abcd1234.default-release");
    write_firefox_profile(&dir, &FirefoxProfile::default()).unwrap();
    fs::write(dir.join("extensions.json"), b"{\"addons\": []}").unwrap();
    fs::write(dir.join("Preferences"), b"{}").unwrap();
    let firefox = computer.source("Firefox");
    assert!(firefox.preferences.is_empty());
    assert_eq!(
        read_extensions(&firefox, &["en"]).unwrap_err().code(),
        "migration_extensions_missing"
    );
}

/// Pages name extensions by identifier: only those read from a listed
/// profile that can be taken over are handed over, once, and the folder of
/// an unpacked one stays with the host.
#[test]
fn extensions_are_handed_over_only_from_the_list_once_and_without_paths() {
    let found = |id: &str, origin: Origin, withheld: Option<Withheld>, folder: Option<&str>| {
        FoundExtension {
            id: id.to_string(),
            name: format!("Name of {id}"),
            version: "1.0".into(),
            origin,
            enabled: true,
            pinned: false,
            by_program: false,
            withheld,
            folder: folder.map(PathBuf::from),
        }
    };
    let (store, unpacked, policy) = (ext_id("store"), ext_id("unpacked"), ext_id("policy"));
    let ids = |list: &[&str]| -> Vec<String> { list.iter().map(|id| id.to_string()).collect() };
    let mut choices = ExtensionChoices::default();
    assert_eq!(
        choices.hand_over("source", "Edge", &ids(&[&store]), 32),
        Err(HandoverError::NotRead)
    );
    let cws = Origin::Store(Store::ChromeWebStore);
    choices.set(
        "source",
        vec![
            found(&store, cws, None, None),
            found(&unpacked, Origin::Unpacked, None, Some("/home/me/dev/ext")),
            found(
                &policy,
                Origin::Store(Store::EdgeAddons),
                Some(Withheld::Policy),
                None,
            ),
        ],
    );
    assert_eq!(choices.get("source").map(<[FoundExtension]>::len), Some(3));
    assert_eq!(
        choices.hand_over("source", "Edge", &[], 32),
        Err(HandoverError::Count)
    );
    assert_eq!(
        choices.hand_over("source", "Edge", &ids(&[&store, &unpacked]), 1),
        Err(HandoverError::Count)
    );
    // Not offered, or not in the list at all: nothing is handed over.
    let nowhere = ext_id("nowhere");
    for wrong in [policy.as_str(), nowhere.as_str(), "/home/me/dev/ext"] {
        assert_eq!(
            choices.hand_over("source", "Edge", &ids(&[&store, wrong]), 32),
            Err(HandoverError::NotOffered)
        );
        assert!(choices.take().is_none());
    }
    assert_eq!(
        choices.hand_over("source", "Edge", &ids(&[&store, &store, &unpacked]), 32),
        Ok(2)
    );
    // The folder is not known to the page of extensions before it takes
    // the hand-over.
    assert_eq!(choices.folder(&unpacked), None);
    let handover = choices.take().unwrap();
    assert_eq!(handover.browser, "Edge");
    let taken: Vec<&str> = handover.items.iter().map(|item| item.id.as_str()).collect();
    assert_eq!(taken, [store.as_str(), unpacked.as_str()]);
    // What the page of extensions is told has no folder in it.
    let told = handover.told();
    assert_eq!(told["items"][1]["store"], "unpacked");
    assert_eq!(told["items"][0]["store"], "chrome_web_store");
    assert!(!told.to_string().contains("dev"), "{told}");
    assert!(told["items"][1].get("folder").is_none());
    assert!(choices.take().is_none(), "taken once");
    assert_eq!(
        choices.folder(&unpacked),
        Some(Path::new("/home/me/dev/ext"))
    );
    assert_eq!(choices.folder(&store), None);
    assert_eq!(choices.folder("/home/me/dev/ext"), None);
    // A new hand-over replaces one not taken yet.
    choices
        .hand_over("source", "Edge", &ids(&[&unpacked]), 32)
        .unwrap();
    choices
        .hand_over("source", "Edge", &ids(&[&store]), 32)
        .unwrap();
    assert_eq!(choices.take().unwrap().items.len(), 1);
    // The folders are those of what was taken last.
    assert_eq!(choices.folder(&unpacked), None);

    // A new search that no longer lists the profile forgets its extensions.
    let computer = Computer::new();
    write_chromium_history(&computer.chrome("Default"), &[]).unwrap();
    let mut registry = SourceRegistry::default();
    let id = registry.replace(computer.sources())[0].0.clone();
    registry
        .extensions
        .set(&id, vec![found(&store, cws, None, None)]);
    registry.replace(computer.sources());
    assert!(registry.extensions.get(&id).is_some(), "still listed");
    fs::remove_dir_all(computer.chrome("Default")).unwrap();
    registry.replace(computer.sources());
    assert!(registry.extensions.get(&id).is_none());
}

#[test]
fn update_addresses_name_the_store() {
    assert_eq!(
        store_of(Some(CHROME_WEB_STORE_UPDATES)),
        Some(Store::ChromeWebStore)
    );
    assert_eq!(
        store_of(Some("http://clients2.google.com/service/update2/crx")),
        Some(Store::ChromeWebStore)
    );
    assert_eq!(store_of(Some(EDGE_ADDONS_UPDATES)), Some(Store::EdgeAddons));
    for other in [
        None,
        Some(""),
        Some("https://clients2.google.com.evil.example/service/update2/crx"),
        Some("https://clients2.google.com:8443/service/update2/crx"),
        Some("https://clients2.google.com/service/update2/crx/other"),
        Some("ftp://clients2.google.com/service/update2/crx"),
        Some("https://extension-updates.opera.com/api/omaha/update/"),
        Some("https://edge.microsoft.com/extensionwebstorebase/v1/crx2"),
        Some("not a url"),
    ] {
        assert_eq!(store_of(other), None, "{other:?}");
    }
}

#[test]
fn multiple_edge_and_chrome_profiles_separate_v10_v20_and_locked_errors() {
    use base64::Engine as _;

    let computer = Computer::new();
    let edge_root = computer.local("Microsoft/Edge/User Data");
    let edge_default = edge_root.join("Default");
    let edge_work = edge_root.join("Profile 1");
    let chrome_default = computer.local("Google/Chrome/User Data/Default");

    let key = [19u8; 32];
    let dpapi_b64: Option<String> = {
        #[cfg(windows)]
        {
            crate::security::vault::protect_foreign(&key).map(|blob| {
                let mut raw = b"DPAPI".to_vec();
                raw.extend_from_slice(&blob);
                base64::engine::general_purpose::STANDARD.encode(raw)
            })
        }
        #[cfg(not(windows))]
        {
            None
        }
    };
    let appb_b64 = base64::engine::general_purpose::STANDARD.encode(b"APPB\x01\x02\x03");

    fs::create_dir_all(&edge_default).unwrap();
    fs::create_dir_all(&edge_work).unwrap();
    write_chromium_history(&edge_default, &[]).unwrap();
    write_chromium_history(&edge_work, &[]).unwrap();
    write_chromium_history(&chrome_default, &[]).unwrap();
    write_chromium_cookies(
        &edge_default,
        &[FixtureCookie::new(".yandex.ru", "plain_edge", "ok-default")],
    )
    .unwrap();
    super::testkit::write_chromium_cookies_sealed(
        &edge_work,
        &[FixtureCookie::new(".google.com", "SID", "work-v10")],
        &key,
    )
    .unwrap();
    // Add one v20 cookie row alongside the v10 row in Edge Profile 1.
    {
        let conn = rusqlite::Connection::open(edge_work.join("Network").join("Cookies")).unwrap();
        conn.execute(
            "INSERT INTO cookies VALUES
                 (0, '.ya.ru', '', 'Session_id', '', ?1, '/', 13500000000000000, 1, 1, 50, 1, 1, 1, 1, 2, 443, 0, 0, 0)",
            rusqlite::params![b"v20\x01\x02\x03encrypted-app-bound".to_vec()],
        )
        .unwrap();
    }
    fs::write(
        edge_root.join("Local State"),
        serde_json::json!({
            "os_crypt": {
                "encrypted_key": dpapi_b64.unwrap_or_default(),
                "app_bound_encrypted_key": appb_b64
            },
            "profile": {
                "info_cache": {
                    "Default": { "name": "Личный", "active_time": 1700000000.0 },
                    "Profile 1": { "name": "Работа", "active_time": 1750000000.0 }
                }
            }
        })
        .to_string(),
    )
    .unwrap();

    // Corrupt Chrome Cookies database is reported cleanly as Malformed(Part::Cookies).
    fs::create_dir_all(chrome_default.join("Network")).unwrap();
    fs::write(
        chrome_default.join("Network").join("Cookies"),
        b"corrupt sqlite bytes",
    )
    .unwrap();

    let sources = computer.sources();
    let edge_personal = sources
        .iter()
        .find(|s| s.short == "Edge" && s.profile == "Личный")
        .unwrap();
    let edge_work_src = sources
        .iter()
        .find(|s| s.short == "Edge" && s.profile == "Работа")
        .unwrap();
    let chrome_src = sources.iter().find(|s| s.short == "Chrome").unwrap();

    assert!(edge_personal.cookies_app_bound);
    assert!(edge_work_src.cookies_app_bound);
    assert!(!chrome_src.cookies_app_bound);

    // Edge Personal -> plaintext cookie works.
    let mut g1 = gather(edge_personal, COOKIES, &computer.own, Language::Russian).unwrap();
    let s1 = g1.take_cookies().unwrap().unwrap();
    assert_eq!(s1.cookies.len(), 1);
    assert_eq!(s1.cookies[0].value, "ok-default");

    // Edge Work -> v20 is counted in app_bound; on Windows v10 also decrypts via DPAPI.
    let mut g2 = gather(edge_work_src, COOKIES, &computer.own, Language::Russian).unwrap();
    let s2 = g2.take_cookies().unwrap().unwrap();
    assert_eq!(s2.app_bound, 1);
    if cfg!(windows) {
        assert_eq!(s2.cookies.len(), 1);
        assert_eq!(s2.cookies[0].value, "work-v10");
        assert_eq!(s2.unreadable, 0);
    } else {
        assert_eq!(s2.unreadable, 1);
    }

    // Corrupt Chrome DB -> Malformed(Part::Cookies).
    assert!(matches!(
        gather(chrome_src, COOKIES, &computer.own, Language::English),
        Err(ImportError::Malformed(Part::Cookies))
    ));

    // Windows exclusive lock on Cookies -> Locked(Part::Cookies).
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        let _lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(edge_default.join("Network").join("Cookies"))
            .unwrap();
        assert!(matches!(
            gather(edge_personal, COOKIES, &computer.own, Language::English),
            Err(ImportError::Locked(Part::Cookies))
        ));
    }
}

#[test]
fn the_cookies_of_the_browsers_own_webview2_profile_are_read() {
    use super::testkit::{write_chromium_cookies, FixtureCookie};
    let dir = tempfile::tempdir().unwrap();
    let user_data = dir.path().join("webview").join("default");
    let profile = user_data.join("EBWebView").join("Default");
    std::fs::create_dir_all(&profile).unwrap();
    write_chromium_cookies(
        &profile,
        &[FixtureCookie {
            expires_unix_s: 4_000_000_000,
            ..FixtureCookie::new(".example.com", "sid", "signed-in")
        }],
    )
    .unwrap();
    let own = dir.path().join("copies");
    std::fs::create_dir_all(&own).unwrap();
    let cookies = super::read_webview2_cookies(&user_data, &own).unwrap();
    assert_eq!(cookies.len(), 1);
    assert_eq!(
        (cookies[0].name.as_str(), cookies[0].value.as_str()),
        ("sid", "signed-in")
    );
    // No profile there: nothing to move.
    assert!(super::read_webview2_cookies(&dir.path().join("none"), &own).is_err());
}

#[test]
fn write_rolls_back_all_parts_when_history_fails_after_bookmarks() {
    let computer = Computer::new();
    let (bar, other, mobile) = chrome_marks();
    write_chromium_bookmarks(&computer.chrome("Default"), &bar, &other, &mobile).unwrap();
    write_chromium_history(
        &computer.chrome("Default"),
        &[Page::new(
            "https://hist.example/",
            "Hist",
            2,
            1_700_000_000_000,
        )],
    )
    .unwrap();
    let source = computer.source("Chrome");
    let gathered = gather(&source, ALL, &computer.own, Language::English).unwrap();

    let mut conn = conn();
    conn.execute_batch(
        "CREATE TEMP TRIGGER fail_import_history BEFORE INSERT ON history_urls
         BEGIN SELECT RAISE(ABORT, 'simulated history write failure'); END;",
    )
    .unwrap();
    assert!(write(&mut conn, gathered, Language::English).is_err());
    assert_eq!(bookmarks::count(&conn).unwrap(), 0);
    assert_eq!(history::counts(&conn).unwrap(), (0, 0));
    assert!(conn.is_autocommit());
}

#[test]
fn clean_label_and_folder_name_strip_controls_and_bound_length() {
    assert_eq!(clean_label("  Work\t\n\u{0007}  profile  "), "Work profile");
    assert_eq!(clean_label("   \n\t  "), "");
    let long = format!("{} end", "я".repeat(MAX_LABEL_CHARS + 20));
    assert_eq!(clean_label(&long).chars().count(), MAX_LABEL_CHARS);

    assert_eq!(folder_name("  \n\t\u{0007}  "), "—");
    assert_eq!(folder_name("  My\nFolder  "), "My Folder");
    let long_folder = "Ж".repeat(MAX_TITLE_CHARS + 50);
    assert_eq!(folder_name(&long_folder).chars().count(), MAX_TITLE_CHARS);
}

#[test]
fn source_registry_keeps_ids_stable_and_deduplicates_directories() {
    let computer = Computer::new();
    write_chromium_history(&computer.chrome("Default"), &[]).unwrap();
    let source = computer.source("Chrome");
    let mut registry = SourceRegistry::default();
    let first = registry.replace(vec![source.clone(), source.clone()]);
    assert_eq!(first.len(), 1);
    let first_id = first[0].0.clone();
    assert!(registry.get(&first_id).is_some());
    assert!(registry.get("nonexistent").is_none());

    let second = registry.replace(vec![source]);
    assert_eq!(second.len(), 1);
    assert_eq!(second[0].0, first_id);
}

#[test]
fn gather_with_progress_isolates_corrupt_cookies_from_bookmarks_and_history() {
    let computer = Computer::new();
    let (bar, _, _) = chrome_marks();
    let profile = computer.chrome("Default");
    write_chromium_bookmarks(&profile, &bar, &[], &[]).unwrap();
    write_chromium_history(&profile, &[Page::new("https://ok.example/", "OK", 1, 1000)]).unwrap();
    fs::create_dir_all(profile.join("Network")).unwrap();
    fs::write(profile.join("Network").join("Cookies"), b"not sqlite!").unwrap();

    let source = computer.source("Chrome");
    let seen = std::cell::RefCell::new(Vec::new());
    let progress = |part: &'static str| seen.borrow_mut().push(part);
    let options = Options {
        bookmarks: true,
        history: true,
        cookies: true,
        tabs: false,
    };
    let mut gathered = gather_with_progress(
        &source,
        options,
        &computer.own,
        Language::English,
        &progress,
    )
    .unwrap();
    assert!(seen.borrow().contains(&"bookmarks"));
    assert!(seen.borrow().contains(&"cookies"));
    assert!(gathered.take_cookies().unwrap().is_err());

    let mut conn = conn();
    let report = write(&mut conn, gathered, Language::English).unwrap();
    assert!(report.bookmarks.unwrap().imported > 0);
    assert_eq!(report.history.unwrap().imported, 1);
    assert!(!scratch_dir(&computer.own).exists() || files_under(&computer.own).is_empty());
}

#[test]
fn multi_browser_partial_failures_preserve_valid_chrome_and_firefox_parts() {
    let computer = Computer::new();
    let (bar, _, _) = chrome_marks();
    let chrome = computer.chrome("Default");
    write_chromium_bookmarks(&chrome, &bar, &[], &[]).unwrap();
    fs::write(chrome.join("History"), b"corrupt history sqlite").unwrap();

    let ff_base = computer.roaming("Mozilla/Firefox");
    let ff = ff_base.join("Profiles/abcd1234.default-release");
    write_firefox_profile(&ff, &FirefoxProfile::default()).unwrap();
    write_profiles_ini(&ff_base, &[("Main", "Profiles/abcd1234.default-release")]).unwrap();
    fs::write(ff.join("places.sqlite"), b"corrupt places sqlite").unwrap();
    write_firefox_cookies(&ff, &[FixtureCookie::new(".ff.example", "sid", "ok")]).unwrap();

    let chrome_source = computer.source("Chrome");
    let mut conn = conn();
    let chrome_report = run_import(
        &mut conn,
        &chrome_source,
        ALL,
        &computer.own,
        Language::English,
    )
    .unwrap();
    let saved_bookmarks = chrome_report.bookmarks.unwrap().imported;
    assert!(saved_bookmarks > 0);
    assert!(chrome_report.history.unwrap().error.is_some());
    assert!(conn.is_autocommit());

    let ff_source = computer.source("Firefox");
    let with_cookies = Options {
        bookmarks: true,
        history: true,
        cookies: true,
        tabs: false,
    };
    let mut ff_gathered =
        gather(&ff_source, with_cookies, &computer.own, Language::English).unwrap();
    let ff_cookies = ff_gathered.take_cookies().unwrap().unwrap();
    assert_eq!(ff_cookies.cookies.len(), 1);
    let ff_report = write(&mut conn, ff_gathered, Language::English).unwrap();
    assert!(ff_report.bookmarks.unwrap().error.is_some());
    assert!(ff_report.history.unwrap().error.is_some());
    assert_eq!(bookmarks::count(&conn).unwrap(), saved_bookmarks as i64);
    assert!(conn.is_autocommit());
    assert!(!scratch_dir(&computer.own).exists() || files_under(&computer.own).is_empty());
}
