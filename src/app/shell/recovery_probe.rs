//! End-to-end recovery fixture. Its controller survives while the real
//! browser process in a separate profile is terminated and restored.

use super::App;
use crate::app::supervisor::{self, ProbeProcess};
use serde::{Deserialize, Serialize};
use std::{
    fs,
    path::PathBuf,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

const SNAPSHOT: &str = "cef-recovery-probe.json";

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Tab {
    url: String,
    title: String,
    context: String,
    pinned: bool,
    zoom: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
struct Page {
    url: String,
    title: String,
    body: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct Snapshot {
    pid: u32,
    profile: String,
    restored: bool,
    toolbar_ready: bool,
    shown: bool,
    notice: bool,
    active: usize,
    private_windows: usize,
    tabs: Vec<Tab>,
    page: Page,
}

pub(super) struct Probe {
    started: Instant,
    asked: Option<Instant>,
    reply: Arc<Mutex<Option<String>>>,
    written: bool,
    normal_queued: bool,
}

impl Probe {
    pub fn new() -> Self {
        Self {
            started: Instant::now(),
            asked: None,
            reply: Arc::default(),
            written: false,
            normal_queued: false,
        }
    }

    pub fn poll(&mut self, app: &mut App) {
        if self.started.elapsed() > Duration::from_secs(45) {
            app.begin_exit(1);
            return;
        }
        if self.written || app.exit_code.is_some() || supervisor::needs_ready() {
            return;
        }
        // This fixture never records data in the user's ordinary profile,
        // and never serializes a private window, even if its flag is misused.
        if !supervisor::supervised()
            || !app
                .core
                .paths
                .root()
                .file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("selftest-cef-recovery-"))
        {
            app.begin_exit(1);
            return;
        }
        if !self.normal_queued && !supervisor::restored() {
            self.normal_queued = true;
            // Start private, then open a normal window in that same process.
            // Recovery must restore only the latter despite --private in
            // the original launch, without persisting the private window.
            app.core.queue(super::state::AppAction::NewWindow {
                private: false,
                urls: app.core.args.urls.clone(),
            });
            return;
        }
        let Some(win) = app
            .windows
            .values()
            .find(|win| !win.private && win.chrome_ready())
        else {
            return;
        };
        let Some(tab) = win.strip.active().filter(|tab| !tab.loading) else {
            return;
        };
        let Some(view) = win.active_view().filter(|view| view.is_shown()) else {
            return;
        };
        let answer = self.reply.lock().ok().and_then(|mut slot| slot.take());
        let page = answer
            .as_deref()
            .and_then(|text| serde_json::from_str::<Page>(text).ok());
        if let Some(page) = page
            .filter(|page| page.url == tab.url && page.title == tab.title && !page.body.is_empty())
        {
            let snapshot = Snapshot {
                pid: std::process::id(),
                profile: app.core.profile.id.clone(),
                restored: supervisor::restored(),
                toolbar_ready: win.chrome_ready(),
                shown: view.is_shown(),
                notice: win.has_infobar(crate::browser::window::recovery::RESTARTED_TAG),
                private_windows: app.windows.values().filter(|win| win.private).count(),
                active: win
                    .strip
                    .tabs()
                    .iter()
                    .position(|candidate| candidate.id == tab.id)
                    .unwrap_or(0),
                tabs: win
                    .strip
                    .tabs()
                    .iter()
                    .map(|tab| Tab {
                        url: tab.url.clone(),
                        title: tab.title.clone(),
                        context: tab.context.clone(),
                        pinned: tab.pinned,
                        zoom: tab.zoom,
                    })
                    .collect(),
                page,
            };
            let saved = app.session_snapshot(false);
            let result = app
                .core
                .db
                .call(move |conn| crate::tabs::session::save(conn, "current", &saved));
            let written = result.map_err(|error| error.to_string()).and_then(|()| {
                let bytes = serde_json::to_vec(&snapshot).map_err(|error| error.to_string())?;
                let root = app.core.paths.root();
                fs::write(root.join("cef-recovery-probe.tmp"), bytes)
                    .map_err(|error| error.to_string())?;
                fs::rename(root.join("cef-recovery-probe.tmp"), root.join(SNAPSHOT))
                    .map_err(|error| error.to_string())
            });
            if let Err(error) = written {
                tracing::error!(%error, "recovery fixture could not save its state");
                app.begin_exit(1);
                return;
            }
            self.written = true;
            if snapshot.restored {
                app.begin_exit(0);
            }
            return;
        }
        if answer.is_some() {
            self.asked = None;
        }
        if self
            .asked
            .is_none_or(|asked| asked.elapsed() > Duration::from_secs(2))
        {
            self.asked = Some(Instant::now());
            let reply = self.reply.clone();
            view.eval_with_result("({url: location.href, title: document.title, body: document.body?.innerText || ''})", move |json| {
                if let Ok(mut slot) = reply.lock() { *slot = Some(json); }
            });
        }
    }
}

pub(super) struct RecoveryCheck {
    process: ProbeProcess,
    root: PathBuf,
    expected: Vec<String>,
    before: Option<Snapshot>,
    recovered: Option<Snapshot>,
}

impl RecoveryCheck {
    pub fn start(root: PathBuf, expected: Vec<String>) -> Result<Self, String> {
        fs::create_dir(&root).map_err(|error| error.to_string())?;
        let process = ProbeProcess::spawn(&root, &expected).map_err(|error| error.to_string())?;
        Ok(Self {
            process,
            root,
            expected,
            before: None,
            recovered: None,
        })
    }

    pub fn poll(&mut self) -> Result<Option<String>, String> {
        let snapshot = match fs::read(self.root.join(SNAPSHOT)) {
            Ok(bytes) => Some(
                serde_json::from_slice::<Snapshot>(&bytes).map_err(|error| error.to_string())?,
            ),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
            Err(error) => return Err(error.to_string()),
        };
        if let Some(snapshot) = snapshot {
            if self.before.is_none() {
                if snapshot.restored {
                    return Err(
                        "the fixture restarted before the controller ended its browser".into(),
                    );
                }
                let urls: Vec<_> = snapshot.tabs.iter().map(|tab| tab.url.clone()).collect();
                if urls != self.expected
                    || !snapshot.toolbar_ready
                    || !snapshot.shown
                    || snapshot.private_windows == 0
                {
                    return Err("the fixture did not show its original pages and toolbar".into());
                }
                self.process
                    .terminate_worker(snapshot.pid)
                    .map_err(|error| error.to_string())?;
                self.before = Some(snapshot);
            } else if let Some(before) = &self.before {
                if snapshot.pid != before.pid {
                    if !snapshot.restored
                        || !snapshot.toolbar_ready
                        || !snapshot.shown
                        || !snapshot.notice
                        || snapshot.private_windows != 0
                        || snapshot.profile != before.profile
                        || snapshot.tabs != before.tabs
                        || snapshot.active != before.active
                        || snapshot.page != before.page
                    {
                        return Err(format!("the new process did not restore the full session and page: {snapshot:?}"));
                    }
                    self.recovered = Some(snapshot);
                }
            }
        }
        if let Some(code) = self.process.exited().map_err(|error| error.to_string())? {
            if code != 0 {
                return Err(format!("the recovery fixture exited with {code}"));
            }
            let (Some(before), Some(after)) = (&self.before, &self.recovered) else {
                return Err("the fixture exited without proving recovery".into());
            };
            return Ok(Some(format!("browser process {} was terminated; process {} restored {} tabs, the selected page's real DOM, toolbar and recovery notice; its private window was not restored; the fixture then exited normally", before.pid, after.pid, after.tabs.len())));
        }
        Ok(None)
    }
}
