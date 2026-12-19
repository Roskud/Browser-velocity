//! Exercises acknowledged SQLite session recovery across process termination
//! and a second crash during startup. This is not a CEF or power-loss test.

use std::{
    fs,
    path::Path,
    process::{Child, Command},
    time::{Duration, Instant},
};
use velocity_browser::{
    app::paths::AppPaths,
    storage::{Db, PROFILE_SCHEMA},
    tabs::session::{self, Session, SessionTab, SessionWindow, WindowPlacement},
};

const ROOT: &str = "VELOCITY_SESSION_CRASH_ROOT";
const PHASE: &str = "VELOCITY_SESSION_CRASH_PHASE";
const PINNED: &str = "https://recovery.example.invalid/pinned";
const ACTIVE: &str = "https://recovery.example.invalid/active";
const OTHER: &str = "https://recovery.example.invalid/other-window";

fn open(root: &Path) -> Db {
    let paths = AppPaths::at(root).profile("primary").unwrap();
    Db::open(&paths.db(), &PROFILE_SCHEMA).unwrap()
}

fn interrupted_session() -> Session {
    let tab = |url: &str, pinned, zoom| SessionTab {
        url: url.into(),
        title: url.into(),
        pinned,
        context: if url == ACTIVE { "proxy:7" } else { "default" }.into(),
        zoom,
        last_active_ms: 99,
    };
    Session {
        clean_exit: false,
        saved_at_ms: 100,
        windows: vec![
            SessionWindow {
                tabs: vec![tab(PINNED, true, 1.0), tab(ACTIVE, false, 1.5)],
                active: 1,
                placement: Some(WindowPlacement {
                    x: 30,
                    y: 40,
                    width: 900,
                    height: 650,
                    maximized: false,
                }),
            },
            SessionWindow {
                tabs: vec![tab(OTHER, false, 1.0)],
                active: 0,
                placement: None,
            },
        ],
        ..Session::default()
    }
}

struct Writer(Child);

impl Drop for Writer {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "helper for supervised_session_survives_two_terminations"]
fn write_session_or_begin_startup_until_terminated() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    let root = Path::new(&root);
    assert!(root.join("isolated-fixture").is_file());
    let phase = std::env::var(PHASE).unwrap();
    let db = open(root);
    db.call({
        let phase = phase.clone();
        move |conn| {
            let expected = interrupted_session();
            match phase.as_str() {
                "save" => session::save(conn, "current", &expected)?,
                "startup" => {
                    let recovered = session::begin_supervised_run(conn, false)?;
                    assert_eq!(recovered, Some(expected));
                }
                _ => panic!("unexpected phase {phase}"),
            }
            Ok(())
        }
    })
    .unwrap();
    // Publish only after SQLite acknowledges the operation. Neither process
    // returns or closes its database connection before the parent kills it.
    fs::write(root.join("ack.tmp"), &phase).unwrap();
    fs::rename(root.join("ack.tmp"), root.join(&phase)).unwrap();
    loop {
        std::thread::park_timeout(Duration::from_secs(5));
    }
}

fn terminate_after_ack(root: &Path, phase: &str) {
    let mut writer = Writer(
        Command::new(std::env::current_exe().unwrap())
            .args([
                "--ignored",
                "--exact",
                "write_session_or_begin_startup_until_terminated",
            ])
            .env(ROOT, root)
            .env(PHASE, phase)
            .spawn()
            .unwrap(),
    );
    let deadline = Instant::now() + Duration::from_secs(15);
    loop {
        if let Ok(ack) = fs::read_to_string(root.join(phase)) {
            assert_eq!(ack, phase);
            break;
        }
        assert!(
            writer.0.try_wait().unwrap().is_none(),
            "{phase}: process exited before acknowledging"
        );
        assert!(Instant::now() < deadline, "{phase}: no acknowledgment");
        std::thread::sleep(Duration::from_millis(10));
    }
    writer.0.kill().unwrap();
    assert!(!writer.0.wait().unwrap().success());
}

#[test]
fn supervised_session_survives_two_terminations() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(root.join("isolated-fixture"), "not a user profile").unwrap();
    terminate_after_ack(root, "save");
    // Simulate the supervisor stopping again before writing any replacement
    // session; this is the window where destructive rotation would lose tabs.
    terminate_after_ack(root, "startup");

    let db = open(root);
    db.call(|conn| {
        let recovered = session::begin_supervised_run(conn, true)?.expect("unclean session");
        assert_eq!(recovered, interrupted_session());
        assert_eq!(session::load(conn, "current")?, Some(recovered.clone()));
        assert_eq!(session::load(conn, "previous")?, Some(recovered.clone()));
        let strip = session::restore_window(&recovered.windows[0]);
        assert_eq!(strip.tabs()[0].url, PINNED);
        assert!(strip.tabs()[0].pinned);
        assert_eq!(strip.tabs()[1].url, ACTIVE);
        assert_eq!(strip.tabs()[0].context, "default");
        assert_eq!(strip.tabs()[1].context, "proxy:7");
        assert_eq!(strip.tabs()[1].zoom, 1.5);
        assert_eq!(strip.active_id(), Some(strip.tabs()[1].id));
        assert_eq!(
            session::restore_window(&recovered.windows[1]).tabs()[0].url,
            OTHER
        );
        Ok(())
    })
    .unwrap();
    assert!(db.close(Duration::from_secs(5)));
}
