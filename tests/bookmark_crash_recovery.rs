//! Acknowledged bookmark writes survive process termination and stay in the
//! original disposable profile. This is a SQLite/process test, not a CEF or
//! power-loss test.

use std::{
    fs,
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};
use velocity_browser::{
    app::paths::AppPaths,
    bookmarks,
    storage::{self, Db, PROFILE_SCHEMA},
};

const FIXTURE_ENV: &str = "VELOCITY_BOOKMARK_CRASH_FIXTURE";
const URL: &str = "https://recovery.example.invalid/confirmed";
const TITLE: &str = "Confirmed before process termination";
const OTHER: &str = "https://recovery.example.invalid/separate-profile";

fn profile(root: &Path, id: &str) -> Db {
    let paths = AppPaths::at(root).profile(id).unwrap();
    Db::open(&paths.db(), &PROFILE_SCHEMA).unwrap()
}

fn add(db: &Db, title: &'static str, url: &'static str) -> i64 {
    db.call(move |conn| {
        bookmarks::add(conn, bookmarks::BAR_ID, title, Some(url), None)
            .map_err(|error| storage::Error::Invalid(error.to_string()))
    })
    .unwrap()
}

struct Writer(Child);

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "helper for acknowledged_bookmark_survives_termination_only_in_its_profile"]
fn write_a_bookmark_and_wait_to_be_terminated() {
    let Some(root) = std::env::var_os(FIXTURE_ENV) else {
        return;
    };
    let root = Path::new(&root);
    assert!(root.join("isolated-fixture").is_file());
    let db = profile(root, "primary");
    let id = add(&db, TITLE, URL);
    // Publish only after Db::call acknowledged the committed SQLite write.
    fs::write(root.join("ack.tmp"), id.to_string()).unwrap();
    fs::rename(root.join("ack.tmp"), root.join("ack")).unwrap();
    loop {
        std::thread::park_timeout(Duration::from_secs(5));
    }
}

#[test]
fn acknowledged_bookmark_survives_termination_only_in_its_profile() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("isolated-fixture"), "not a user profile").unwrap();
    let other = profile(root, "secondary");
    let control = add(&other, "Separate profile control", OTHER);
    assert!(other.close(Duration::from_secs(5)));

    let mut writer = Writer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "write_a_bookmark_and_wait_to_be_terminated",
            ])
            .env(FIXTURE_ENV, root)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    let id: i64 = loop {
        if let Ok(ack) = fs::read_to_string(root.join("ack")) {
            break ack.parse().unwrap();
        }
        assert!(
            writer.0.try_wait().unwrap().is_none(),
            "writer exited before acknowledging"
        );
        assert!(Instant::now() < deadline, "writer did not acknowledge");
        std::thread::sleep(Duration::from_millis(10));
    };
    writer.0.kill().unwrap();
    assert!(!writer.0.wait().unwrap().success());

    let primary = profile(root, "primary");
    primary
        .call(move |conn| {
            let rows = bookmarks::find_by_url(conn, URL).expect("query the recovered bookmark");
            assert_eq!(rows.len(), 1);
            assert_eq!(
                (rows[0].id, rows[0].title.as_str(), rows[0].parent_id),
                (id, TITLE, Some(bookmarks::BAR_ID))
            );
            assert!(bookmarks::find_by_url(conn, OTHER).unwrap().is_empty());
            Ok(())
        })
        .unwrap();
    let other = profile(root, "secondary");
    other
        .call(move |conn| {
            assert!(bookmarks::find_by_url(conn, URL).unwrap().is_empty());
            assert_eq!(bookmarks::find_by_url(conn, OTHER).unwrap()[0].id, control);
            Ok(())
        })
        .unwrap();
    assert!(primary.close(Duration::from_secs(5)));
    assert!(other.close(Duration::from_secs(5)));
}
