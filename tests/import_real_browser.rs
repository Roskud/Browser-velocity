//! Import from a profile that a real browser wrote.
//!
//! The other tests of the import read profiles made up by the test kit. This
//! one reads what a browser itself left on disk, and so needs such a profile:
//! it is ignored unless somebody points it at one.
//!
//! ```text
//! VELOCITY_REAL_ROOTS="config=/tmp/x/config"       # local= roaming= config= home=, separated by ';'
//! VELOCITY_REAL_EXPECT="bookmark=https://example.com/;history=http://127.0.0.1:4000/first"
//! cargo test --test import_real_browser -- --ignored --nocapture
//! ```
//!
//! `VELOCITY_REAL_ROOTS` names the directories browsers keep their data under
//! (see `migration::Roots`); every profile found there is imported into a
//! database of its own, in memory. `VELOCITY_REAL_EXPECT` lists addresses that
//! must then be bookmarked (`bookmark=`), in the history (`history=`), or in
//! neither (`absent=`), in at least one of the imports. Nothing is written
//! anywhere but a temporary directory.

use std::path::PathBuf;

use velocity_browser::{
    bookmarks, history,
    migration::{discover, run_import, Language, Options, Roots},
    storage::{open_memory_connection, PROFILE_SCHEMA},
};

fn outline(conn: &rusqlite::Connection, folder: i64, depth: usize, out: &mut Vec<String>) {
    for child in bookmarks::children(conn, folder).unwrap() {
        let indent = "  ".repeat(depth);
        match &child.url {
            Some(url) => out.push(format!("{indent}{} -> {url}", child.title)),
            None => {
                out.push(format!("{indent}{}/", child.title));
                outline(conn, child.id, depth + 1, out);
            }
        }
    }
}

#[test]
#[ignore = "needs a profile written by a real browser; see the top of the file"]
fn a_profile_written_by_a_real_browser_is_imported() {
    let roots_text = std::env::var("VELOCITY_REAL_ROOTS")
        .expect("set VELOCITY_REAL_ROOTS to the directories of a real browser's data");
    let mut roots = Roots::default();
    for part in roots_text.split(';').filter(|part| !part.is_empty()) {
        let (key, path) = part.split_once('=').expect("key=path");
        let path = Some(PathBuf::from(path));
        match key {
            "local" => roots.local = path,
            "roaming" => roots.roaming = path,
            "config" => roots.config = path,
            "home" => roots.home = path,
            other => panic!("unknown root '{other}'"),
        }
    }
    let sources = discover(&roots);
    assert!(!sources.is_empty(), "no profile found under {roots:?}");

    let own = tempfile::tempdir().unwrap();
    let mut bookmarked = Vec::new();
    let mut visited = Vec::new();
    for source in &sources {
        println!(
            "== {} / {} (only profile: {}): bookmarks {}, history {}",
            source.browser,
            source.profile,
            source.sole,
            source.bookmarks.is_some(),
            source.history.is_some()
        );
        let options = Options {
            bookmarks: source.bookmarks.is_some(),
            history: source.history.is_some(),
            // Never the sign-ins of whoever runs this.
            cookies: false,
            tabs: false,
        };
        let mut conn = open_memory_connection(&PROFILE_SCHEMA).unwrap();
        let report = run_import(&mut conn, source, options, own.path(), Language::English)
            .unwrap_or_else(|err| panic!("the import failed: {err}"));
        println!("{report:#?}");
        for (name, root) in [("bar", bookmarks::BAR_ID), ("other", bookmarks::OTHER_ID)] {
            let mut lines = Vec::new();
            outline(&conn, root, 1, &mut lines);
            println!("{name}:\n{}", lines.join("\n"));
        }
        bookmarked.extend(bookmarks::all_urls(&conn).unwrap());
        for visit in history::query_visits(&conn, "", None, 50).unwrap() {
            let page = history::find_url(&conn, &visit.url).unwrap().unwrap();
            println!(
                "visited: {} | {} | visits {} typed {} last {}",
                page.url, page.title, page.visit_count, page.typed_count, page.last_visit
            );
            visited.push(page.url);
        }
        // No copy of the other browser's data is left.
        let left: Vec<_> = walk(own.path());
        assert!(left.is_empty(), "left behind: {left:?}");
    }
    for expectation in std::env::var("VELOCITY_REAL_EXPECT")
        .unwrap_or_default()
        .split(';')
        .filter(|part| !part.is_empty())
    {
        let (kind, url) = expectation.split_once('=').expect("kind=url");
        let is_bookmarked = bookmarked.iter().any(|known| known == url);
        let is_visited = visited.iter().any(|known| known == url);
        match kind {
            "bookmark" => assert!(is_bookmarked, "{url} is not bookmarked"),
            "history" => assert!(is_visited, "{url} is not in the history"),
            "absent" => assert!(!is_bookmarked && !is_visited, "{url} was imported"),
            other => panic!("unknown expectation '{other}'"),
        }
    }
}

fn walk(dir: &std::path::Path) -> Vec<PathBuf> {
    let mut files = Vec::new();
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                pending.push(path);
            } else {
                files.push(path);
            }
        }
    }
    files
}
