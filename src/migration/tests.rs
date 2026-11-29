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
        write_profiles_ini, FirefoxProfile, FixtureCookie, Mark, Page,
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
};
const BOOKMARKS: Options = Options {
    bookmarks: true,
    history: false,
    cookies: false,
};
const HISTORY: Options = Options {
    bookmarks: false,
    history: true,
    cookies: false,
};
const COOKIES: Options = Options {
    bookmarks: false,
    history: false,
    cookies: true,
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

    // A Firefox database without the bookmark tree.
    let firefox = computer.roaming("Mozilla/Firefox/Profiles/abcd1234.default");
    write_firefox_profile(&firefox, &FirefoxProfile::default()).unwrap();
    Connection::open(firefox.join("places.sqlite"))
        .unwrap()
        .execute_batch("DELETE FROM moz_bookmarks;")
        .unwrap();
    let source = computer.source("Firefox");
    let failure = run_import(&mut conn, &source, ALL, &computer.own, Language::English);
    assert!(matches!(
        failure,
        Err(ImportError::Malformed(Part::Bookmarks))
    ));
    untouched(&conn);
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
