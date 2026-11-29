//! Profiles are separate in fact, not only in name: each has its own
//! database file and its own engine data folders, and deleting one removes
//! exactly that profile's directory.

use velocity_browser::{
    app::paths::AppPaths,
    bookmarks, history,
    profiles::{self, ProfileError},
    proxy::{
        model::{ProxyInput, ProxyKind},
        store,
    },
    security::vault::MemoryVault,
    settings::Settings,
    storage::{now_ms, Db, GLOBAL_SCHEMA, PROFILE_SCHEMA},
    tabs::{session, InsertAt, Tab, TabStrip},
};

struct Installation {
    _root: tempfile::TempDir,
    paths: AppPaths,
    global: Db,
}

fn installation() -> Installation {
    let root = tempfile::tempdir().expect("temporary directory");
    let paths = AppPaths::at(root.path());
    let global = Db::open(&paths.global_db(), &GLOBAL_SCHEMA).expect("global database");
    Installation {
        _root: root,
        paths,
        global,
    }
}

fn open_profile(paths: &AppPaths, id: &str) -> Db {
    let profile = paths.profile(id).expect("a valid profile id");
    std::fs::create_dir_all(profile.dir()).expect("profile directory");
    Db::open(&profile.db(), &PROFILE_SCHEMA).expect("profile database")
}

#[test]
fn data_written_in_one_profile_does_not_exist_in_another() {
    let inst = installation();
    let (personal, work) = inst
        .global
        .call(|conn| {
            let personal = profiles::ensure_default(conn)
                .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?
                .remove(0);
            let work = profiles::create(conn, "Work", "#3b82f6")
                .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?;
            Ok((personal, work))
        })
        .unwrap();
    assert_ne!(personal.id, work.id);

    let personal_db = open_profile(&inst.paths, &personal.id);
    let work_db = open_profile(&inst.paths, &work.id);

    // Everything a profile can hold, written into "personal" only.
    personal_db
        .call(|conn| {
            history::record_visit(
                conn,
                "https://example.com/private-page",
                "Private page",
                now_ms(),
                history::Transition::Typed,
            )?;
            bookmarks::add(
                conn,
                bookmarks::BAR_ID,
                "Example",
                Some("https://example.com/"),
                None,
            )
            .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?;
            let settings = Settings::default()
                .with("search_engine", serde_json::json!("google"))
                .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?;
            settings
                .save_key(conn, "search_engine")
                .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?;
            let draft = ProxyInput {
                name: "Personal proxy".into(),
                kind: Some(ProxyKind::Socks5),
                host: "203.0.113.7".into(),
                port: 1080,
                username: "alice".into(),
                password: Some("personal-secret".into()),
                ..ProxyInput::default()
            }
            .validate()
            .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?;
            store::insert(conn, &MemoryVault::new(), &draft)?;
            let mut strip = TabStrip::new();
            let id = strip.allocate_id();
            strip.insert(
                Tab::new(id, "https://example.com/open-tab"),
                InsertAt::End,
                true,
            );
            let saved = session::Session {
                windows: vec![session::snapshot_window(&strip, None)],
                ..session::Session::default()
            };
            session::save(conn, "current", &saved)
        })
        .unwrap();

    // The other profile sees none of it.
    work_db
        .call(|conn| {
            assert_eq!(history::counts(conn)?, (0, 0));
            assert!(history::find_url(conn, "https://example.com/private-page")?.is_none());
            assert_eq!(
                bookmarks::count(conn)
                    .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?,
                0
            );
            assert_eq!(
                Settings::load(conn)?.search_engine,
                Settings::default().search_engine
            );
            assert!(store::list(conn)?.is_empty());
            assert!(session::load(conn, "current")?.is_none());
            Ok(())
        })
        .unwrap();

    // And "personal" kept all of it.
    personal_db
        .call(|conn| {
            assert_eq!(history::counts(conn)?, (1, 1));
            assert_eq!(Settings::load(conn)?.search_engine, "google");
            assert_eq!(store::list(conn)?.len(), 1);
            Ok(())
        })
        .unwrap();

    // Different files, different engine data folders, each inside its own
    // profile directory.
    let personal_paths = inst.paths.profile(&personal.id).unwrap();
    let work_paths = inst.paths.profile(&work.id).unwrap();
    assert_ne!(personal_paths.db(), work_paths.db());
    for context in ["default", "proxy:1"] {
        let a = personal_paths.webview_dir(context);
        let b = work_paths.webview_dir(context);
        assert_ne!(a, b);
        assert!(a.starts_with(personal_paths.dir()));
        assert!(b.starts_with(work_paths.dir()));
    }
}

#[test]
fn deleting_a_profile_removes_its_directory_and_nothing_else() {
    let inst = installation();
    let (personal, work) = inst
        .global
        .call(|conn| {
            let personal = profiles::ensure_default(conn)
                .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?
                .remove(0);
            let work = profiles::create(conn, "Work", "#3b82f6")
                .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?;
            Ok((personal, work))
        })
        .unwrap();
    for id in [&personal.id, &work.id] {
        let db = open_profile(&inst.paths, id);
        db.call(|conn| {
            history::record_visit(
                conn,
                "https://example.org/",
                "Example",
                now_ms(),
                history::Transition::Link,
            )?;
            Ok(())
        })
        .unwrap();
        // The profile is not running: nothing has its database open (on
        // Windows an open file would keep its directory from being removed).
        assert!(db.close(std::time::Duration::from_secs(10)));
        // Engine data of the profile, as the browser would have created it.
        let folder = inst.paths.profile(id).unwrap().webview_dir("default");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("Cookies"), b"engine data").unwrap();
    }
    // A file next to the profiles that must survive everything below.
    let bystander = inst.paths.root().join("keep-me.txt");
    std::fs::write(&bystander, b"not part of any profile").unwrap();

    let work_dir = inst.paths.profile(&work.id).unwrap().dir().to_path_buf();
    let personal_dir = inst
        .paths
        .profile(&personal.id)
        .unwrap()
        .dir()
        .to_path_buf();
    assert!(work_dir.is_dir() && personal_dir.is_dir());

    let paths = AppPaths::at(inst.paths.root());
    let work_id = work.id.clone();
    let personal_id = personal.id.clone();
    let outcome = inst
        .global
        .call(move |conn| {
            let deleted = profiles::delete(conn, &paths, &work_id);
            // The last profile cannot be deleted.
            let last = profiles::delete(conn, &paths, &personal_id);
            // Nor can something that is not a profile id at all.
            let traversal = profiles::delete(conn, &paths, "../keep-me.txt");
            let remaining = profiles::list(conn)
                .map_err(|e| velocity_browser::storage::Error::Invalid(e.to_string()))?;
            Ok((deleted, last, traversal, remaining))
        })
        .unwrap();
    let (deleted, last, traversal, remaining) = outcome;
    assert!(deleted.is_ok(), "{deleted:?}");
    assert!(matches!(last, Err(ProfileError::LastProfile)), "{last:?}");
    assert!(traversal.is_err(), "{traversal:?}");
    assert_eq!(remaining.len(), 1);
    assert_eq!(remaining[0].id, personal.id);

    assert!(!work_dir.exists(), "the deleted profile's data is gone");
    assert!(personal_dir.is_dir(), "the other profile is untouched");
    assert!(personal_dir
        .join("webview")
        .join("default")
        .join("Cookies")
        .is_file());
    assert!(bystander.is_file());

    // The surviving profile still opens with its data.
    let db = open_profile(&inst.paths, &personal.id);
    db.call(|conn| {
        assert_eq!(history::counts(conn)?, (1, 1));
        Ok(())
    })
    .unwrap();
}

#[test]
fn profile_ids_cannot_name_a_path_outside_the_profiles_directory() {
    let inst = installation();
    for bad in [
        "..",
        "../other",
        "a/b",
        "a\\b",
        "C:",
        "nul.txt",
        "",
        "with space",
    ] {
        assert!(inst.paths.profile(bad).is_none(), "{bad:?} was accepted");
    }
    let ok = inst.paths.profile("work-1a2b").expect("a plain id");
    assert_eq!(ok.dir().parent(), Some(inst.paths.profiles_dir().as_path()));
}
