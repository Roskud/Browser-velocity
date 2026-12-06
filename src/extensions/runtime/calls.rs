//! The browser's side of the bridge of `api.js`: what comes from a part of
//! an extension (a call, an answer to a message, a port's message) and what
//! goes back - answers, events, messages to other parts, and what the
//! browser itself has to do (open a tab...).
//!
//! The engine's layer gives every bridge message to [`Runtime::from_part`]
//! with who sent it, sends what [`Effects::send`] holds, and does what
//! [`Effects::requests`] asks, answering each with [`answer`].

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;

use serde_json::{json, Value};

use super::access::{Access, Wanted};
use super::action::{ActionState, Click};
use super::content_scripts::{self, ContentScript, Injection};
use super::messaging::{Delivery, Endpoint, Place, Router, Sender, Sent, NO_RECEIVER};
use super::scripting::{self, Scripts};
use super::storage::{self, changes_json, Area, StorageArea};
use super::tabs::{self, tab_json, Create, TabInfo, Update, WindowsOfCaller};
use crate::extensions::manifest::Manifest;

/// One installed, enabled extension as the runtime keeps it.
#[derive(Debug)]
pub struct Extension {
    pub id: String,
    /// Where its files are (as installed).
    pub files_dir: PathBuf,
    /// Where the browser keeps what is its: storage, permissions given
    /// later, registered scripts.
    pub data_dir: PathBuf,
    pub manifest: Manifest,
    pub access: Access,
    pub action: Option<ActionState>,
    /// Its manifest's content scripts and those it registered.
    declared: Vec<ContentScript>,
    pub scripts: Scripts,
    storage: HashMap<Area, StorageArea>,
    /// Its alarms (`chrome.alarms`), for this run of the browser.
    pub alarms: super::alarms::Alarms,
    /// Its network rules (`chrome.declarativeNetRequest`).
    pub net_rules: super::dnr::ExtensionRules,
    /// Its entries in the page menu (`chrome.contextMenus`).
    pub menus: super::context_menus::Menus,
    /// It has an offscreen document (one at most, as in Chrome).
    offscreen: bool,
    /// Its pages listen to `cookies.onChanged`.
    cookie_listener: bool,
    /// The namespaces (`downloads`, `history`, `bookmarks`) whose events its
    /// pages listen to: the browser looks at the data while one does.
    watching: std::collections::BTreeSet<String>,
    /// Its notifications shown and not cleared, by id (`chrome.notifications`).
    notifications: BTreeMap<String, (String, String)>,
    /// `storage.session.setAccessLevel`: its content scripts may use its
    /// session storage too (in Chrome, for as long as that storage lives:
    /// here, this run of the browser).
    pub session_for_content_scripts: bool,
}

/// The files where an extension's network rules it changed are kept.
const DNR_ENABLED_FILE: &str = "dnr-enabled-rulesets.json";
const DNR_DYNAMIC_FILE: &str = "dnr-dynamic-rules.json";

/// The file of the permissions it was given after install.
fn granted_file(data_dir: &std::path::Path) -> PathBuf {
    data_dir.join("granted-permissions.json")
}

impl Extension {
    /// With what was given and registered in earlier runs of the browser
    /// (what its manifest no longer names is not given back).
    pub fn new(
        id: String,
        files_dir: PathBuf,
        data_dir: PathBuf,
        manifest: Manifest,
        mut access: Access,
    ) -> Extension {
        let action = ActionState::of(manifest.document());
        let granted = std::fs::read(granted_file(&data_dir))
            .ok()
            .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
            .and_then(|value| Wanted::from_json(&value).ok())
            .unwrap_or_default();
        if access.may_request(&granted).is_ok() {
            access.grant(&granted);
        }
        let declared = content_scripts::declared(manifest.document());
        let scripts = scripting::load(&data_dir);
        let read = |name: &str| {
            std::fs::read(data_dir.join(name))
                .ok()
                .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        };
        let enabled: Option<Vec<String>> = read(DNR_ENABLED_FILE).and_then(|list| {
            list.as_array().map(|ids| {
                ids.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
        });
        let mut net_rules =
            super::dnr::ExtensionRules::load(manifest.document(), &files_dir, enabled.as_deref());
        if let Some(dynamic) = read(DNR_DYNAMIC_FILE) {
            let _ = net_rules.update(false, &json!({ "addRules": dynamic }));
        }
        Extension {
            id,
            files_dir,
            data_dir,
            manifest,
            access,
            action,
            declared,
            scripts,
            storage: HashMap::new(),
            alarms: Default::default(),
            net_rules,
            menus: Default::default(),
            notifications: BTreeMap::new(),
            offscreen: false,
            cookie_listener: false,
            watching: std::collections::BTreeSet::new(),
            session_for_content_scripts: false,
        }
    }

    /// Keeps what the extension changed of its network rules.
    fn save_net_rules(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        for (name, value) in [
            (DNR_ENABLED_FILE, json!(self.net_rules.enabled_ids())),
            (DNR_DYNAMIC_FILE, self.net_rules.listed(false, &Value::Null)),
        ] {
            let path = self.data_dir.join(name);
            let fresh = path.with_extension("json.new");
            std::fs::write(&fresh, serde_json::to_vec(&value)?)?;
            std::fs::rename(&fresh, &path)?;
        }
        Ok(())
    }

    fn save_granted(&self) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.data_dir)?;
        let path = granted_file(&self.data_dir);
        let fresh = path.with_extension("json.new");
        std::fs::write(
            &fresh,
            serde_json::to_vec(&self.access.optional_granted().to_json())?,
        )?;
        std::fs::rename(&fresh, &path)
    }

    /// Is this path a file of the extension?
    fn has_file(&self, path: &str) -> bool {
        self.files_dir.join(path).is_file()
    }

    fn base(&self) -> url::Url {
        url::Url::parse(&format!("chrome-extension://{}/", self.id))
            .expect("an extension's id is a host")
    }

    fn area(&mut self, area: Area) -> &mut StorageArea {
        let dir = &self.data_dir;
        self.storage
            .entry(area)
            .or_insert_with(|| storage::load(dir, area))
    }
}

/// Who sent a bridge message: the part, its page's address, and the
/// windows its `currentWindow` and `lastFocusedWindow` name.
#[derive(Debug, Clone)]
pub struct Caller {
    pub endpoint: Endpoint,
    pub url: String,
    pub windows: WindowsOfCaller,
}

/// `chrome.sessions`: tabs closed lately, and bringing one back.
#[derive(Debug, Clone, PartialEq)]
pub enum SessionsCall {
    Recent {
        max: usize,
    },
    /// A tab by its session id (None: the one closed last).
    Restore {
        id: Option<String>,
    },
}

/// What an extension asks of its offscreen document.
#[derive(Debug, Clone, PartialEq)]
pub enum OffscreenOp {
    /// A page of the extension (its address).
    Create(String),
    Close,
}

/// What the browser itself has to do for a call; when it is done (or
/// failed), it answers call `id` of `to` with [`answer`].
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    CreateTab(Create),
    UpdateTab(u64, Update),
    RemoveTabs(Vec<u64>),
    /// `search.query`: the text searched for with the browser's search
    /// engine, in a new tab or in `tab` (the active one when none).
    Search {
        text: String,
        new_tab: bool,
        tab: Option<u64>,
    },
    /// `identity.launchWebAuthFlow`: the host opens the address in a tab and
    /// answers when it goes to the extension's redirect address.
    WebAuth {
        url: String,
    },
    ReloadTab {
        tab: u64,
        bypass_cache: bool,
    },
    /// `tabs.setZoom`: the page's zoom factor (0.25 to 5).
    SetZoom {
        tab: u64,
        factor: f64,
    },
    /// `notifications.create`: show this in the browser's window, under the
    /// extension's name.
    Notify {
        title: String,
        message: String,
    },
    /// `chrome.history` / `chrome.bookmarks`, to read: answered from the
    /// profile's database with [`super::host::Host::done_value`].
    Data(crate::extensions::data_api::Call),
    /// `chrome.cookies`: read or changed by the browser; answered with
    /// [`super::host::Host::done_value`].
    Cookies(super::cookies_api::Call),
    /// `tabs.captureVisibleTab`: a picture of the tab's page as a `data:`
    /// address, through [`super::host::Host::done_value`].
    Capture(u64),
    /// `chrome.sessions`: the browser's closed tabs; answered with
    /// [`super::host::Host::done_value`].
    Sessions(SessionsCall),
    /// `runtime.reload`: the host loads the extension again from its files
    /// (`Host::send`), nobody to answer.
    ReloadExtension,
    /// `chrome.offscreen`: the host and the engine's layer do it, never the
    /// browser (`Host::send` answers).
    Offscreen(OffscreenOp),
    /// `tabs.duplicate`: answered with the new tab.
    DuplicateTab(u64),
    /// `tabs.move` of one tab within its window to this place in the
    /// strip: answered with the tab.
    MoveTab {
        tab: u64,
        index: usize,
    },
    /// Open this page of the extension (a path in it) as its options.
    OpenOptionsPage(String),
    /// Ask the user whether it may have these (checked: its manifest names
    /// them); the answer comes to [`Runtime::permission_decision`].
    AskPermissions(Wanted),
    /// Open (`Create`: an address checked to be a page of the extension or
    /// a website), change (`Update`) or close (`Remove`) a window
    /// (`chrome.windows`); the window is one the extension may know of.
    Window(crate::extensions::windows::Request),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub to: Endpoint,
    pub id: u64,
    pub request: Request,
}

/// What the extensions' network rules do with a request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum NetAction {
    Block,
    /// To this address.
    Redirect(String),
    /// The request goes on with these changes to its headers.
    ModifyHeaders(Vec<super::dnr::HeaderEdit>),
}

/// What follows a bridge message.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Effects {
    /// Bridge messages to send, each to a part.
    pub send: Vec<(Endpoint, Value)>,
    pub requests: Vec<Pending>,
    /// Code for the engine to run in a tab (`scripting.executeScript`...).
    pub execute: Vec<super::execute::Execution>,
}

impl Effects {
    fn to(&mut self, endpoint: &Endpoint, message: Value) {
        self.send.push((endpoint.clone(), message));
    }
}

/// The bridge message that answers call `id`: its value (None: undefined),
/// or the error its promise fails with (`lastError` for a callback).
pub fn answer(id: u64, result: Result<Option<Value>, String>) -> Value {
    match result {
        Ok(Some(value)) => json!({"type": "result", "id": id, "value": value}),
        Ok(None) => json!({"type": "result", "id": id}),
        Err(message) => json!({"type": "error", "id": id, "message": message}),
    }
}

/// What a call came to: answered now, or left to the browser or to
/// another part (whose answer comes later).
enum Outcome {
    Now(Result<Option<Value>, String>),
    Later,
}

fn ok(value: Value) -> Outcome {
    Outcome::Now(Ok(Some(value)))
}

fn fail(message: impl Into<String>) -> Outcome {
    Outcome::Now(Err(message.into()))
}

/// Chrome's words for a tab that is not there (or not the caller's to see).
fn no_tab(tab: u64) -> String {
    format!("No tab with id: {tab}.")
}

/// What content scripts get of their extension's storage
/// (docs/SERVO-EXTENSIONS.md, "Content scripts без изолированного мира").
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ContentScriptStorage {
    /// As in Chrome: their extension's `local` and `sync` areas, and their
    /// changes. The user's choice for Velocity on Servo, knowing that with
    /// no isolated world the page's scripts can reach them too.
    #[default]
    Granted,
    /// Only on a channel the engine's layer vouches for
    /// ([`Runtime::part_sealed`]); otherwise a content script is the page.
    SealedOnly,
}

/// The browser's extension runtime: its extensions and their messages.
#[derive(Default)]
pub struct Runtime {
    pub extensions: BTreeMap<String, Extension>,
    /// What content scripts get of their extension's storage.
    pub content_script_storage: ContentScriptStorage,
    router: Router,
    /// A message's call in the router, to the asker's call id.
    asked: BTreeMap<u64, u64>,
    /// Content scripts whose channel the page's own scripts cannot reach
    /// (see [`Runtime::part_sealed`]).
    sealed: BTreeSet<Endpoint>,
    /// Extensions told `onInstalled` or `onStartup` in this run.
    lifecycle_told: BTreeSet<String>,
    /// Tabs whose page an extension's `allowAllRequests` rule let through,
    /// with that rule's priority.
    allowed_pages: HashMap<(String, u64), i64>,
    /// The time to take as now, in tests (else the system's clock).
    fixed_now: Option<f64>,
    /// The browser's windows, and the one the user is in.
    windows: Vec<super::windows_api::WindowInfo>,
    focused_window: Option<u64>,
    /// The tab each page of an extension that is shown in one has
    /// (`tabs.getCurrent`).
    page_tabs: BTreeMap<Endpoint, u64>,
    /// Code given the engine to run, by its token, until it reports.
    executions: BTreeMap<u64, Running>,
    next_token: u64,
}

/// A call whose code runs in a tab.
struct Running {
    asker: Endpoint,
    id: u64,
    tab: u64,
    extension: String,
    kind: super::execute::Kind,
}

/// Now, in milliseconds since the Unix epoch (as `Date.now()`).
fn system_now() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

impl Runtime {
    pub fn add(&mut self, extension: Extension) {
        self.extensions.insert(extension.id.clone(), extension);
    }

    /// Takes an extension away (disabled, removed, or to be loaded again
    /// with new files): each of its running parts is stopped, and the
    /// ports other parts had with them close.
    pub fn remove(&mut self, extension: &str) -> Effects {
        let mut effects = Effects::default();
        for part in self.router.running_of(extension) {
            let stopped = self.part_stopped(&part);
            effects.send.extend(stopped.send);
        }
        self.extensions.remove(extension);
        // Messages to its parts have nowhere to go now.
        effects.send.retain(|(to, _)| to.extension != extension);
        effects
    }

    /// The browser's tabs changed from `before` to `after`: each
    /// extension's background and pages hear of it (`tabs.onCreated`,
    /// `onUpdated`, `onActivated`, `onRemoved`) - of private tabs only if
    /// it is allowed in private windows, and with a tab's address only if
    /// it may see it.
    pub fn tabs_changed(&self, before: &[TabInfo], after: &[TabInfo]) -> Effects {
        let mut effects = Effects::default();
        let changes = super::tab_events::changes(before, after);
        if changes.is_empty() {
            return effects;
        }
        let tab_of = |id: u64| after.iter().chain(before.iter()).find(|tab| tab.id == id);
        for ext in self.extensions.values() {
            let listeners: Vec<Endpoint> = self
                .router
                .running_of(&ext.id)
                .into_iter()
                .filter(|part| !matches!(part.place, Place::ContentScript { .. }))
                .collect();
            if listeners.is_empty() {
                continue;
            }
            for change in &changes {
                let id = match change {
                    super::tab_events::Change::Created(tab)
                    | super::tab_events::Change::Updated { now: tab, .. } => tab.id,
                    super::tab_events::Change::Activated { tab, .. }
                    | super::tab_events::Change::Removed { tab, .. } => *tab,
                };
                let Some(tab) = tab_of(id) else {
                    continue;
                };
                if tab.private && !ext.access.private_allowed {
                    continue;
                }
                let with_url = ext.access.may_see_url(&tab.url, Some(tab.id));
                let Some((name, args)) = super::tab_events::event(change, with_url) else {
                    continue;
                };
                let message = json!({"type": "event", "name": name, "args": args});
                for part in &listeners {
                    effects.to(part, message.clone());
                }
            }
        }
        effects
    }

    /// An extension's background started: the first time in this run of
    /// the browser it hears `runtime.onInstalled` (first run of this
    /// extension, or of a new version of it) or else `runtime.onStartup`.
    /// The version it last ran is kept in its data folder.
    pub fn background_started(&mut self, extension: &str) -> Effects {
        let mut effects = Effects::default();
        let Some(ext) = self.extensions.get(extension) else {
            return effects;
        };
        if !self.lifecycle_told.insert(extension.to_string()) {
            return effects;
        }
        let file = ext.data_dir.join("last-version");
        let version = ext.manifest.version.clone();
        let last = std::fs::read_to_string(&file).ok();
        let (name, args) = match last.as_deref().map(str::trim) {
            None => ("runtime.onInstalled", json!([{"reason": "install"}])),
            Some(previous) if previous != version => (
                "runtime.onInstalled",
                json!([{"reason": "update", "previousVersion": previous}]),
            ),
            Some(_) => ("runtime.onStartup", json!([])),
        };
        if last.as_deref().map(str::trim) != Some(version.as_str()) {
            let written = std::fs::create_dir_all(&ext.data_dir)
                .and_then(|()| std::fs::write(&file, &version));
            if let Err(error) = written {
                tracing::warn!(%extension, %error, "the version an extension ran could not be kept");
            }
        }
        let background = Endpoint {
            extension: extension.to_string(),
            place: Place::Background,
        };
        effects.to(
            &background,
            json!({"type": "event", "name": name, "args": args}),
        );
        effects
    }

    /// The browser's windows now: extensions hear `windows.onCreated` and
    /// `windows.onRemoved` (of private ones only if allowed there).
    pub fn set_windows(&mut self, windows: Vec<super::windows_api::WindowInfo>) -> Effects {
        let mut effects = Effects::default();
        let before = std::mem::replace(&mut self.windows, windows);
        let (created, removed) = super::windows_api::changes(&before, &self.windows);
        for ext in self.extensions.values() {
            let visible = |window: &super::windows_api::WindowInfo| {
                !window.private || ext.access.private_allowed
            };
            let mut events = Vec::new();
            for window in created.iter().filter(|window| visible(window)) {
                let focused = self.focused_window == Some(window.id);
                events.push(json!({"type": "event", "name": "windows.onCreated",
                    "args": [super::windows_api::window_json(window, focused, None)]}));
            }
            for window in removed.iter().filter(|window| visible(window)) {
                events.push(
                    json!({"type": "event", "name": "windows.onRemoved", "args": [window.id]}),
                );
            }
            // A window that moved or changed its size.
            for window in self.windows.iter().filter(|window| visible(window)) {
                let moved = before.iter().any(|was| {
                    was.id == window.id
                        && (was.left, was.top, was.width, was.height)
                            != (window.left, window.top, window.width, window.height)
                });
                if moved {
                    let focused = self.focused_window == Some(window.id);
                    events.push(json!({"type": "event", "name": "windows.onBoundsChanged",
                        "args": [super::windows_api::window_json(window, focused, None)]}));
                }
            }
            self.to_listeners(&ext.id, events, &mut effects);
        }
        effects
    }

    /// The user is in `window` now (None: in none of the browser's):
    /// extensions hear `windows.onFocusChanged` (-1 for none, or for a
    /// private window one is not allowed in).
    pub fn window_focused(&mut self, window: Option<u64>) -> Effects {
        let mut effects = Effects::default();
        if self.focused_window == window {
            return effects;
        }
        self.focused_window = window;
        let private = window.is_some_and(|id| {
            self.windows
                .iter()
                .any(|known| known.id == id && known.private)
        });
        for ext in self.extensions.values() {
            let id = match window {
                Some(id) if !private || ext.access.private_allowed => json!(id),
                _ => json!(crate::extensions::windows::WINDOW_ID_NONE),
            };
            let event = json!({"type": "event", "name": "windows.onFocusChanged", "args": [id]});
            self.to_listeners(&ext.id, vec![event], &mut effects);
        }
        effects
    }

    /// Sends `events` to an extension's background and pages.
    fn to_listeners(&self, extension: &str, events: Vec<Value>, effects: &mut Effects) {
        if events.is_empty() {
            return;
        }
        for part in self.router.running_of(extension) {
            if matches!(part.place, Place::ContentScript { .. }) {
                continue;
            }
            for event in &events {
                effects.to(&part, event.clone());
            }
        }
    }

    /// Window `id` as `chrome.windows.Window` for `extension`, with its
    /// tabs; None if it may not know of it.
    pub fn window_value(&self, extension: &str, id: u64, tabs: &[TabInfo]) -> Option<Value> {
        let ext = self.extensions.get(extension)?;
        let window = self
            .windows
            .iter()
            .find(|window| window.id == id && (!window.private || ext.access.private_allowed))?;
        let with_url = |tab: &TabInfo| ext.access.may_see_url(&tab.url, Some(tab.id));
        Some(super::windows_api::window_json(
            window,
            self.focused_window == Some(id),
            Some((tabs, &with_url)),
        ))
    }

    /// Takes `now` as the time from here on (tests).
    pub fn set_now(&mut self, now: f64) {
        self.fixed_now = Some(now);
    }

    fn now(&self) -> f64 {
        self.fixed_now.unwrap_or_else(system_now)
    }

    /// The alarms due at `now` fire: each extension's background hears
    /// `alarms.onAlarm`. Returns when the next is due, if any.
    pub fn alarms_due(&mut self, now: f64) -> (Effects, Option<f64>) {
        let mut effects = Effects::default();
        let mut next: Option<f64> = None;
        for ext in self.extensions.values_mut() {
            let background = Endpoint {
                extension: ext.id.clone(),
                place: Place::Background,
            };
            for alarm in ext.alarms.due(now) {
                if self.router.is_running(&background) {
                    effects.to(
                        &background,
                        json!({"type": "event", "name": "alarms.onAlarm", "args": [alarm.to_json()]}),
                    );
                }
            }
            if let Some(due) = ext.alarms.next_due() {
                next = Some(next.map_or(due, |next: f64| next.min(due)));
            }
        }
        (effects, next)
    }

    /// Is this part running (started and not stopped)?
    pub fn is_running(&self, endpoint: &Endpoint) -> bool {
        self.router.is_running(endpoint)
    }

    /// A part started: its page or frame has the API and listens.
    pub fn part_started(&mut self, endpoint: Endpoint) {
        self.router.started(endpoint);
    }

    /// The engine's layer vouches that this content script's channel is
    /// its own: the page's scripts can neither send through it nor hear
    /// what comes to it.
    ///
    /// Without that, a content script runs as the page does. An engine
    /// with no isolated worlds (Servo) runs content scripts in the page's
    /// own world, where the page's scripts can call the same bridge and
    /// say what frame they are. Such a part is trusted as the page: it may
    /// send its extension messages (which the extension must check, as any
    /// web content), but it has none of the extension's storage, nor its
    /// changes. Only an engine's layer can know the channel is sealed; a
    /// message never can say so of itself.
    pub fn part_sealed(&mut self, endpoint: &Endpoint) {
        if self.router.is_running(endpoint) {
            self.sealed.insert(endpoint.clone());
        }
    }

    /// Is this part trusted with the extension's data: one of the
    /// extension's own, or a content script as `content_script_storage`
    /// says?
    fn trusted(&self, endpoint: &Endpoint) -> bool {
        !matches!(endpoint.place, Place::ContentScript { .. })
            || self.content_script_storage == ContentScriptStorage::Granted
            || self.sealed.contains(endpoint)
    }

    /// A part stopped: its ports close at their other ends.
    pub fn part_stopped(&mut self, endpoint: &Endpoint) -> Effects {
        self.sealed.remove(endpoint);
        self.page_tabs.remove(endpoint);
        let mut effects = Effects::default();
        for (port, other) in self.router.stopped(endpoint) {
            effects.to(&other, json!({"type": "port.closed", "port": port.id}));
        }
        effects
    }

    /// Tab `tab` went to another page: what was given or set for it alone
    /// goes (`activeTab`, the button's values), and its content scripts
    /// stop (the engine's layer reports their frames with `part_stopped`).
    /// `scripting.executeScript`, `insertCSS` or `removeCSS`, by `caller`
    /// (whose permission was checked).
    fn execute(
        &mut self,
        caller: &Caller,
        id: u64,
        name: &str,
        injection: &Value,
        tabs: &[TabInfo],
        effects: &mut Effects,
    ) -> Outcome {
        use super::execute;
        let extension = caller.endpoint.extension.clone();
        let Some(ext) = self.extensions.get(&extension) else {
            return fail("No extension.");
        };
        let asked = match name {
            "executeScript" => execute::script(injection, &ext.files_dir),
            "insertCSS" => execute::css(injection, &ext.files_dir, false),
            _ => execute::css(injection, &ext.files_dir, true),
        };
        let asked = match asked {
            Ok(asked) => asked,
            Err(error) => return fail(error),
        };
        let Some(tab) = self.visible_tab(&extension, asked.tab, tabs) else {
            return fail(no_tab(asked.tab));
        };
        if !ext.access.may_access(&tab.url, Some(tab.id)) {
            return fail(format!(
                "Cannot access contents of url \"{}\". Extension manifest must request permission to access this host.",
                tab.url
            ));
        }
        self.next_token += 1;
        let token = self.next_token;
        let kind = if name == "executeScript" {
            execute::Kind::Script
        } else {
            execute::Kind::Css
        };
        self.executions.insert(
            token,
            Running {
                asker: caller.endpoint.clone(),
                id,
                tab: tab.id,
                extension: extension.clone(),
                kind,
            },
        );
        effects.execute.push(execute::Execution {
            token,
            tab: tab.id,
            extension,
            code: asked.code,
        });
        Outcome::Later
    }

    /// The engine ran the code of `token`: its caller is answered. `from`:
    /// the part that reports it, when it is a content script's channel - it
    /// must be the extension's in that tab.
    pub fn executed(
        &mut self,
        token: u64,
        from: Option<&Endpoint>,
        result: Result<Value, String>,
    ) -> Effects {
        let mut effects = Effects::default();
        let Some(running) = self.executions.get(&token) else {
            return effects;
        };
        if let Some(from) = from {
            let theirs = from.extension == running.extension
                && matches!(from.place, Place::ContentScript { tab, .. } if tab == running.tab);
            if !theirs {
                return effects;
            }
        }
        let Some(running) = self.executions.remove(&token) else {
            return effects;
        };
        let answered = super::execute::answer(running.kind, result);
        effects.to(&running.asker, answer(running.id, answered));
        effects
    }

    /// The calls whose code was to run in tab `tab` fail: its document
    /// went before the code reported.
    fn executions_gone(&mut self, tab: u64) -> Effects {
        let gone: Vec<u64> = self
            .executions
            .iter()
            .filter(|(_, running)| running.tab == tab)
            .map(|(token, _)| *token)
            .collect();
        let mut effects = Effects::default();
        for token in gone {
            let more = self.executed(token, None, Err("The frame was removed.".into()));
            effects.send.extend(more.send);
        }
        effects
    }

    /// `webNavigation`: tab `tab`'s top document took `step` at `url`;
    /// each extension with the permission hears of it (of a private tab
    /// only if it is allowed there).
    pub fn navigation(
        &mut self,
        tab: &TabInfo,
        step: &super::web_navigation::Step,
        url: &str,
    ) -> Effects {
        let mut effects = if *step == super::web_navigation::Step::Committed {
            self.executions_gone(tab.id)
        } else {
            Effects::default()
        };
        let details = step.details(tab.id, url, self.now());
        let message = json!({"type": "event", "name": step.event(), "args": [details]});
        for ext in self.extensions.values() {
            if !ext.access.has("webNavigation") || (tab.private && !ext.access.private_allowed) {
                continue;
            }
            for part in self.router.running_of(&ext.id) {
                if !matches!(part.place, Place::ContentScript { .. }) {
                    effects.to(&part, message.clone());
                }
            }
        }
        effects
    }

    /// Does an extension listen to `cookies.onChanged`?
    pub fn wants_cookie_changes(&self) -> bool {
        self.extensions
            .values()
            .any(|ext| ext.cookie_listener && ext.access.has("cookies"))
    }

    /// Does an extension listen to the events of `namespace` (`downloads`,
    /// `history`, `bookmarks`)?
    pub fn wants_changes_of(&self, namespace: &str) -> bool {
        self.extensions
            .values()
            .any(|ext| ext.watching.contains(namespace) && ext.access.has(namespace))
    }

    /// Data of `namespace` changed: `events` are (event name, its
    /// arguments).
    pub fn data_changed(&self, namespace: &str, events: &[(&'static str, Vec<Value>)]) -> Effects {
        let mut effects = Effects::default();
        for ext in self.extensions.values() {
            if !ext.watching.contains(namespace) || !ext.access.has(namespace) {
                continue;
            }
            for (name, arguments) in events {
                let message = json!({"type": "event", "name": name, "args": arguments});
                for part in self.router.running_of(&ext.id) {
                    if !matches!(part.place, Place::ContentScript { .. }) {
                        effects.to(&part, message.clone());
                    }
                }
            }
        }
        effects
    }

    /// Cookies changed (`removed`: gone; `cause` as `cookies.OnChangedCause`
    /// words it): each extension that listens and may see the cookie's site
    /// hears of it.
    pub fn cookies_changed(
        &self,
        changes: &[(super::cookies_api::Rec, bool, &'static str)],
    ) -> Effects {
        let mut effects = Effects::default();
        for ext in self.extensions.values() {
            if !ext.cookie_listener || !ext.access.has("cookies") {
                continue;
            }
            for (cookie, removed, cause) in changes {
                if !ext.access.may_access(&cookie.address(), None) {
                    continue;
                }
                let message = json!({"type": "event", "name": "cookies.onChanged",
                    "args": [{"removed": removed, "cookie": cookie.to_json(), "cause": cause}]});
                for part in self.router.running_of(&ext.id) {
                    if !matches!(part.place, Place::ContentScript { .. }) {
                        effects.to(&part, message.clone());
                    }
                }
            }
        }
        effects
    }

    /// The page `endpoint` is shown in tab `tab`.
    pub fn page_in_tab(&mut self, endpoint: Endpoint, tab: u64) {
        self.page_tabs.insert(endpoint, tab);
    }

    /// The engine could not make an offscreen document: there is none.
    pub fn set_offscreen(&mut self, extension: &str, on: bool) {
        if let Some(ext) = self.extensions.get_mut(extension) {
            ext.offscreen = on;
        }
    }

    pub fn tab_navigated(&mut self, tab: u64) {
        for extension in self.extensions.values_mut() {
            extension.access.revoke_active_tab(tab);
            if let Some(action) = &mut extension.action {
                action.tab_gone(tab);
            }
        }
    }

    /// Tab `tab` closed.
    pub fn tab_closed(&mut self, tab: u64) -> Effects {
        self.tab_navigated(tab);
        let mut effects = self.executions_gone(tab);
        self.sealed
            .retain(|part| !matches!(part.place, Place::ContentScript { tab: t, .. } if t == tab));
        for (port, other) in self.router.tab_closed(tab) {
            effects.to(&other, json!({"type": "port.closed", "port": port.id}));
        }
        effects
    }

    /// The user clicked `extension`'s button in tab `tab`: it gets the tab
    /// with `activeTab`; with no popup, its background hears of it.
    /// The entries extensions with the `contextMenus` permission add to
    /// the page menu for `target`: (extension, its name, entries).
    pub fn menus_for(
        &self,
        target: &super::context_menus::Target,
        private: bool,
        names: &dyn Fn(&Extension) -> String,
    ) -> Vec<(String, String, Vec<super::context_menus::Shown>)> {
        self.extensions
            .values()
            .filter(|ext| {
                ext.access.has("contextMenus") && (!private || ext.access.private_allowed)
            })
            .filter_map(|ext| {
                let shown = ext.menus.shown(target);
                (!shown.is_empty()).then(|| (ext.id.clone(), names(ext), shown))
            })
            .collect()
    }

    /// The user chose entry `item` of `extension`'s in the page menu, in
    /// tab `tab`: its background hears `contextMenus.onClicked`.
    pub fn menu_clicked(
        &mut self,
        extension: &str,
        item: &str,
        target: &super::context_menus::Target,
        tab: &TabInfo,
    ) -> Effects {
        let mut effects = Effects::default();
        let Some(ext) = self.extensions.get_mut(extension) else {
            return effects;
        };
        let Some(info) = ext.menus.clicked(item, target) else {
            return effects;
        };
        ext.access.grant_active_tab(tab.id);
        let with_url = ext.access.may_see_url(&tab.url, Some(tab.id));
        for part in self.router.running_of(extension) {
            if !matches!(part.place, Place::ContentScript { .. }) {
                effects.to(
                    &part,
                    json!({"type": "event", "name": "contextMenus.onClicked", "args": [info, tab_json(tab, with_url)]}),
                );
            }
        }
        effects
    }

    /// The user ran `extension`'s keyboard command `name` (not its action)
    /// in tab `tab`: its background hears `commands.onCommand`, and the
    /// extension may use the tab, as after a click on its button.
    pub fn command_run(&mut self, extension: &str, name: &str, tab: &TabInfo) -> Effects {
        let mut effects = Effects::default();
        let Some(ext) = self.extensions.get_mut(extension) else {
            return effects;
        };
        ext.access.grant_active_tab(tab.id);
        let with_url = ext.access.may_see_url(&tab.url, Some(tab.id));
        let background = Endpoint {
            extension: extension.to_string(),
            place: Place::Background,
        };
        if self.router.is_running(&background) {
            effects.to(
                &background,
                json!({"type": "event", "name": "commands.onCommand", "args": [name, tab_json(tab, with_url)]}),
            );
        }
        effects
    }

    pub fn button_clicked(&mut self, extension: &str, tab: &TabInfo) -> (Click, Effects) {
        let mut effects = Effects::default();
        let Some(ext) = self.extensions.get_mut(extension) else {
            return (Click::Nothing, effects);
        };
        let Some(action) = &ext.action else {
            return (Click::Nothing, effects);
        };
        let click = action.click(tab.id);
        if click != Click::Nothing {
            ext.access.grant_active_tab(tab.id);
        }
        if click == Click::Clicked {
            let with_url = ext.access.may_see_url(&tab.url, Some(tab.id));
            let background = Endpoint {
                extension: extension.to_string(),
                place: Place::Background,
            };
            if self.router.is_running(&background) {
                effects.to(
                    &background,
                    json!({"type": "event", "name": "action.onClicked", "args": [tab_json(tab, with_url)]}),
                );
            }
        }
        (click, effects)
    }

    /// The user answered a [`Request::AskPermissions`].
    pub fn permission_decision(&mut self, pending: &Pending, allowed: bool) -> Effects {
        let mut effects = Effects::default();
        let Request::AskPermissions(wanted) = &pending.request else {
            return effects;
        };
        let extension = pending.to.extension.clone();
        let Some(ext) = self.extensions.get_mut(&extension) else {
            return effects;
        };
        if !allowed {
            effects.to(&pending.to, answer(pending.id, Ok(Some(json!(false)))));
            return effects;
        }
        let added = ext.access.grant(wanted);
        if let Err(error) = ext.save_granted() {
            // Not kept: it does not have it either, then.
            ext.access.remove(&added).ok();
            effects.to(
                &pending.to,
                answer(
                    pending.id,
                    Err(format!("The permission could not be saved: {error}")),
                ),
            );
            return effects;
        }
        effects.to(&pending.to, answer(pending.id, Ok(Some(json!(true)))));
        self.tell_all(&extension, "permissions.onAdded", &added, &mut effects);
        effects
    }

    fn tell_all(&self, extension: &str, name: &str, what: &Wanted, effects: &mut Effects) {
        if what.is_empty() {
            return;
        }
        let event = json!({"type": "event", "name": name, "args": [what.to_json()]});
        for part in self.router.running_of(extension) {
            if !matches!(part.place, Place::ContentScript { .. }) {
                effects.to(&part, event.clone());
            }
        }
    }

    /// What goes into a frame of tab `tab` showing `address` (`top`: the
    /// tab's top frame; `private`: a private window's tab), extension by
    /// extension: declared and registered content scripts, on the pages
    /// each may access.
    pub fn injections(
        &self,
        tab: u64,
        address: &str,
        top: bool,
        private: bool,
    ) -> Vec<(String, Injection)> {
        let Ok(parsed) = url::Url::parse(address) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for ext in self.extensions.values() {
            if private && !ext.access.private_allowed {
                continue;
            }
            if !ext.access.may_access(address, Some(tab)) {
                continue;
            }
            let all: Vec<ContentScript> = ext
                .declared
                .iter()
                .chain(ext.scripts.scripts())
                .cloned()
                .collect();
            for injection in content_scripts::for_frame(&all, &parsed, top) {
                out.push((ext.id.clone(), injection));
            }
        }
        out
    }

    /// A bridge message from a part. `tabs`: the browser's tabs as they are.
    pub fn from_part(&mut self, caller: &Caller, message: &Value, tabs: &[TabInfo]) -> Effects {
        let mut effects = Effects::default();
        if !self.extensions.contains_key(&caller.endpoint.extension) {
            return effects;
        }
        let number = |key: &str| message.get(key).and_then(Value::as_u64);
        match message.get("type").and_then(Value::as_str) {
            Some("call") => {
                let Some(id) = number("id") else {
                    return effects;
                };
                let method = message.get("method").and_then(Value::as_str).unwrap_or("");
                let args = match message.get("args") {
                    Some(Value::Array(args)) => args.as_slice(),
                    _ => &[],
                };
                match self.call(caller, id, method, args, tabs, &mut effects) {
                    Outcome::Now(result) => effects.to(&caller.endpoint, answer(id, result)),
                    Outcome::Later => {}
                }
            }
            Some("answer") => {
                if let Some(call) = number("call") {
                    if let Some(asker) = self.router.answered(call, &caller.endpoint) {
                        let id = self.asked.remove(&call).unwrap_or_default();
                        let value = message.get("value").cloned();
                        effects.to(&asker, answer(id, Ok(value)));
                    }
                }
            }
            Some("no-answer") => {
                if let Some(call) = number("call") {
                    if let Some(asker) = self.router.will_not_answer(call, &caller.endpoint) {
                        let id = self.asked.remove(&call).unwrap_or_default();
                        effects.to(&asker, answer(id, Ok(None)));
                    }
                }
            }
            Some("executed") => {
                if let Some(token) = number("token") {
                    let result = match message.get("error") {
                        Some(error) => Err(error.as_str().unwrap_or("Error").to_string()),
                        None => Ok(message.get("result").cloned().unwrap_or(Value::Null)),
                    };
                    let more = self.executed(token, Some(&caller.endpoint), result);
                    effects.send.extend(more.send);
                }
            }
            Some("port.post") => {
                if let Some(port) = number("port") {
                    if let Some(other) = self.router.post(port, &caller.endpoint) {
                        let message = message.get("message").cloned().unwrap_or(Value::Null);
                        effects.send.push((
                            other.clone(),
                            json!({"type": "port.message", "port": port, "message": message}),
                        ));
                    }
                }
            }
            Some("port.disconnect") => {
                if let Some(port) = number("port") {
                    if let Some(other) = self.router.disconnect(port, &caller.endpoint) {
                        effects.to(&other, json!({"type": "port.closed", "port": port}));
                    }
                }
            }
            _ => {}
        }
        effects
    }

    /// `onMessage`'s `sender` for a message from `caller`.
    fn sender_json(&self, caller: &Caller, tabs: &[TabInfo]) -> Value {
        let mut sender = json!({"id": caller.endpoint.extension, "url": caller.url});
        if let Ok(url) = url::Url::parse(&caller.url) {
            sender["origin"] = json!(url.origin().ascii_serialization());
        }
        if let Place::ContentScript { tab, frame } = caller.endpoint.place {
            sender["frameId"] = json!(frame);
            if let Some(tab) = tabs.iter().find(|each| each.id == tab) {
                // Its content script runs in that page: the extension has it.
                sender["tab"] = tab_json(tab, true);
            }
        }
        sender
    }

    fn deliver(
        &mut self,
        caller: &Caller,
        id: u64,
        sent: Sent,
        tabs: &[TabInfo],
        effects: &mut Effects,
    ) -> Outcome {
        match sent {
            Sent::Nobody(words) => fail(words),
            Sent::To(deliveries) => {
                let sender = self.sender_json(caller, tabs);
                for Delivery {
                    to, message, call, ..
                } in deliveries
                {
                    self.asked.insert(call, id);
                    effects.to(
                        &to,
                        json!({"type": "message", "call": call, "message": message, "sender": sender}),
                    );
                }
                Outcome::Later
            }
        }
    }

    fn call(
        &mut self,
        caller: &Caller,
        id: u64,
        method: &str,
        args: &[Value],
        tabs: &[TabInfo],
        effects: &mut Effects,
    ) -> Outcome {
        let from_content = matches!(caller.endpoint.place, Place::ContentScript { .. });
        let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
        let (namespace, name) = method.rsplit_once('.').unwrap_or(("", method));

        // Content scripts have runtime messaging and storage, as in Chrome;
        // the rest is for the extension's own pages. Storage as
        // `content_script_storage` says.
        if from_content
            && !matches!(method, "runtime.sendMessage" | "runtime.connect")
            && !(namespace.starts_with("storage.") && self.trusted(&caller.endpoint))
        {
            return fail(format!("{method} is not available in content scripts"));
        }

        if let Some(area) = namespace.strip_prefix("storage.").and_then(Area::parse) {
            return self.storage_call(caller, area, name, args, effects);
        }

        let extension = &caller.endpoint.extension;
        match method {
            "runtime.sendMessage" => {
                let from = Sender {
                    endpoint: caller.endpoint.clone(),
                    url: caller.url.clone(),
                };
                let sent = self.router.send_to_extension(from, arg(0).clone());
                self.deliver(caller, id, sent, tabs, effects)
            }
            "runtime.connect" => {
                let other = Endpoint {
                    extension: extension.clone(),
                    place: Place::Background,
                };
                let name = arg(0).as_str().unwrap_or("");
                self.open_port(caller, other, name, tabs, effects)
            }
            "commands.getAll" => ok(Value::Array(
                super::commands::of(self.extensions[extension].manifest.document())
                    .iter()
                    .map(super::commands::Command::to_json)
                    .collect(),
            )),
            "runtime.reload" => self.request(caller, id, Request::ReloadExtension, effects),
            "runtime.openOptionsPage" => {
                let ext = &self.extensions[extension];
                match &ext.manifest.options_page {
                    Some(page) => {
                        effects.requests.push(Pending {
                            to: caller.endpoint.clone(),
                            id,
                            request: Request::OpenOptionsPage(page.clone()),
                        });
                        Outcome::Later
                    }
                    None => fail("Could not create an options page."),
                }
            }
            "tabs.query" => {
                let ext = &self.extensions[extension];
                match tabs::query(tabs, arg(0), caller.windows, ext.access.private_allowed) {
                    Ok(found) => ok(Value::Array(
                        found
                            .iter()
                            .map(|tab| {
                                tab_json(tab, ext.access.may_see_url(&tab.url, Some(tab.id)))
                            })
                            .collect(),
                    )),
                    Err(error) => fail(error.0),
                }
            }
            "tabs.get" => {
                let Some(tab) = arg(0).as_u64() else {
                    return fail("tabId must be a tab's number");
                };
                match self.visible_tab(extension, tab, tabs) {
                    Some(found) => {
                        let ext = &self.extensions[extension];
                        ok(tab_json(
                            found,
                            ext.access.may_see_url(&found.url, Some(tab)),
                        ))
                    }
                    None => fail(no_tab(tab)),
                }
            }
            "tabs.sendMessage" => {
                let Some(tab) = arg(0).as_u64() else {
                    return fail("tabId must be a tab's number");
                };
                if self.visible_tab(extension, tab, tabs).is_none() {
                    return fail(no_tab(tab));
                }
                let from = Sender {
                    endpoint: caller.endpoint.clone(),
                    url: caller.url.clone(),
                };
                let sent = self
                    .router
                    .send_to_tab(from, tab, arg(2).as_u64(), arg(1).clone());
                self.deliver(caller, id, sent, tabs, effects)
            }
            "tabs.connect" => {
                let Some(tab) = arg(0).as_u64() else {
                    return fail("tabId must be a tab's number");
                };
                if self.visible_tab(extension, tab, tabs).is_none() {
                    return fail(no_tab(tab));
                }
                let other = Endpoint {
                    extension: extension.clone(),
                    place: Place::ContentScript {
                        tab,
                        frame: arg(2).as_u64().unwrap_or(0),
                    },
                };
                let name = arg(1).as_str().unwrap_or("");
                self.open_port(caller, other, name, tabs, effects)
            }
            "tabs.create" => {
                let ext = &self.extensions[extension];
                match tabs::create(arg(0), &ext.base()) {
                    Ok(create) => self.request(caller, id, Request::CreateTab(create), effects),
                    Err(error) => fail(error.0),
                }
            }
            "tabs.update" => {
                // (tabId?, properties): without a tab, the active one of the
                // caller's window.
                let (tab, properties) = match arg(0).as_u64() {
                    Some(tab) => (Some(tab), arg(1)),
                    None => (self.active_tab(caller, tabs), arg(0)),
                };
                let Some(tab) = tab.filter(|tab| self.visible_tab(extension, *tab, tabs).is_some())
                else {
                    return fail("No current tab.");
                };
                let ext = &self.extensions[extension];
                match tabs::update(properties, &ext.base()) {
                    Ok(update) => {
                        self.request(caller, id, Request::UpdateTab(tab, update), effects)
                    }
                    Err(error) => fail(error.0),
                }
            }
            "tabs.captureVisibleTab" => {
                // (windowId?, options?): the active tab of that window.
                let (window, options) = match arg(0) {
                    Value::Object(_) => (None, arg(0)),
                    other => (other.as_u64(), arg(1)),
                };
                if options
                    .get("format")
                    .and_then(Value::as_str)
                    .is_some_and(|f| f != "png")
                {
                    return fail("Only png pictures are made in Velocity yet.");
                }
                let ext = &self.extensions[extension];
                let target = tabs.iter().find(|tab| {
                    tab.active
                        && window
                            .or(caller.windows.current)
                            .is_none_or(|w| w == tab.window_id)
                        && (ext.access.private_allowed || !tab.private)
                });
                let Some(target) = target else {
                    return fail("No active tab to take a picture of.");
                };
                if !ext.access.may_access(&target.url, Some(target.id)) {
                    return fail("Either the '<all_urls>' or 'activeTab' permission is required.");
                }
                self.request(caller, id, Request::Capture(target.id), effects)
            }
            "tabs.getCurrent" => {
                // The tab of a page of the extension shown in one; nothing
                // for its background, its windows and its popup.
                let found = self
                    .page_tabs
                    .get(&caller.endpoint)
                    .and_then(|tab| self.visible_tab(extension, *tab, tabs));
                match found {
                    Some(tab) => {
                        let ext = &self.extensions[extension];
                        ok(tab_json(
                            tab,
                            ext.access.may_see_url(&tab.url, Some(tab.id)),
                        ))
                    }
                    None => Outcome::Now(Ok(None)),
                }
            }
            "tabs.getZoom" => {
                let tab = arg(0).as_u64().or_else(|| self.active_tab(caller, tabs));
                let Some(found) = tab.and_then(|tab| self.visible_tab(extension, tab, tabs)) else {
                    return fail("No current tab.");
                };
                ok(json!(if found.zoom > 0.0 { found.zoom } else { 1.0 }))
            }
            "tabs.setZoom" => {
                // (tabId?, zoomFactor): a factor alone is for the active tab.
                let (tab, factor) = match (arg(0).as_u64(), arg(1).as_f64()) {
                    (Some(tab), Some(factor)) => (Some(tab), factor),
                    (_, _) => match arg(0).as_f64() {
                        Some(factor) => (self.active_tab(caller, tabs), factor),
                        None => return fail("zoomFactor must be a number"),
                    },
                };
                let Some(tab) = tab.filter(|tab| self.visible_tab(extension, *tab, tabs).is_some())
                else {
                    return fail("No current tab.");
                };
                if !(factor.is_finite() && factor >= 0.0) {
                    return fail("Invalid zoom factor.");
                }
                // 0 is the default: 100 %.
                let factor = if factor == 0.0 {
                    1.0
                } else {
                    factor.clamp(0.25, 5.0)
                };
                self.request(caller, id, Request::SetZoom { tab, factor }, effects)
            }
            "tabs.duplicate" => {
                let Some(tab) = arg(0)
                    .as_u64()
                    .filter(|tab| self.visible_tab(extension, *tab, tabs).is_some())
                else {
                    return fail(no_tab(arg(0).as_u64().unwrap_or(0)));
                };
                self.request(caller, id, Request::DuplicateTab(tab), effects)
            }
            "tabs.move" => {
                let Some(tab) = arg(0)
                    .as_u64()
                    .filter(|tab| self.visible_tab(extension, *tab, tabs).is_some())
                else {
                    return fail("tabs.move moves one tab, given by its id.");
                };
                let place = arg(1);
                let Some(index) = place.get("index").and_then(Value::as_i64) else {
                    return fail("The index of the new place is needed.");
                };
                let window = tabs.iter().find(|each| each.id == tab).map(|t| t.window_id);
                if place
                    .get("windowId")
                    .and_then(Value::as_u64)
                    .is_some_and(|asked| Some(asked) != window)
                {
                    return fail("A tab cannot be moved to another window yet.");
                }
                // -1 is the end.
                let index = if index < 0 {
                    usize::MAX
                } else {
                    index as usize
                };
                self.request(caller, id, Request::MoveTab { tab, index }, effects)
            }
            "tabs.reload" => {
                let (tab, properties) = match arg(0).as_u64() {
                    Some(tab) => (Some(tab), arg(1)),
                    None => (self.active_tab(caller, tabs), arg(0)),
                };
                let Some(tab) = tab.filter(|tab| self.visible_tab(extension, *tab, tabs).is_some())
                else {
                    return fail("No current tab.");
                };
                let bypass_cache = properties
                    .get("bypassCache")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                self.request(
                    caller,
                    id,
                    Request::ReloadTab { tab, bypass_cache },
                    effects,
                )
            }
            "tabs.remove" => {
                let wanted: Vec<u64> = match arg(0) {
                    Value::Array(list) => list.iter().filter_map(Value::as_u64).collect(),
                    one => one.as_u64().into_iter().collect(),
                };
                if wanted.is_empty() {
                    return fail("tabIds must be tab numbers");
                }
                if let Some(missing) = wanted
                    .iter()
                    .find(|tab| self.visible_tab(extension, **tab, tabs).is_none())
                {
                    return fail(no_tab(*missing));
                }
                self.request(caller, id, Request::RemoveTabs(wanted), effects)
            }
            "permissions.getAll" => ok(self.extensions[extension].access.all().to_json()),
            "permissions.contains" | "permissions.request" | "permissions.remove" => {
                let wanted = match Wanted::from_json(arg(0)) {
                    Ok(wanted) => wanted,
                    Err(error) => return fail(error),
                };
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                match name {
                    "contains" => ok(json!(ext.access.contains(&wanted))),
                    "request" => match ext.access.may_request(&wanted) {
                        Ok(true) => ok(json!(true)),
                        Ok(false) => {
                            self.request(caller, id, Request::AskPermissions(wanted), effects)
                        }
                        Err(error) => fail(error),
                    },
                    _ => match ext.access.remove(&wanted) {
                        Ok(removed) => {
                            if let Err(error) = ext.save_granted() {
                                ext.access.grant(&removed);
                                return fail(format!("The change could not be saved: {error}"));
                            }
                            let extension = extension.clone();
                            self.tell_all(&extension, "permissions.onRemoved", &removed, effects);
                            ok(json!(!removed.is_empty()))
                        }
                        Err(error) => fail(error),
                    },
                }
            }
            _ if namespace == "windows" => self.windows_call(caller, id, name, args, tabs, effects),
            _ if namespace == "declarativeNetRequest" => {
                self.dnr_call(extension.clone(), name, args)
            }
            _ if namespace == "alarms" => {
                let now = self.now();
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                if !ext.access.has("alarms") {
                    return fail("The \"alarms\" permission is required.");
                }
                let alarms = &mut ext.alarms;
                match name {
                    "create" => match alarms.create(arg(0), arg(1), now) {
                        Ok(()) => Outcome::Now(Ok(None)),
                        Err(error) => fail(error),
                    },
                    "get" => Outcome::Now(Ok(alarms.get(arg(0)).map(|alarm| alarm.to_json()))),
                    "getAll" => ok(Value::Array(
                        alarms
                            .all()
                            .into_iter()
                            .map(|alarm| alarm.to_json())
                            .collect(),
                    )),
                    "clear" => ok(json!(alarms.clear(arg(0)))),
                    "clearAll" => ok(json!(alarms.clear_all())),
                    _ => fail(format!("{method} is not supported in Velocity yet")),
                }
            }
            // Told by `api.js` when a page begins to listen to
            // `cookies.onChanged` and when none is left to.
            "cookies.listen" | "cookies.unlisten" => {
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                if !ext.access.has("cookies") {
                    return fail("The \"cookies\" permission is required.");
                }
                ext.cookie_listener = method == "cookies.listen";
                Outcome::Now(Ok(None))
            }
            "search.query" => {
                if !self.extensions[extension].access.has("search") {
                    return fail("The \"search\" permission is required.");
                }
                let details = arg(0);
                let Some(text) = details
                    .get("text")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|text| !text.is_empty() && text.chars().count() <= 2048)
                else {
                    return fail("The text to search for is needed.");
                };
                let new_tab = match details.get("disposition").and_then(Value::as_str) {
                    None | Some("CURRENT_TAB") => false,
                    // A window of its own is a tab here.
                    Some("NEW_TAB" | "NEW_WINDOW") => true,
                    Some(_) => return fail("Invalid disposition."),
                };
                let tab = details.get("tabId").and_then(Value::as_u64);
                if new_tab && tab.is_some() {
                    return fail("A tab cannot be given for a new tab.");
                }
                self.request(
                    caller,
                    id,
                    Request::Search {
                        text: text.to_string(),
                        new_tab,
                        tab,
                    },
                    effects,
                )
            }
            "identity.launchWebAuthFlow" => {
                if !self.extensions[extension].access.has("identity") {
                    return fail("The \"identity\" permission is required.");
                }
                let details = arg(0);
                let Some(url) = details.get("url").and_then(Value::as_str).filter(|url| {
                    url::Url::parse(url)
                        .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
                }) else {
                    return fail("Invalid url.");
                };
                // Only a person at the page can sign in: with nobody to ask
                // there is nothing to try (the page is not opened unseen).
                if details.get("interactive").and_then(Value::as_bool) != Some(true) {
                    return fail("User interaction required.");
                }
                self.request(
                    caller,
                    id,
                    Request::WebAuth {
                        url: url.to_string(),
                    },
                    effects,
                )
            }
            "downloads.listen" | "downloads.unlisten" | "history.listen" | "history.unlisten"
            | "bookmarks.listen" | "bookmarks.unlisten" => {
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                if !ext.access.has(namespace) {
                    return fail(format!("The \"{namespace}\" permission is required."));
                }
                if name == "listen" {
                    ext.watching.insert(namespace.to_string());
                } else {
                    ext.watching.remove(namespace);
                }
                Outcome::Now(Ok(None))
            }
            "cookies.getAllCookieStores" => {
                if !self.extensions[extension].access.has("cookies") {
                    return fail("The \"cookies\" permission is required.");
                }
                let ids: Vec<u64> = tabs
                    .iter()
                    .filter(|tab| !tab.private)
                    .map(|tab| tab.id)
                    .collect();
                ok(json!([{"id": super::cookies_api::STORE_ID, "tabIds": ids}]))
            }
            "idle.queryState" => {
                if !self.extensions[extension].access.has("idle") {
                    return fail("The \"idle\" permission is required.");
                }
                let interval = match crate::extensions::idle::interval_of(arg(0)) {
                    Ok(interval) => interval,
                    Err(error) => return fail(error),
                };
                match crate::extensions::idle::state(interval) {
                    Ok(state) => ok(json!(state)),
                    Err(error) => fail(error),
                }
            }
            _ if namespace == "sessions" => {
                if !self.extensions[extension].access.has("sessions") {
                    return fail("The \"sessions\" permission is required.");
                }
                match name {
                    "getRecentlyClosed" => {
                        let max = arg(0)
                            .get("maxResults")
                            .and_then(Value::as_u64)
                            .map_or(25, |max| max.min(25) as usize);
                        self.request(
                            caller,
                            id,
                            Request::Sessions(SessionsCall::Recent { max }),
                            effects,
                        )
                    }
                    "restore" => {
                        let session = arg(0).as_str().map(str::to_string);
                        self.request(
                            caller,
                            id,
                            Request::Sessions(SessionsCall::Restore { id: session }),
                            effects,
                        )
                    }
                    _ => fail(format!("{method} is not supported in Velocity yet")),
                }
            }
            _ if namespace == "offscreen" => {
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                if !ext.access.has("offscreen") {
                    return fail("The \"offscreen\" permission is required.");
                }
                match name {
                    "createDocument" => {
                        let parameters = arg(0);
                        let Some(path) = parameters.get("url").and_then(Value::as_str) else {
                            return fail("The url of the document is needed.");
                        };
                        let reasons = parameters.get("reasons").and_then(Value::as_array);
                        if reasons.is_none_or(|reasons| reasons.is_empty()) {
                            return fail("At least one reason is needed.");
                        }
                        if parameters
                            .get("justification")
                            .and_then(Value::as_str)
                            .is_none_or(str::is_empty)
                        {
                            return fail("A justification is needed.");
                        }
                        let Some(path) = content_scripts::inner_path(path) else {
                            return fail("The url must be a page of the extension.");
                        };
                        if !ext.has_file(&path) {
                            return fail(
                                "The page of the document is not a file of the extension.",
                            );
                        }
                        if ext.offscreen {
                            return fail("Only a single offscreen document may be created.");
                        }
                        ext.offscreen = true;
                        let address = format!("chrome-extension://{extension}/{path}");
                        self.request(
                            caller,
                            id,
                            Request::Offscreen(OffscreenOp::Create(address)),
                            effects,
                        )
                    }
                    "closeDocument" => {
                        if !ext.offscreen {
                            return fail("No current offscreen document.");
                        }
                        ext.offscreen = false;
                        self.request(caller, id, Request::Offscreen(OffscreenOp::Close), effects)
                    }
                    _ => fail(format!("{method} is not supported in Velocity yet")),
                }
            }
            _ if namespace == "history"
                || namespace == "bookmarks"
                || namespace == "topSites"
                || namespace == "downloads" =>
            {
                if !self.extensions[extension].access.has(namespace) {
                    return fail(format!("The \"{namespace}\" permission is required."));
                }
                // A private window's history is nobody's: an extension
                // allowed there reads the same profile's, no more.
                match crate::extensions::data_api::parse(namespace, name, args) {
                    Ok(call) => self.request(caller, id, Request::Data(call), effects),
                    Err(error) => fail(error),
                }
            }
            _ if namespace == "cookies" => {
                let ext = &self.extensions[extension];
                if !ext.access.has("cookies") {
                    return fail("The \"cookies\" permission is required.");
                }
                let call = match super::cookies_api::parse(name, arg(0)) {
                    Ok(call) => call,
                    Err(error) => return fail(error),
                };
                let url = match &call {
                    super::cookies_api::Call::Get { url, .. }
                    | super::cookies_api::Call::Remove { url, .. }
                    | super::cookies_api::Call::Set(super::cookies_api::Set { url, .. }) => {
                        Some(url.clone())
                    }
                    super::cookies_api::Call::GetAll(filter) => filter.url.clone(),
                };
                if let Some(url) = url {
                    if !ext.access.may_access(&url, None) {
                        return fail(format!("No host permission for cookies at url: \"{url}\"."));
                    }
                }
                self.request(caller, id, Request::Cookies(call), effects)
            }
            _ if namespace == "notifications" => {
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                if !ext.access.has("notifications") {
                    return fail("The \"notifications\" permission is required.");
                }
                // The most an extension has shown at once.
                const MOST: usize = 50;
                match name {
                    "create" | "update" => {
                        let (Some(notification_id), options) = (arg(0).as_str(), arg(1)) else {
                            return fail("The id of a notification is needed.");
                        };
                        let words = |key: &str| options.get(key).and_then(Value::as_str);
                        if name == "create" {
                            let kind = words("type");
                            let (Some(title), Some(message)) = (words("title"), words("message"))
                            else {
                                return fail("Some of the required properties are missing: type, iconUrl, title and message.");
                            };
                            if !matches!(kind, Some("basic" | "image" | "list" | "progress")) {
                                return fail("Some of the required properties are missing: type, iconUrl, title and message.");
                            }
                            if !ext.notifications.contains_key(notification_id)
                                && ext.notifications.len() >= MOST
                            {
                                return fail("Too many notifications are shown at once.");
                            }
                            ext.notifications.insert(
                                notification_id.to_string(),
                                (title.to_string(), message.to_string()),
                            );
                            return self.request(
                                caller,
                                id,
                                Request::Notify {
                                    title: title.to_string(),
                                    message: message.to_string(),
                                },
                                effects,
                            );
                        }
                        // update: what changed is kept; whether there was one.
                        match ext.notifications.get_mut(notification_id) {
                            Some(kept) => {
                                if let Some(title) = words("title") {
                                    kept.0 = title.to_string();
                                }
                                if let Some(message) = words("message") {
                                    kept.1 = message.to_string();
                                }
                                ok(json!(true))
                            }
                            None => ok(json!(false)),
                        }
                    }
                    "clear" => ok(json!(arg(0)
                        .as_str()
                        .is_some_and(|id| ext.notifications.remove(id).is_some()))),
                    "getAll" => ok(Value::Object(
                        ext.notifications
                            .keys()
                            .map(|id| (id.clone(), json!(true)))
                            .collect(),
                    )),
                    "getPermissionLevel" => ok(json!("granted")),
                    _ => fail(format!("{method} is not supported in Velocity yet")),
                }
            }
            _ if namespace == "contextMenus" => {
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                if !ext.access.has("contextMenus") {
                    return fail("The \"contextMenus\" permission is required.");
                }
                let result = match name {
                    "create" => ext.menus.create(arg(0)),
                    "update" => ext.menus.update(arg(0), arg(1)),
                    "remove" => ext.menus.remove(arg(0)),
                    "removeAll" => {
                        ext.menus.remove_all();
                        Ok(())
                    }
                    _ => return fail(format!("{method} is not supported in Velocity yet")),
                };
                match result {
                    Ok(()) => Outcome::Now(Ok(None)),
                    Err(error) => fail(error),
                }
            }
            "management.getSelf" => {
                let ext = &self.extensions[extension];
                let manifest = &ext.manifest;
                let messages = super::i18n::Messages::load(
                    &ext.files_dir,
                    "en",
                    manifest.default_locale.as_deref(),
                );
                let text = |text: &str| match Manifest::message_key(text) {
                    Some(key) => messages.get(key, &[], &ext.id),
                    None => text.to_string(),
                };
                ok(json!({
                    "id": ext.id,
                    "name": text(&manifest.name),
                    "description": text(&manifest.description),
                    "version": manifest.version,
                    "mayDisable": true,
                    "enabled": true,
                    "isApp": false,
                    "type": "extension",
                    "installType": "normal",
                    "offlineEnabled": false,
                    "optionsUrl": manifest.options_page.as_ref().map_or(String::new(), |page| {
                        format!("chrome-extension://{}/{}", ext.id, page.trim_start_matches('/'))
                    }),
                    "permissions": manifest.permissions,
                    "hostPermissions": manifest.hosts,
                }))
            }
            "runtime.getPlatformInfo" => ok(json!({
                "os": if cfg!(windows) { "win" } else if cfg!(target_os = "macos") { "mac" } else { "linux" },
                "arch": if cfg!(target_arch = "aarch64") { "arm64" } else if cfg!(target_arch = "x86") { "x86-32" } else { "x86-64" },
                "nacl_arch": if cfg!(target_arch = "aarch64") { "arm" } else if cfg!(target_arch = "x86") { "x86-32" } else { "x86-64" },
            })),
            _ if namespace == "webNavigation" => {
                let ext = &self.extensions[extension];
                if !ext.access.has("webNavigation") {
                    return fail("The \"webNavigation\" permission is required.");
                }
                let details = arg(0);
                let Some(tab) = details.get("tabId").and_then(Value::as_u64) else {
                    return fail("tabId must be a tab's number");
                };
                // A tab it may not see is one that is not there.
                let Some(found) = self.visible_tab(extension, tab, tabs) else {
                    return Outcome::Now(Ok(Some(Value::Null)));
                };
                let frame = super::web_navigation::frame(&found.url, false);
                match name {
                    "getFrame" => match details.get("frameId").and_then(Value::as_u64) {
                        Some(0) | None => ok(frame),
                        // Frames are not known on this engine.
                        Some(_) => Outcome::Now(Ok(Some(Value::Null))),
                    },
                    "getAllFrames" => ok(json!([frame])),
                    _ => fail(format!("{method} is not supported in Velocity yet")),
                }
            }
            _ if namespace == "scripting" => {
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                if !ext.access.has("scripting") {
                    return fail("The \"scripting\" permission is required.");
                }
                if matches!(name, "executeScript" | "insertCSS" | "removeCSS") {
                    return self.execute(caller, id, name, arg(0), tabs, effects);
                }
                let exists = |path: &str| ext.has_file(path);
                let mut scripts = ext.scripts.clone();
                let result = match name {
                    "getRegisteredContentScripts" => return ok(scripts.get(arg(0))),
                    "registerContentScripts" => scripts.register(arg(0), &exists),
                    "updateContentScripts" => scripts.update(arg(0), &exists),
                    "unregisterContentScripts" => scripts.unregister(arg(0)),
                    _ => return fail(format!("{method} is not supported in Velocity yet")),
                };
                if let Err(error) = result {
                    return fail(error);
                }
                if let Err(error) = scripting::save(&ext.data_dir, &scripts) {
                    return fail(format!("The change could not be saved: {error}"));
                }
                ext.scripts = scripts;
                Outcome::Now(Ok(None))
            }
            _ if namespace == "action" => {
                let ext = self
                    .extensions
                    .get_mut(extension)
                    .expect("checked in from_part");
                match &mut ext.action {
                    // Their setters answer nothing: undefined, not null.
                    Some(action) => Outcome::Now(
                        action
                            .call(name, args)
                            .map(|value| (!value.is_null()).then_some(value)),
                    ),
                    None => fail("This extension has no button."),
                }
            }
            _ => fail(format!("{method} is not supported in Velocity yet")),
        }
    }

    fn dnr_call(&mut self, extension: String, name: &str, args: &[Value]) -> Outcome {
        let arg = |index: usize| args.get(index).unwrap_or(&Value::Null);
        let Some(ext) = self.extensions.get_mut(&extension) else {
            return fail("No extension.");
        };
        if !ext.access.has("declarativeNetRequest")
            && !ext.access.has("declarativeNetRequestWithHostAccess")
        {
            return fail("The \"declarativeNetRequest\" permission is required.");
        }
        let rules = &mut ext.net_rules;
        let before = rules.clone();
        let changed = match name {
            "getDynamicRules" => return ok(rules.listed(false, arg(0))),
            "getSessionRules" => return ok(rules.listed(true, arg(0))),
            "getEnabledRulesets" => return ok(json!(rules.enabled_ids())),
            "getAvailableStaticRuleCount" => {
                let used: usize = rules
                    .static_sets
                    .values()
                    .filter(|(on, _)| *on)
                    .map(|(_, set)| set.len())
                    .sum();
                return ok(json!(300_000usize.saturating_sub(used)));
            }
            "isRegexSupported" => {
                let options = arg(0);
                let Some(regex) = options.get("regex").and_then(Value::as_str) else {
                    return fail("regexOptions.regex must be text");
                };
                let case_sensitive = options
                    .get("isCaseSensitive")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                return ok(match super::dnr::compile_regex(regex, case_sensitive) {
                    Ok(_) => json!({"isSupported": true}),
                    Err(refused) => json!({"isSupported": false, "reason": refused.as_str()}),
                });
            }
            "updateSessionRules" => {
                return match rules.update(true, arg(0)) {
                    Ok(()) => Outcome::Now(Ok(None)),
                    Err(error) => fail(error),
                }
            }
            "updateDynamicRules" => rules.update(false, arg(0)),
            "updateEnabledRulesets" => rules.set_enabled(arg(0)),
            _ => {
                return fail(format!(
                    "declarativeNetRequest.{name} is not supported in Velocity yet"
                ))
            }
        };
        match changed {
            Err(error) => fail(error),
            Ok(()) => {
                if let Err(error) = ext.save_net_rules() {
                    // Not kept: not made either.
                    ext.net_rules = before;
                    return fail(format!("The change could not be saved: {error}"));
                }
                Outcome::Now(Ok(None))
            }
        }
    }

    /// What the extensions' network rules do with a request (`private`: it
    /// is a private tab's): block it, send it elsewhere, or nothing.
    /// The extensions with the `webRequest` permission that may see the
    /// request hear of it (`webRequest.onBeforeRequest`, to observe: a
    /// listener cannot block or change it).
    pub fn web_request_seen(
        &self,
        request: &super::dnr::RequestInfo,
        id: u64,
        private: bool,
    ) -> Effects {
        let mut effects = Effects::default();
        if !matches!(request.url.scheme(), "http" | "https" | "ws" | "wss") {
            return effects;
        }
        let details = json!({
            "requestId": id.to_string(),
            "url": request.url.as_str(),
            "method": request.method,
            "frameId": 0,
            "parentFrameId": -1,
            "tabId": request.tab.map_or(json!(-1), |tab| json!(tab)),
            "type": request.resource_type.as_str(),
            "timeStamp": self.now(),
            "documentLifecycle": "active",
        });
        let headers: Vec<Value> = request
            .headers
            .iter()
            .map(|(name, value)| json!({"name": name, "value": value}))
            .collect();
        let mut with_headers = details.clone();
        with_headers["requestHeaders"] = Value::Array(headers);
        let messages = [
            json!({"type": "event", "name": "webRequest.onBeforeRequest", "args": [details]}),
            json!({"type": "event", "name": "webRequest.onBeforeSendHeaders", "args": [with_headers.clone()]}),
            json!({"type": "event", "name": "webRequest.onSendHeaders", "args": [with_headers]}),
        ];
        for ext in self.extensions.values() {
            if !ext.access.has("webRequest")
                || (private && !ext.access.private_allowed)
                || !ext.access.may_access(request.url.as_str(), request.tab)
            {
                continue;
            }
            for part in self.router.running_of(&ext.id) {
                if !matches!(part.place, Place::ContentScript { .. }) {
                    for message in &messages {
                        effects.to(&part, message.clone());
                    }
                }
            }
        }
        effects
    }

    /// A response came (see [`Host::response_seen`](super::host::Host)):
    /// told to the extensions with `webRequest` that may see its address.
    #[allow(clippy::too_many_arguments)]
    pub fn web_response_seen(
        &self,
        tab: u64,
        url: &str,
        method: &str,
        id: u64,
        kind: &str,
        status: u16,
        headers: &[(String, String)],
        private: bool,
    ) -> Effects {
        let mut effects = Effects::default();
        if !url.starts_with("http") && !url.starts_with("ws") {
            return effects;
        }
        let reason = http::StatusCode::from_u16(status)
            .ok()
            .and_then(|code| code.canonical_reason())
            .unwrap_or("");
        let details = json!({
            "requestId": id.to_string(),
            "url": url,
            "method": method,
            "frameId": 0,
            "parentFrameId": -1,
            "tabId": tab,
            "type": kind,
            "timeStamp": self.now(),
            "statusCode": status,
            "statusLine": format!("HTTP/1.1 {status} {reason}").trim_end().to_string(),
            "responseHeaders": headers
                .iter()
                .map(|(name, value)| json!({"name": name, "value": value}))
                .collect::<Vec<_>>(),
            "fromCache": false,
        });
        let mut messages = vec![
            json!({"type": "event", "name": "webRequest.onHeadersReceived", "args": [details.clone()]}),
            json!({"type": "event", "name": "webRequest.onResponseStarted", "args": [details.clone()]}),
        ];
        if matches!(status, 301 | 302 | 303 | 307 | 308) {
            let location = headers
                .iter()
                .find(|(name, _)| name.eq_ignore_ascii_case("location"))
                .and_then(|(_, value)| url::Url::parse(url).ok()?.join(value).ok());
            if let Some(location) = location {
                let mut redirect = details.clone();
                redirect["redirectUrl"] = json!(location.as_str());
                messages.push(
                    json!({"type": "event", "name": "webRequest.onBeforeRedirect", "args": [redirect]}),
                );
            }
        }
        for ext in self.extensions.values() {
            if !ext.access.has("webRequest")
                || (private && !ext.access.private_allowed)
                || !ext.access.may_access(url, Some(tab))
            {
                continue;
            }
            for part in self.router.running_of(&ext.id) {
                if !matches!(part.place, Place::ContentScript { .. }) {
                    for message in &messages {
                        effects.to(&part, message.clone());
                    }
                }
            }
        }
        effects
    }

    pub fn net_request(
        &mut self,
        request: &super::dnr::RequestInfo,
        private: bool,
    ) -> Option<NetAction> {
        use super::dnr::{best, header_edits_for, redirected, Action, ResourceType};
        if !matches!(request.url.scheme(), "http" | "https" | "ws" | "wss") {
            return None;
        }
        let address = request.url.as_str();
        // The strongest action so far: a block (3), a redirect (2), an
        // upgrade (1).
        let mut outcome: Option<(u8, NetAction)> = None;
        for ext in self.extensions.values() {
            let plain = ext.access.has("declarativeNetRequest");
            if !plain && !ext.access.has("declarativeNetRequestWithHostAccess") {
                continue;
            }
            if private && !ext.access.private_allowed {
                continue;
            }
            let Some(rule) = best(ext.net_rules.applying(), request) else {
                if request.resource_type == ResourceType::MainFrame {
                    if let Some(tab) = request.tab {
                        self.allowed_pages.remove(&(ext.id.clone(), tab));
                    }
                }
                continue;
            };
            let host_access = ext.access.may_access(address, request.tab);
            if !plain && !host_access {
                continue;
            }
            // A page an allowAllRequests rule let through: only a rule of a
            // higher priority acts on its requests.
            if let Some(tab) = request.tab {
                let key = (ext.id.clone(), tab);
                if request.resource_type == ResourceType::MainFrame {
                    self.allowed_pages.remove(&key);
                    if rule.action == Action::AllowAllRequests {
                        self.allowed_pages.insert(key, rule.priority);
                        continue;
                    }
                } else if self
                    .allowed_pages
                    .get(&key)
                    .is_some_and(|priority| rule.priority <= *priority)
                {
                    continue;
                }
            }
            let action = match &rule.action {
                Action::Allow | Action::AllowAllRequests | Action::ModifyHeaders(_) => continue,
                Action::Block => (3, NetAction::Block),
                Action::UpgradeScheme => {
                    let scheme = match request.url.scheme() {
                        "http" => "https",
                        "ws" => "wss",
                        _ => continue,
                    };
                    let mut upgraded = request.url.clone();
                    if upgraded.set_scheme(scheme).is_err() {
                        continue;
                    }
                    (1, NetAction::Redirect(upgraded.to_string()))
                }
                Action::Redirect(redirect) => {
                    // A redirect needs access to the address, as in Chrome.
                    if !host_access {
                        continue;
                    }
                    match redirected(redirect, request.url, &ext.id) {
                        Some(to) if to != address => (2, NetAction::Redirect(to)),
                        _ => continue,
                    }
                }
            };
            // Across extensions: a block, then a redirect, then an upgrade
            // (the first extension's, of equal ones).
            if outcome.as_ref().is_none_or(|(rank, _)| action.0 > *rank) {
                outcome = Some(action);
            }
        }
        // A request nothing stops or sends elsewhere goes on with the
        // header changes of the rules (only for a site the extension has
        // host access to, as in Chrome).
        if outcome.is_none() {
            let mut edits = Vec::new();
            for ext in self.extensions.values() {
                let plain = ext.access.has("declarativeNetRequest");
                if (!plain && !ext.access.has("declarativeNetRequestWithHostAccess"))
                    || (private && !ext.access.private_allowed)
                    || !ext.access.may_access(address, request.tab)
                {
                    continue;
                }
                // Only rules above an allow rule's priority (or above that of
                // the page an allowAllRequests rule let through) act.
                let allowed = best(ext.net_rules.applying(), request)
                    .filter(|rule| matches!(rule.action, Action::Allow | Action::AllowAllRequests))
                    .map(|rule| rule.priority);
                let page = request
                    .tab
                    .and_then(|tab| self.allowed_pages.get(&(ext.id.clone(), tab)))
                    .copied();
                let floor = allowed.max(page);
                edits.extend(header_edits_for(ext.net_rules.applying(), request, floor));
            }
            if !edits.is_empty() {
                return Some(NetAction::ModifyHeaders(edits));
            }
        }
        outcome.map(|(_, action)| action)
    }

    fn windows_call(
        &mut self,
        caller: &Caller,
        id: u64,
        name: &str,
        args: &[Value],
        tabs: &[TabInfo],
        effects: &mut Effects,
    ) -> Outcome {
        use crate::extensions::windows::{target_of, Request as Asked, Target};
        let extension = caller.endpoint.extension.clone();
        let Some(ext) = self.extensions.get(&extension) else {
            return fail("No extension.");
        };
        let asked = match Asked::parse(name, args, &caller.url) {
            Ok(asked) => asked,
            Err(error) => return fail(error),
        };
        let private_allowed = ext.access.private_allowed;
        let visible: Vec<u64> = self
            .windows
            .iter()
            .filter(|window| !window.private || private_allowed)
            .map(|window| window.id)
            .collect();
        let known = |id: i64| u64::try_from(id).ok().filter(|id| visible.contains(id));
        let populated = |id: u64, populate: bool| -> Option<Value> {
            let mut value = self.window_value(&extension, id, tabs)?;
            if !populate {
                if let Some(fields) = value.as_object_mut() {
                    fields.remove("tabs");
                }
            }
            Some(value)
        };
        match asked {
            Asked::Get {
                id: window,
                populate,
            } => match known(window).and_then(|w| populated(w, populate)) {
                Some(value) => ok(value),
                None => fail(format!("No window with id: {window}.")),
            },
            Asked::GetCurrent { populate, .. } => {
                let current = if name == "getLastFocused" {
                    caller.windows.last_focused
                } else {
                    caller.windows.current.or(caller.windows.last_focused)
                };
                match current
                    .filter(|w| visible.contains(w))
                    .and_then(|w| populated(w, populate))
                {
                    Some(value) => ok(value),
                    None => fail("No current window"),
                }
            }
            Asked::GetAll { populate, types } => ok(Value::Array(
                self.windows
                    .iter()
                    .filter(|window| visible.contains(&window.id))
                    .filter(|window| {
                        types.as_ref().is_none_or(|types| {
                            types.iter().any(|kind| kind == window.kind.as_str())
                        })
                    })
                    .filter_map(|window| populated(window.id, populate))
                    .collect(),
            )),
            Asked::Create { ref url, .. } => {
                if let Some(url) = url {
                    if target_of(url, &extension) == Target::Refused {
                        return fail(format!("The address {url:?} cannot be opened in a window."));
                    }
                }
                self.request(caller, id, Request::Window(asked), effects)
            }
            Asked::Update { id: window, .. } | Asked::Remove { id: window } => {
                if known(window).is_none() {
                    return fail(format!("No window with id: {window}."));
                }
                self.request(caller, id, Request::Window(asked), effects)
            }
            _ => fail(format!("chrome.windows.{name} is not offered")),
        }
    }

    fn request(
        &mut self,
        caller: &Caller,
        id: u64,
        request: Request,
        effects: &mut Effects,
    ) -> Outcome {
        effects.requests.push(Pending {
            to: caller.endpoint.clone(),
            id,
            request,
        });
        Outcome::Later
    }

    /// A tab the extension may know of: private ones only if it is allowed
    /// in private windows.
    fn visible_tab<'a>(
        &self,
        extension: &str,
        tab: u64,
        tabs: &'a [TabInfo],
    ) -> Option<&'a TabInfo> {
        let private_allowed = self.extensions.get(extension)?.access.private_allowed;
        tabs.iter()
            .find(|each| each.id == tab && (private_allowed || !each.private))
    }

    /// The tab a call without one is about: a content script's own, or the
    /// active one of the caller's window.
    fn active_tab(&self, caller: &Caller, tabs: &[TabInfo]) -> Option<u64> {
        if let Place::ContentScript { tab, .. } = caller.endpoint.place {
            return Some(tab);
        }
        let window = caller.windows.current?;
        tabs.iter()
            .find(|tab| tab.window_id == window && tab.active)
            .map(|tab| tab.id)
    }

    fn open_port(
        &mut self,
        caller: &Caller,
        other: Endpoint,
        name: &str,
        tabs: &[TabInfo],
        effects: &mut Effects,
    ) -> Outcome {
        if other == caller.endpoint {
            return fail(NO_RECEIVER);
        }
        match self.router.connect(caller.endpoint.clone(), other, name) {
            Some(port) => {
                let sender = self.sender_json(caller, tabs);
                effects.to(
                    &port.other,
                    json!({"type": "port.open", "port": port.id, "name": port.name, "sender": sender}),
                );
                ok(json!(port.id))
            }
            None => fail(NO_RECEIVER),
        }
    }

    fn storage_call(
        &mut self,
        caller: &Caller,
        area: Area,
        name: &str,
        args: &[Value],
        effects: &mut Effects,
    ) -> Outcome {
        let extension = caller.endpoint.extension.clone();
        let ext = self
            .extensions
            .get_mut(&extension)
            .expect("checked in from_part");
        if !ext.access.has("storage") {
            return fail("The \"storage\" permission is required.");
        }
        let from_content = matches!(caller.endpoint.place, Place::ContentScript { .. });
        let arg = args.first().unwrap_or(&Value::Null);
        if name == "setAccessLevel" {
            // As in Chrome: only the extension's own pages say, and only
            // of its session storage.
            if from_content {
                return fail("Access to storage is not allowed from this context.");
            }
            if area != Area::Session {
                return fail(format!(
                    "storage.{}.setAccessLevel is not supported: only session storage has access levels",
                    area.name()
                ));
            }
            ext.session_for_content_scripts =
                match arg.get("accessLevel").and_then(Value::as_str) {
                    Some("TRUSTED_CONTEXTS") => false,
                    Some("TRUSTED_AND_UNTRUSTED_CONTEXTS") => true,
                    _ => return fail(
                        "accessLevel must be TRUSTED_CONTEXTS or TRUSTED_AND_UNTRUSTED_CONTEXTS",
                    ),
                };
            return ok(Value::Null);
        }
        if area == Area::Session && from_content && !ext.session_for_content_scripts {
            return fail("Access to storage is not allowed from this context.");
        }
        let changes = match name {
            "get" => {
                return match ext.area(area).get(arg) {
                    Ok(value) => ok(value),
                    Err(error) => fail(error.0),
                }
            }
            "getBytesInUse" => {
                return match ext.area(area).bytes_in_use(arg) {
                    Ok(bytes) => ok(json!(bytes)),
                    Err(error) => fail(error.0),
                }
            }
            "set" => ext.area(area).set(area, arg),
            "remove" => ext.area(area).remove(arg),
            "clear" => Ok(ext.area(area).clear()),
            _ => return fail(format!("storage.{}.{name} is not supported", area.name())),
        };
        let changes = match changes {
            Ok(changes) => changes,
            Err(error) => return fail(error.0),
        };
        if !changes.is_empty() {
            let kept = ext.area(area).clone();
            if let Err(error) = storage::save(&ext.data_dir, area, &kept) {
                return fail(format!("The change could not be saved: {error}"));
            }
            let event = json!({
                "type": "event",
                "name": "storage.onChanged",
                "args": [changes_json(&changes), area.name()],
            });
            let session_open = ext.session_for_content_scripts;
            for part in self.router.running_of(&extension) {
                let content = matches!(part.place, Place::ContentScript { .. });
                if content && ((area == Area::Session && !session_open) || !self.trusted(&part)) {
                    continue;
                }
                effects.to(&part, event.clone());
            }
        }
        Outcome::Now(Ok(None))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    fn runtime(manifest: &str, dir: &std::path::Path) -> Runtime {
        let manifest = Manifest::parse(manifest.as_bytes()).unwrap();
        let access = Access::of(&manifest, None, false);
        let mut runtime = Runtime::default();
        runtime.add(Extension::new(
            ID.into(),
            dir.join("files"),
            dir.to_path_buf(),
            manifest,
            access,
        ));
        runtime
    }

    fn part(place: Place) -> Endpoint {
        Endpoint {
            extension: ID.into(),
            place,
        }
    }

    fn caller(place: Place, url: &str) -> Caller {
        Caller {
            endpoint: part(place),
            url: url.into(),
            windows: WindowsOfCaller {
                current: Some(1),
                last_focused: Some(1),
            },
        }
    }

    fn call(id: u64, method: &str, args: Value) -> Value {
        json!({"type": "call", "id": id, "method": method, "args": args})
    }

    fn tab(id: u64, url: &str, active: bool, private: bool) -> TabInfo {
        TabInfo {
            id,
            window_id: 1,
            url: url.into(),
            title: format!("Tab {id}"),
            active,
            private,
            ..TabInfo::default()
        }
    }

    fn temp(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("velocity-calls-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    const SKIP: &str = r#"{"manifest_version":3,"name":"Skip","version":"1",
        "permissions":["storage"],"host_permissions":["https://*.youtube.com/*"],
        "background":{"service_worker":"bg.js"},
        "action":{"default_popup":"popup.html"},"options_page":"options.html",
        "content_scripts":[{"matches":["https://*.youtube.com/*"],"js":["c.js"]}]}"#;

    #[test]
    fn storage_answers_saves_and_tells_every_part() {
        let dir = temp("storage");
        let mut runtime = runtime(SKIP, &dir);
        runtime.content_script_storage = ContentScriptStorage::SealedOnly;
        let background = part(Place::Background);
        let content = part(Place::ContentScript { tab: 3, frame: 0 });
        runtime.part_started(background.clone());
        runtime.part_started(content.clone());
        let from = caller(
            Place::ContentScript { tab: 3, frame: 0 },
            "https://www.youtube.com/",
        );

        // A content script whose channel the page can reach is the page:
        // no storage, and no news of its changes.
        let effects = runtime.from_part(&from, &call(9, "storage.local.get", json!([null])), &[]);
        assert_eq!(effects.send[0].1["type"], "error");
        let background_caller =
            caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let effects = runtime.from_part(
            &background_caller,
            &call(10, "storage.local.set", json!([{"secret": 1}])),
            &[],
        );
        assert!(effects.send.iter().all(|(to, _)| *to != content));
        runtime.from_part(
            &background_caller,
            &call(11, "storage.local.remove", json!(["secret"])),
            &[],
        );
        // A message never makes itself sealed: only the engine's layer does.
        runtime.part_sealed(&content);

        let effects = runtime.from_part(
            &from,
            &call(1, "storage.local.set", json!([{"on": true}])),
            &[],
        );
        assert!(effects
            .send
            .contains(&(content.clone(), json!({"type": "result", "id": 1}))));
        let event = json!({"type": "event", "name": "storage.onChanged",
            "args": [{"on": {"newValue": true}}, "local"]});
        assert!(effects.send.contains(&(background.clone(), event.clone())));
        assert!(effects.send.contains(&(content.clone(), event)));
        assert!(dir.join("storage-local.json").exists());

        // Read back by a fresh runtime from the file.
        let mut again = super::tests::runtime(SKIP, &dir);
        again.content_script_storage = ContentScriptStorage::SealedOnly;
        again.part_started(content.clone());
        again.part_sealed(&content);
        let effects = again.from_part(&from, &call(2, "storage.local.get", json!(["on"])), &[]);
        assert_eq!(
            effects.send,
            vec![(
                content.clone(),
                json!({"type": "result", "id": 2, "value": {"on": true}})
            )]
        );
        // Setting the same value again changes nothing and tells nobody.
        let effects = again.from_part(
            &from,
            &call(3, "storage.local.set", json!([{"on": true}])),
            &[],
        );
        assert_eq!(effects.send.len(), 1);
        // session is not for content scripts.
        let effects = again.from_part(&from, &call(4, "storage.session.get", json!([null])), &[]);
        assert_eq!(effects.send[0].1["type"], "error");
        let _ = std::fs::remove_dir_all(&dir);

        // Without the permission there is no storage.
        let dir = temp("nostorage");
        let mut bare = runtime_without_storage(&dir);
        let effects = bare.from_part(
            &caller(Place::Background, "chrome-extension://x/"),
            &call(1, "storage.local.get", json!([])),
            &[],
        );
        assert_eq!(effects.send[0].1["type"], "error");
    }

    #[test]
    fn content_scripts_have_their_extension_s_storage_when_granted() {
        let dir = temp("granted");
        let mut runtime = runtime(SKIP, &dir);
        assert_eq!(
            runtime.content_script_storage,
            ContentScriptStorage::Granted
        );
        let background = part(Place::Background);
        let content = part(Place::ContentScript { tab: 3, frame: 0 });
        runtime.part_started(background.clone());
        runtime.part_started(content.clone());
        let from = caller(
            Place::ContentScript { tab: 3, frame: 0 },
            "https://www.youtube.com/",
        );
        // Not sealed: granted all the same.
        let effects = runtime.from_part(
            &from,
            &call(1, "storage.local.set", json!([{"user": "a"}])),
            &[],
        );
        assert!(effects
            .send
            .contains(&(content.clone(), json!({"type": "result", "id": 1}))));
        let event = json!({"type": "event", "name": "storage.onChanged",
            "args": [{"user": {"newValue": "a"}}, "local"]});
        assert!(effects.send.contains(&(background.clone(), event.clone())));
        assert!(effects.send.contains(&(content.clone(), event)));
        let effects = runtime.from_part(&from, &call(2, "storage.local.get", json!(["user"])), &[]);
        assert_eq!(
            effects.send,
            vec![(
                content.clone(),
                json!({"type": "result", "id": 2, "value": {"user": "a"}})
            )]
        );
        // Still not session, and nothing beyond messaging and storage.
        let effects = runtime.from_part(&from, &call(3, "storage.session.get", json!([null])), &[]);
        assert_eq!(effects.send[0].1["type"], "error");
        let effects = runtime.from_part(&from, &call(4, "tabs.query", json!([{}])), &[]);
        assert_eq!(effects.send[0].1["type"], "error");
        // Another extension's content script does not reach this one's.
        let other = Caller {
            endpoint: Endpoint {
                extension: "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb".into(),
                place: Place::ContentScript { tab: 3, frame: 0 },
            },
            ..from.clone()
        };
        let effects =
            runtime.from_part(&other, &call(5, "storage.local.get", json!(["user"])), &[]);
        assert!(effects
            .send
            .iter()
            .all(|(_, out)| out.get("value") != Some(&json!({"user": "a"}))));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn session_storage_opens_to_content_scripts_when_the_extension_says() {
        let dir = temp("session-level");
        let mut runtime = runtime(SKIP, &dir);
        let background = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let content_part = part(Place::ContentScript { tab: 3, frame: 0 });
        runtime.part_started(part(Place::Background));
        runtime.part_started(content_part.clone());
        let content = caller(
            Place::ContentScript { tab: 3, frame: 0 },
            "https://www.youtube.com/",
        );
        let error = |effects: &Effects| effects.send[0].1["type"] == "error";
        // Closed by default.
        let effects = runtime.from_part(
            &content,
            &call(1, "storage.session.get", json!([null])),
            &[],
        );
        assert!(error(&effects));
        // A content script cannot open it.
        let level = json!([{"accessLevel": "TRUSTED_AND_UNTRUSTED_CONTEXTS"}]);
        let effects = runtime.from_part(
            &content,
            &call(2, "storage.session.setAccessLevel", level.clone()),
            &[],
        );
        assert!(error(&effects));
        // Only session has levels, and only the two of Chrome.
        let effects = runtime.from_part(
            &background,
            &call(3, "storage.local.setAccessLevel", level.clone()),
            &[],
        );
        assert!(error(&effects));
        let effects = runtime.from_part(
            &background,
            &call(
                4,
                "storage.session.setAccessLevel",
                json!([{"accessLevel": "ALL"}]),
            ),
            &[],
        );
        assert!(error(&effects));
        // The background opens it: the content script reads, writes and
        // hears of its changes.
        let effects = runtime.from_part(
            &background,
            &call(5, "storage.session.setAccessLevel", level),
            &[],
        );
        assert!(!error(&effects));
        let effects = runtime.from_part(
            &background,
            &call(6, "storage.session.set", json!([{"k": 1}])),
            &[],
        );
        assert!(effects
            .send
            .iter()
            .any(|(to, out)| *to == content_part && out["name"] == "storage.onChanged"));
        let effects =
            runtime.from_part(&content, &call(7, "storage.session.get", json!(["k"])), &[]);
        assert_eq!(effects.send[0].1["value"], json!({"k": 1}));
        // And closes it again.
        runtime.from_part(
            &background,
            &call(
                8,
                "storage.session.setAccessLevel",
                json!([{"accessLevel": "TRUSTED_CONTEXTS"}]),
            ),
            &[],
        );
        let effects =
            runtime.from_part(&content, &call(9, "storage.session.get", json!(["k"])), &[]);
        assert!(error(&effects));
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn runtime_without_storage(dir: &std::path::Path) -> Runtime {
        runtime(r#"{"manifest_version":3,"name":"B","version":"1"}"#, dir)
    }

    #[test]
    fn a_message_goes_to_the_extension_s_pages_and_the_first_answer_back() {
        let dir = temp("messages");
        let mut runtime = runtime(SKIP, &dir);
        let background = part(Place::Background);
        let popup = part(Place::Page(8));
        runtime.part_started(background.clone());
        runtime.part_started(popup.clone());
        let tabs = [tab(3, "https://www.youtube.com/watch", true, false)];
        let from = caller(
            Place::ContentScript { tab: 3, frame: 0 },
            "https://www.youtube.com/watch",
        );
        runtime.part_started(from.endpoint.clone());

        let effects = runtime.from_part(
            &from,
            &call(7, "runtime.sendMessage", json!([{"skip": 1}])),
            &tabs,
        );
        assert_eq!(effects.send.len(), 2);
        let (to, delivered) = &effects.send[0];
        assert_eq!(to, &background);
        assert_eq!(delivered["type"], "message");
        assert_eq!(delivered["message"], json!({"skip": 1}));
        assert_eq!(delivered["sender"]["tab"]["id"], 3);
        assert_eq!(delivered["sender"]["frameId"], 0);
        assert_eq!(delivered["sender"]["origin"], "https://www.youtube.com");
        let call_number = delivered["call"].as_u64().unwrap();

        // The popup will not answer; the background does: once, to call 7.
        let popup_caller = caller(
            Place::Page(8),
            &format!("chrome-extension://{ID}/popup.html"),
        );
        let effects = runtime.from_part(
            &popup_caller,
            &json!({"type": "no-answer", "call": call_number}),
            &tabs,
        );
        assert!(effects.send.is_empty());
        let bg_caller = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let effects = runtime.from_part(
            &bg_caller,
            &json!({"type": "answer", "call": call_number, "value": "done"}),
            &tabs,
        );
        assert_eq!(
            effects.send,
            vec![(
                from.endpoint.clone(),
                json!({"type": "result", "id": 7, "value": "done"})
            )]
        );
        let effects = runtime.from_part(
            &bg_caller,
            &json!({"type": "answer", "call": call_number, "value": "again"}),
            &tabs,
        );
        assert!(effects.send.is_empty());

        // Nobody else runs for a message from the background to the tab.
        let effects = runtime.from_part(
            &bg_caller,
            &call(9, "tabs.sendMessage", json!([4, "x", null])),
            &tabs,
        );
        assert_eq!(
            effects.send[0].1,
            json!({"type": "error", "id": 9, "message": "No tab with id: 4."})
        );
        let effects = runtime.from_part(
            &bg_caller,
            &call(10, "tabs.sendMessage", json!([3, "x", null])),
            &tabs,
        );
        assert_eq!(effects.send[0].0, from.endpoint);
        assert_eq!(effects.send[0].1["sender"].get("tab"), None);
    }

    #[test]
    fn ports_open_carry_and_close_with_the_tab() {
        let dir = temp("ports");
        let mut runtime = runtime(SKIP, &dir);
        let background = part(Place::Background);
        runtime.part_started(background.clone());
        let content = caller(
            Place::ContentScript { tab: 3, frame: 0 },
            "https://www.youtube.com/",
        );
        runtime.part_started(content.endpoint.clone());
        let tabs = [tab(3, "https://www.youtube.com/", true, false)];

        let effects = runtime.from_part(
            &content,
            &call(1, "runtime.connect", json!(["skip"])),
            &tabs,
        );
        let open = effects
            .send
            .iter()
            .find(|(to, _)| *to == background)
            .unwrap();
        assert_eq!(open.1["type"], "port.open");
        assert_eq!(open.1["name"], "skip");
        let port = open.1["port"].as_u64().unwrap();
        assert!(effects.send.contains(&(
            content.endpoint.clone(),
            json!({"type": "result", "id": 1, "value": port})
        )));

        let effects = runtime.from_part(
            &content,
            &json!({"type": "port.post", "port": port, "message": 5}),
            &tabs,
        );
        assert_eq!(
            effects.send,
            vec![(
                background.clone(),
                json!({"type": "port.message", "port": port, "message": 5})
            )]
        );
        // Someone not on the port posts nothing.
        let stranger = caller(Place::Page(2), "chrome-extension://x/");
        let effects = runtime.from_part(
            &stranger,
            &json!({"type": "port.post", "port": port, "message": 5}),
            &tabs,
        );
        assert!(effects.send.is_empty());

        let effects = runtime.tab_closed(3);
        assert_eq!(
            effects.send,
            vec![(
                background.clone(),
                json!({"type": "port.closed", "port": port})
            )]
        );

        // No background running: nobody to connect to.
        runtime.part_stopped(&background);
        runtime.part_started(content.endpoint.clone());
        let effects = runtime.from_part(&content, &call(2, "runtime.connect", json!([""])), &tabs);
        assert_eq!(effects.send[0].1["message"], NO_RECEIVER);
    }

    #[test]
    fn tabs_are_seen_as_access_allows_and_changes_go_to_the_browser() {
        let dir = temp("tabs");
        let mut runtime = runtime(SKIP, &dir);
        let popup = caller(
            Place::Page(8),
            &format!("chrome-extension://{ID}/popup.html"),
        );
        let tabs = [
            tab(3, "https://www.youtube.com/", true, false),
            tab(4, "https://example.com/", false, false),
            tab(5, "https://secret.example/", false, true),
        ];
        let effects = runtime.from_part(&popup, &call(1, "tabs.query", json!([{}])), &tabs);
        let found = effects.send[0].1["value"].as_array().unwrap().clone();
        assert_eq!(
            found.len(),
            2,
            "the private tab is not this extension's to see"
        );
        assert_eq!(found[0]["url"], "https://www.youtube.com/");
        assert_eq!(found[1].get("url"), None);

        let effects = runtime.from_part(&popup, &call(2, "tabs.get", json!([5])), &tabs);
        assert_eq!(effects.send[0].1["message"], "No tab with id: 5.");

        let effects = runtime.from_part(
            &popup,
            &call(3, "tabs.update", json!([{"url": "options.html"}])),
            &tabs,
        );
        assert!(effects.send.is_empty());
        assert_eq!(effects.requests.len(), 1);
        let Request::UpdateTab(tab_id, update) = &effects.requests[0].request else {
            panic!("an update");
        };
        assert_eq!(*tab_id, 3, "the active tab of the popup's window");
        assert_eq!(
            update.url.as_deref(),
            Some(&*format!("chrome-extension://{ID}/options.html"))
        );

        let effects = runtime.from_part(
            &popup,
            &call(4, "tabs.create", json!([{"url": "file:///C:/x"}])),
            &tabs,
        );
        assert_eq!(effects.send[0].1["type"], "error");
        let effects = runtime.from_part(&popup, &call(5, "tabs.remove", json!([[4, 5]])), &tabs);
        assert_eq!(effects.send[0].1["message"], "No tab with id: 5.");
        let effects = runtime.from_part(
            &popup,
            &call(6, "runtime.openOptionsPage", json!([])),
            &tabs,
        );
        assert_eq!(
            effects.requests[0].request,
            Request::OpenOptionsPage("options.html".into())
        );
        assert_eq!(answer(6, Ok(None)), json!({"type": "result", "id": 6}));

        // A content script has none of this.
        let content = caller(
            Place::ContentScript { tab: 3, frame: 0 },
            "https://www.youtube.com/",
        );
        let effects = runtime.from_part(&content, &call(7, "tabs.query", json!([{}])), &tabs);
        assert_eq!(effects.send[0].1["type"], "error");
        let effects = runtime.from_part(&content, &call(8, "tabs.nothing", json!([])), &tabs);
        assert_eq!(effects.send[0].1["type"], "error");
        let effects = runtime.from_part(
            &popup,
            &call(9, "pageCapture.saveAsMHTML", json!([])),
            &tabs,
        );
        assert!(effects.send[0].1["message"]
            .as_str()
            .unwrap()
            .contains("not supported"));
    }

    #[test]
    fn the_button_click_gives_the_tab_and_tells_the_background() {
        let dir = temp("button");
        let manifest = r#"{"manifest_version":3,"name":"A","version":"1","permissions":["activeTab"],
            "background":{"service_worker":"bg.js"},"action":{}}"#;
        let mut runtime = runtime(manifest, &dir);
        let background = part(Place::Background);
        runtime.part_started(background.clone());
        let page = tab(4, "https://example.com/", true, false);
        assert!(!runtime.extensions[ID].access.may_access(&page.url, Some(4)));
        let (click, effects) = runtime.button_clicked(ID, &page);
        assert_eq!(click, Click::Clicked);
        assert_eq!(effects.send[0].1["name"], "action.onClicked");
        assert_eq!(effects.send[0].1["args"][0]["url"], "https://example.com/");
        assert!(runtime.extensions[ID].access.may_access(&page.url, Some(4)));
        runtime.tab_navigated(4);
        assert!(!runtime.extensions[ID].access.may_access(&page.url, Some(4)));

        let popup = caller(Place::Page(1), &format!("chrome-extension://{ID}/p.html"));
        let effects = runtime.from_part(
            &popup,
            &call(1, "action.setBadgeText", json!([{"text": "1"}])),
            &[],
        );
        assert_eq!(effects.send[0].1, json!({"type": "result", "id": 1}));
        assert_eq!(
            runtime.extensions[ID]
                .action
                .as_ref()
                .unwrap()
                .shown(None)
                .badge_text,
            "1"
        );
    }

    /// Shaped as Signal Skip 3.0.3's manifest: YouTube is switched on by the
    /// user, which asks for the site and `scripting`, then registers the
    /// content script for it.
    const OPT_IN: &str = r#"{"manifest_version":3,"name":"Opt in","version":"3.0.3",
        "permissions":["storage","activeTab"],"optional_permissions":["scripting"],
        "optional_host_permissions":["*://www.youtube.com/*","*://*.rutube.ru/*"],
        "background":{"service_worker":"background.js"},
        "action":{"default_popup":"popup.html"},
        "content_scripts":[{"matches":["*://*.vk.com/*","*://*.vkvideo.ru/*"],
            "js":["content-scripts/content.js"]}]}"#;

    #[test]
    fn a_site_switched_on_by_the_user_gets_its_content_script() {
        let dir = temp("optin");
        std::fs::create_dir_all(dir.join("files/content-scripts")).unwrap();
        std::fs::write(dir.join("files/content-scripts/content.js"), b"// c").unwrap();
        let mut runtime = runtime(OPT_IN, &dir);
        let background = caller(
            Place::Background,
            &format!("chrome-extension://{ID}/background.js"),
        );
        let popup = caller(
            Place::Page(2),
            &format!("chrome-extension://{ID}/popup.html"),
        );
        runtime.part_started(background.endpoint.clone());
        runtime.part_started(popup.endpoint.clone());
        let watch = "https://www.youtube.com/watch?v=1";
        assert!(runtime.injections(1, watch, true, false).is_empty());
        assert_eq!(
            runtime
                .injections(1, "https://vk.com/video", true, false)
                .len(),
            1
        );

        let youtube = json!({"permissions": ["scripting"], "origins": ["*://www.youtube.com/*"]});
        // Before the user says yes there is no scripting.
        let effects = runtime.from_part(
            &background,
            &call(1, "scripting.getRegisteredContentScripts", json!([])),
            &[],
        );
        assert_eq!(effects.send[0].1["type"], "error");

        let effects = runtime.from_part(
            &popup,
            &call(2, "permissions.request", json!([youtube])),
            &[],
        );
        assert!(effects.send.is_empty());
        let pending = effects.requests[0].clone();
        assert_eq!(
            pending.request,
            Request::AskPermissions(Wanted::from_json(&youtube).unwrap())
        );
        let effects = runtime.permission_decision(&pending, true);
        assert!(effects.send.contains(&(
            popup.endpoint.clone(),
            json!({"type": "result", "id": 2, "value": true})
        )));
        assert!(effects
            .send
            .iter()
            .any(|(to, message)| *to == background.endpoint
                && message["name"] == "permissions.onAdded"
                && message["args"][0]["origins"] == json!(["*://www.youtube.com/*"])));

        // The background syncs: it has it now, and registers the script.
        let effects = runtime.from_part(
            &background,
            &call(3, "permissions.contains", json!([youtube])),
            &[],
        );
        assert_eq!(effects.send[0].1["value"], true);
        let register = json!([[{"id": "opt-in-youtube", "matches": ["*://www.youtube.com/*"],
            "js": ["content-scripts/content.js"], "runAt": "document_idle"}]]);
        let effects = runtime.from_part(
            &background,
            &call(4, "scripting.registerContentScripts", register.clone()),
            &[],
        );
        assert_eq!(effects.send[0].1, json!({"type": "result", "id": 4}));
        let injected = runtime.injections(1, watch, true, false);
        assert_eq!(injected.len(), 1);
        assert_eq!(injected[0].1.js, ["content-scripts/content.js"]);
        assert_eq!(injected[0].1.run_at, content_scripts::RunAt::DocumentIdle);
        assert!(
            runtime.injections(1, watch, true, true).is_empty(),
            "not in private windows"
        );
        assert!(
            runtime.injections(1, watch, false, false).is_empty(),
            "not in frames"
        );

        // The browser starts again: both are still there.
        let mut again = super::tests::runtime(OPT_IN, &dir);
        assert_eq!(again.injections(1, watch, true, false).len(), 1);
        again.part_started(background.endpoint.clone());
        let effects = again.from_part(
            &background,
            &call(5, "scripting.getRegisteredContentScripts", json!([])),
            &[],
        );
        assert_eq!(effects.send[0].1["value"][0]["id"], "opt-in-youtube");

        // Switched off: the site goes, and with it the script's reach.
        let effects = again.from_part(
            &popup,
            &call(6, "permissions.remove", json!([youtube])),
            &[],
        );
        assert!(effects.send.contains(&(
            popup.endpoint.clone(),
            json!({"type": "result", "id": 6, "value": true})
        )));
        assert!(effects
            .send
            .iter()
            .any(|(_, message)| message["name"] == "permissions.onRemoved"));
        assert!(again.injections(1, watch, true, false).is_empty());

        // A no is a false, and a file it does not have is refused.
        let effects = again.from_part(
            &popup,
            &call(7, "permissions.request", json!([youtube])),
            &[],
        );
        let effects = again.permission_decision(&effects.requests[0], false);
        assert_eq!(
            effects.send,
            vec![(
                popup.endpoint.clone(),
                json!({"type": "result", "id": 7, "value": false})
            )]
        );
        let effects = again.from_part(
            &popup,
            &call(
                8,
                "permissions.request",
                json!([{"origins": ["*://example.com/*"]}]),
            ),
            &[],
        );
        assert_eq!(effects.send[0].1["type"], "error");
        let pending = again
            .from_part(
                &popup,
                &call(9, "permissions.request", json!([youtube])),
                &[],
            )
            .requests[0]
            .clone();
        again.permission_decision(&pending, true);
        let effects = again.from_part(
            &background,
            &call(
                10,
                "scripting.registerContentScripts",
                json!([[{"id": "x", "matches": ["*://www.youtube.com/*"], "js": ["missing.js"]}]]),
            ),
            &[],
        );
        assert_eq!(
            effects.send[0].1["message"],
            "Could not load file: 'missing.js'."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tabs_zoom_duplicate_move_and_the_extension_s_own_description() {
        let dir = temp("tabs-more");
        let mut runtime = runtime(SKIP, &dir);
        let background = part(Place::Background);
        runtime.part_started(background.clone());
        let mut zoomed = tab(3, "https://www.youtube.com/watch", true, false);
        zoomed.zoom = 1.5;
        let tabs = vec![zoomed, tab(4, "https://example.com/", false, false)];
        let bg = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let one = |runtime: &mut Runtime, method: &str, args: Value| {
            runtime.from_part(&bg, &call(1, method, args), &tabs)
        };
        // A tab not given is the active one; no zoom told is 100 %.
        assert_eq!(
            one(&mut runtime, "tabs.getZoom", json!([])).send[0].1["value"],
            1.5
        );
        assert_eq!(
            one(&mut runtime, "tabs.getZoom", json!([4])).send[0].1["value"],
            1.0
        );
        let set = one(&mut runtime, "tabs.setZoom", json!([4, 2.0]));
        assert_eq!(
            set.requests[0].request,
            Request::SetZoom {
                tab: 4,
                factor: 2.0
            }
        );
        // A factor alone is for the active tab; 0 is the default; beyond the
        // range it is held within it.
        let set = one(&mut runtime, "tabs.setZoom", json!([9.0]));
        assert_eq!(
            set.requests[0].request,
            Request::SetZoom {
                tab: 3,
                factor: 5.0
            }
        );
        let set = one(&mut runtime, "tabs.setZoom", json!([3, 0]));
        assert_eq!(
            set.requests[0].request,
            Request::SetZoom {
                tab: 3,
                factor: 1.0
            }
        );
        assert_eq!(
            one(&mut runtime, "tabs.setZoom", json!([77, 1.0])).send[0].1["message"],
            "No current tab."
        );
        let copy = one(&mut runtime, "tabs.duplicate", json!([4]));
        assert_eq!(copy.requests[0].request, Request::DuplicateTab(4));
        assert_eq!(
            one(&mut runtime, "tabs.duplicate", json!([55])).send[0].1["message"],
            "No tab with id: 55."
        );
        let moved = one(&mut runtime, "tabs.move", json!([4, {"index": 0}]));
        assert_eq!(
            moved.requests[0].request,
            Request::MoveTab { tab: 4, index: 0 }
        );
        let end = one(&mut runtime, "tabs.move", json!([4, {"index": -1}]));
        assert_eq!(
            end.requests[0].request,
            Request::MoveTab {
                tab: 4,
                index: usize::MAX
            }
        );
        assert_eq!(
            one(
                &mut runtime,
                "tabs.move",
                json!([4, {"index": 0, "windowId": 9}])
            )
            .send[0]
                .1["message"],
            "A tab cannot be moved to another window yet."
        );
        // What the extension may know of itself, with no permission.
        let me = one(&mut runtime, "management.getSelf", json!([]));
        let me = &me.send[0].1["value"];
        assert_eq!(
            (me["id"].as_str(), me["name"].as_str()),
            (Some(ID), Some("Skip"))
        );
        assert_eq!(me["type"], "extension");
        assert!(me["optionsUrl"]
            .as_str()
            .unwrap()
            .ends_with("/options.html"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn notifications_are_shown_listed_updated_and_cleared() {
        let dir = temp("notifications");
        let manifest = r#"{"manifest_version":3,"name":"N","version":"1","permissions":["notifications"],
            "background":{"service_worker":"bg.js"}}"#;
        let mut runtime = runtime(manifest, &dir);
        runtime.part_started(part(Place::Background));
        let bg = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let mut ask =
            |method: &str, args: Value| runtime.from_part(&bg, &call(1, method, args), &[]);
        let made = ask(
            "notifications.create",
            json!(["a", {"type": "basic", "title": "Hi", "message": "there", "iconUrl": "i.png"}]),
        );
        assert_eq!(
            made.requests[0].request,
            Request::Notify {
                title: "Hi".into(),
                message: "there".into()
            }
        );
        // The properties it needs.
        assert!(
            ask("notifications.create", json!(["b", {"type": "basic"}])).send[0].1["message"]
                .as_str()
                .unwrap()
                .contains("required properties")
        );
        assert_eq!(
            ask("notifications.getAll", json!([])).send[0].1["value"],
            json!({"a": true})
        );
        assert_eq!(
            ask("notifications.update", json!(["a", {"message": "again"}])).send[0].1["value"],
            true
        );
        assert_eq!(
            ask("notifications.update", json!(["zz", {}])).send[0].1["value"],
            false
        );
        assert_eq!(
            ask("notifications.clear", json!(["a"])).send[0].1["value"],
            true
        );
        assert_eq!(
            ask("notifications.clear", json!(["a"])).send[0].1["value"],
            false
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn cookies_need_the_permission_and_the_site() {
        let dir = temp("cookies");
        let manifest = r#"{"manifest_version":3,"name":"C","version":"1","permissions":["cookies"],
            "host_permissions":["https://*.example.com/*"],"background":{"service_worker":"bg.js"}}"#;
        let mut with_cookies = runtime(manifest, &dir);
        with_cookies.part_started(part(Place::Background));
        let bg = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let mut ask =
            |method: &str, args: Value| with_cookies.from_part(&bg, &call(1, method, args), &[]);
        let got = ask(
            "cookies.get",
            json!([{"url": "https://www.example.com/", "name": "n"}]),
        );
        assert!(matches!(
            got.requests[0].request,
            Request::Cookies(super::super::cookies_api::Call::Get { .. })
        ));
        // A site it has no access to, and an address that is none.
        assert_eq!(
            ask(
                "cookies.get",
                json!([{"url": "https://other.org/", "name": "n"}])
            )
            .send[0]
                .1["message"],
            "No host permission for cookies at url: \"https://other.org/\"."
        );
        assert!(
            ask("cookies.set", json!([{"url": "file:///x", "name": "n"}])).send[0].1["message"]
                .as_str()
                .unwrap()
                .starts_with("Invalid url")
        );
        // getAll without a url asks the browser for all, and filters later.
        assert_eq!(ask("cookies.getAll", json!([{}])).requests.len(), 1);
        assert_eq!(
            ask("cookies.getAllCookieStores", json!([])).send[0].1["value"][0]["id"],
            "0"
        );
        let _ = std::fs::remove_dir_all(&dir);
        // Without the permission.
        let dir = temp("cookies-none");
        let mut plain = runtime(SKIP, &dir);
        plain.part_started(part(Place::Background));
        let sent = plain.from_part(&bg, &call(1, "cookies.getAll", json!([{}])), &[]);
        assert_eq!(
            sent.send[0].1["message"],
            "The \"cookies\" permission is required."
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_picture_of_the_active_tab_needs_access_to_it() {
        let dir = temp("capture");
        let mut runtime = runtime(SKIP, &dir);
        runtime.part_started(part(Place::Background));
        let tabs = vec![
            tab(3, "https://www.youtube.com/watch", true, false),
            tab(4, "https://example.com/", false, false),
        ];
        let bg = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let taken = runtime.from_part(&bg, &call(1, "tabs.captureVisibleTab", json!([])), &tabs);
        assert_eq!(taken.requests[0].request, Request::Capture(3));
        // jpeg is not made.
        let jpeg = runtime.from_part(
            &bg,
            &call(
                2,
                "tabs.captureVisibleTab",
                json!([null, {"format": "jpeg"}]),
            ),
            &tabs,
        );
        assert!(jpeg.send[0].1["message"].as_str().unwrap().contains("png"));
        // The active tab is a site it has no access to.
        let other = vec![tab(5, "https://example.com/", true, false)];
        let refused = runtime.from_part(&bg, &call(3, "tabs.captureVisibleTab", json!([])), &other);
        assert!(refused.send[0].1["message"]
            .as_str()
            .unwrap()
            .contains("permission"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn one_offscreen_document_of_a_page_of_the_extension() {
        let dir = temp("offscreen");
        let files = dir.join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("off.html"), "<html></html>").unwrap();
        let manifest = r#"{"manifest_version":3,"name":"O","version":"1","permissions":["offscreen"],
            "background":{"service_worker":"bg.js"}}"#;
        let mut runtime = runtime(manifest, &dir);
        runtime.part_started(part(Place::Background));
        let bg = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let mut ask =
            |method: &str, args: Value| runtime.from_part(&bg, &call(1, method, args), &[]);
        let message =
            |effects: &Effects| effects.send[0].1["message"].as_str().unwrap().to_string();
        // What Chrome asks for, and a page that is a file of the extension.
        assert!(message(&ask(
            "offscreen.createDocument",
            json!([{"url": "off.html", "justification": "x"}])
        ))
        .contains("reason"));
        assert!(message(&ask(
            "offscreen.createDocument",
            json!([{"url": "off.html", "reasons": ["TESTING"]}])
        ))
        .contains("justification"));
        assert!(message(&ask(
            "offscreen.createDocument",
            json!([{"url": "missing.html", "reasons": ["TESTING"], "justification": "x"}])
        ))
        .contains("not a file"));
        assert!(message(&ask("offscreen.closeDocument", json!([]))).contains("No current"));
        let made = ask(
            "offscreen.createDocument",
            json!([{"url": "off.html", "reasons": ["TESTING"], "justification": "x"}]),
        );
        assert_eq!(
            made.requests[0].request,
            Request::Offscreen(OffscreenOp::Create(format!(
                "chrome-extension://{ID}/off.html"
            )))
        );
        assert!(message(&ask(
            "offscreen.createDocument",
            json!([{"url": "off.html", "reasons": ["TESTING"], "justification": "x"}])
        ))
        .contains("single"));
        assert_eq!(
            ask("offscreen.closeDocument", json!([])).requests[0].request,
            Request::Offscreen(OffscreenOp::Close)
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn sessions_are_asked_of_the_browser_with_the_permission() {
        let dir = temp("sessions");
        let manifest = r#"{"manifest_version":3,"name":"S","version":"1","permissions":["sessions"],
            "background":{"service_worker":"bg.js"}}"#;
        let mut with_sessions = runtime(manifest, &dir);
        with_sessions.part_started(part(Place::Background));
        let bg = caller(Place::Background, &format!("chrome-extension://{ID}/bg.js"));
        let recent = with_sessions.from_part(
            &bg,
            &call(
                1,
                "sessions.getRecentlyClosed",
                json!([{"maxResults": 100}]),
            ),
            &[],
        );
        assert_eq!(
            recent.requests[0].request,
            Request::Sessions(SessionsCall::Recent { max: 25 })
        );
        let restore =
            with_sessions.from_part(&bg, &call(2, "sessions.restore", json!(["17"])), &[]);
        assert_eq!(
            restore.requests[0].request,
            Request::Sessions(SessionsCall::Restore {
                id: Some("17".into())
            })
        );
        let _ = std::fs::remove_dir_all(&dir);
        let dir = temp("sessions-none");
        let mut plain = runtime(SKIP, &dir);
        plain.part_started(part(Place::Background));
        let refused = plain.from_part(&bg, &call(1, "sessions.getRecentlyClosed", json!([])), &[]);
        assert!(refused.send[0].1["message"]
            .as_str()
            .unwrap()
            .contains("permission"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_page_shown_in_a_tab_knows_its_tab() {
        let dir = temp("get-current");
        let mut runtime = runtime(SKIP, &dir);
        let background = part(Place::Background);
        let options = part(Place::Page(9));
        runtime.part_started(background.clone());
        runtime.part_started(options.clone());
        runtime.page_in_tab(options.clone(), 3);
        let tabs = vec![tab(
            3,
            "chrome-extension://abcdefghijklmnopabcdefghijklmnop/options.html",
            true,
            false,
        )];
        let asked = |runtime: &mut Runtime, who: Place| {
            let caller = caller(who, &format!("chrome-extension://{ID}/options.html"));
            runtime.from_part(&caller, &call(1, "tabs.getCurrent", json!([])), &tabs)
        };
        assert_eq!(
            asked(&mut runtime, Place::Page(9)).send[0].1["value"]["id"],
            3
        );
        // Its background and popup have none: undefined.
        let none = asked(&mut runtime, Place::Background);
        assert_eq!(none.send[0].1, json!({"type": "result", "id": 1}));
        // The page goes: the tab is forgotten.
        runtime.part_stopped(&options);
        assert_eq!(
            asked(&mut runtime, Place::Page(9)).send[0].1,
            json!({"type": "result", "id": 1})
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
