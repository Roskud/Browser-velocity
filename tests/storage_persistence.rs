//! What is written survives closing and reopening the database, and a
//! database that does not belong to this version of the browser is refused
//! rather than damaged.

use velocity_browser::{
    bookmarks, downloads, history,
    proxy::{
        model::{ProxyInput, ProxyKind},
        rules::RuleAction,
        store::{self, RuleInput},
    },
    security::vault::MemoryVault,
    settings::Settings,
    storage::{
        self, migrations::schema_version, open_connection, Db, GLOBAL_SCHEMA, PROFILE_SCHEMA,
    },
    tabs::{session, InsertAt, Tab, TabStrip},
};

fn invalid(err: impl std::fmt::Display) -> storage::Error {
    storage::Error::Invalid(err.to_string())
}

#[test]
fn everything_survives_a_restart() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("velocity.db");
    // One vault for both "runs": in the real browser it is the Windows
    // account (DPAPI), which outlives the process just the same.
    let vault = std::sync::Arc::new(MemoryVault::new());

    // First run: write a little of everything.
    let proxy_id = {
        let db = Db::open(&path, &PROFILE_SCHEMA).unwrap();
        let vault = vault.clone();
        let id = db
            .call(move |conn| {
                history::record_visit(
                    conn,
                    "https://www.rust-lang.org/learn",
                    "Learn Rust",
                    1_700_000_000_000,
                    history::Transition::Typed,
                )?;
                history::record_visit(
                    conn,
                    "https://www.rust-lang.org/learn",
                    "Learn Rust",
                    1_700_000_100_000,
                    history::Transition::Link,
                )?;
                let folder =
                    bookmarks::add(conn, bookmarks::BAR_ID, "Work", None, None).map_err(invalid)?;
                bookmarks::add(conn, folder, "Docs", Some("https://docs.rs/"), None)
                    .map_err(invalid)?;
                let settings = Settings::default()
                    .with("tab_sleep_minutes", serde_json::json!(42))
                    .map_err(invalid)?
                    .with("theme", serde_json::json!("light"))
                    .map_err(invalid)?;
                settings.save_all(conn).map_err(invalid)?;
                let draft = ProxyInput {
                    name: "Frankfurt".into(),
                    kind: Some(ProxyKind::Https),
                    host: "proxy.example".into(),
                    port: 443,
                    username: "bob".into(),
                    password: Some("kept-across-restarts".into()),
                    group: "EU".into(),
                    ..ProxyInput::default()
                }
                .validate()
                .map_err(invalid)?;
                let id = store::insert(conn, vault.as_ref(), &draft)?;
                store::insert_rule(
                    conn,
                    &RuleInput {
                        pattern: "work.example".into(),
                        action: RuleAction::Proxy,
                        proxy_id: Some(id),
                        proxy_pool: None,
                        enabled: true,
                        note: "office".into(),
                    },
                )?
                .map_err(invalid)?;
                let mut strip = TabStrip::new();
                for url in ["https://www.rust-lang.org/learn", "https://docs.rs/"] {
                    let tab = strip.allocate_id();
                    strip.insert(Tab::new(tab, url), InsertAt::End, true);
                }
                session::save(
                    conn,
                    "current",
                    &session::Session {
                        windows: vec![session::snapshot_window(&strip, None)],
                        clean_exit: true,
                        ..session::Session::default()
                    },
                )?;
                Ok(id)
            })
            .unwrap();
        // Closed the way the browser closes it at exit.
        assert!(db.close(std::time::Duration::from_secs(10)));
        id
    };

    // Second run.
    let db = Db::open(&path, &PROFILE_SCHEMA).unwrap();
    db.call(move |conn| {
        assert_eq!(
            schema_version(conn)?,
            PROFILE_SCHEMA.migrations.last().unwrap().version
        );
        // History: one page, two visits, one of them typed.
        let page = history::find_url(conn, "https://www.rust-lang.org/learn")?.expect("the page");
        assert_eq!((page.visit_count, page.typed_count), (2, 1));
        assert_eq!(page.title, "Learn Rust");
        assert_eq!(history::counts(conn)?, (1, 2));
        // Bookmarks: the folder and the link inside it.
        let bar = bookmarks::children(conn, bookmarks::BAR_ID).map_err(invalid)?;
        assert_eq!(bar.len(), 1);
        assert_eq!(bar[0].title, "Work");
        let inside = bookmarks::children(conn, bar[0].id).map_err(invalid)?;
        assert_eq!(inside[0].url.as_deref(), Some("https://docs.rs/"));
        assert!(bookmarks::is_bookmarked(conn, "https://docs.rs/").map_err(invalid)?);
        // Settings: the changed ones changed, the rest at their defaults.
        let settings = Settings::load(conn)?;
        assert_eq!(settings.tab_sleep_minutes, 42);
        assert_eq!(settings.get("theme"), Some(serde_json::json!("light")));
        assert_eq!(settings.search_engine, Settings::default().search_engine);
        // The proxy, its password (through the vault) and the rule using it.
        let proxies = store::list(conn)?;
        assert_eq!(proxies.len(), 1);
        assert_eq!(
            (proxies[0].name.as_str(), proxies[0].group.as_str()),
            ("Frankfurt", "EU")
        );
        assert!(proxies[0].has_password);
        let upstream = store::upstream(conn, vault.as_ref(), proxy_id)?
            .expect("the proxy exists")
            .expect("its password is readable");
        let credentials = upstream.credentials.as_ref().expect("credentials");
        assert_eq!(credentials.username, "bob");
        let rules = store::list_rules(conn)?;
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].proxy_id, Some(proxy_id));
        // The session.
        let saved = session::load(conn, "current")?.expect("the session");
        assert!(saved.clean_exit);
        assert_eq!(saved.tab_count(), 2);
        // Nothing was ever downloaded.
        assert!(downloads::list(conn, "", 10, 0, false)?.is_empty());
        Ok(())
    })
    .unwrap();
}

#[test]
fn a_database_of_another_kind_or_version_is_refused() {
    let dir = tempfile::tempdir().unwrap();
    let profile = dir.path().join("velocity.db");
    let db = Db::open(&profile, &PROFILE_SCHEMA).unwrap();
    assert!(db.close(std::time::Duration::from_secs(10)));

    // The profile database is not the installation-wide one.
    assert!(open_connection(&profile, &GLOBAL_SCHEMA).is_err());

    // A database written by a newer Velocity is left alone.
    let newer = PROFILE_SCHEMA.migrations.last().unwrap().version + 1;
    {
        let conn = rusqlite::Connection::open(&profile).unwrap();
        conn.execute_batch(&format!("PRAGMA user_version = {newer}"))
            .unwrap();
    }
    let refused = open_connection(&profile, &PROFILE_SCHEMA);
    assert!(
        matches!(refused, Err(storage::Error::SchemaTooNew { .. })),
        "{:?}",
        refused.err()
    );
    // And was not modified by the attempt.
    let conn = rusqlite::Connection::open(&profile).unwrap();
    let version: u32 = conn
        .query_row("PRAGMA user_version", [], |row| row.get(0))
        .unwrap();
    assert_eq!(version, newer);

    // Some other program's SQLite file is not adopted either.
    let foreign = dir.path().join("foreign.db");
    {
        let conn = rusqlite::Connection::open(&foreign).unwrap();
        conn.execute_batch("CREATE TABLE notes (text TEXT); PRAGMA user_version = 7;")
            .unwrap();
    }
    assert!(open_connection(&foreign, &PROFILE_SCHEMA).is_err());
    let conn = rusqlite::Connection::open(&foreign).unwrap();
    let tables: i64 = conn
        .query_row(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(tables, 1, "nothing was created in the foreign file");
}
