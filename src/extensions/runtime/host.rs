//! The runtime's host: what keeps the extensions of a browser running on an
//! engine without extensions of its own (Servo), whatever the engine.
//!
//! The host holds the [`Runtime`], what it knows of the browser's tabs and
//! windows, and which extensions run. It does the engine's side through
//! [`PartIo`] - the engine's layer carries messages to the parts (a
//! background, a page of the extension, the content scripts of a frame),
//! starts and stops backgrounds and puts content scripts into frames - and
//! gives the browser what only the browser can do ([`ForBrowser`]): open,
//! change, reload or close a tab, show an extension's options, ask the user
//! for a permission. The browser answers each of those with
//! [`Host::done`] or [`Host::permission_decision`].
//!
//! Who sent a message is never taken from the message: the engine's layer
//! says which part it came through ([`Host::message`]).

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use serde_json::Value;

use super::access::Access;
use super::action::{Click, Shown};
use super::calls::{self, Caller, Effects, Extension, Pending, Request, Runtime};
use super::content_scripts::Injection;
use super::messaging::{Endpoint, Place};
use super::resources;
use super::tabs::{tab_json, TabInfo, WindowsOfCaller};
use crate::extensions::manifest::Manifest;
use crate::extensions::store;

/// What the engine's layer does for the host.
pub trait PartIo {
    /// Sends a bridge message to a running part.
    fn deliver(&self, to: &Endpoint, message: &Value);
    /// Starts the extension's background: a page of its own at `url`,
    /// shown nowhere, that lives until [`PartIo::stop_background`].
    fn start_background(&self, extension: &str, url: &str);
    fn stop_background(&self, extension: &str);
    /// Starts a page of the extension's at `url`, shown nowhere, for its
    /// `chrome.offscreen` document (it lives until [`PartIo::stop_offscreen`]);
    /// false: this engine cannot.
    fn start_offscreen(&self, _extension: &str, _url: &str) -> bool {
        false
    }
    fn stop_offscreen(&self, _extension: &str) {}
    /// Puts these extensions' content scripts into frame `frame` of tab
    /// `tab` (0: its top frame), each at its `run_at` - only into the
    /// document at `address` they are for: if the frame shows another by
    /// then, they are not run there.
    fn inject(&self, tab: u64, frame: u64, address: &str, injections: &[(String, Injection)]);
    /// Runs code an extension asked for (`scripting.executeScript`...) in
    /// tab `execution.tab`'s top document, then reports it: a function
    /// through the extension's content-script channel in the tab (a bridge
    /// message `{"type": "executed", "token", "result" | "error"}`), files
    /// and style with [`Host::executed`].
    fn execute(&self, execution: &super::execute::Execution);
}

/// What the browser has to do after something the host was told.
#[derive(Debug, Default, PartialEq)]
pub struct ForBrowser {
    /// Each done by the browser, then answered with [`Host::done`] (or,
    /// for [`Request::AskPermissions`], [`Host::permission_decision`]).
    pub requests: Vec<Pending>,
    /// Extensions whose toolbar button may look different now
    /// ([`Host::button`]).
    pub buttons_changed: Vec<String>,
}

/// An extension the host could not run, and why.
#[derive(Debug, Clone, PartialEq)]
pub struct NotLoaded {
    pub extension: String,
    pub reason: String,
}

/// The host of the browser's extension runtime.
pub struct Host {
    runtime: Runtime,
    io: Box<dyn PartIo>,
    /// Where each extension's own data (storage, permissions given later,
    /// registered scripts) is kept: `<data_root>/<id>`.
    data_root: PathBuf,
    /// The files each running extension was loaded from.
    loaded: BTreeMap<String, PathBuf>,
    /// Extensions whose background was started.
    backgrounds: BTreeSet<String>,
    tabs: BTreeMap<u64, TabInfo>,
    focused_window: Option<u64>,
    /// The tab whose button last opened each extension's window (its
    /// popup), by extension.
    popup_tabs: BTreeMap<String, u64>,
    /// The tab a page of an extension is in, or whose button opened the
    /// window it is in: its `currentWindow` is that tab's window.
    page_tabs: BTreeMap<Endpoint, u64>,
    /// Messages to an extension's background held while it starts, as a
    /// service worker is woken for them: by extension, in order.
    held: BTreeMap<String, Vec<Held>>,
    /// What content scripts asked of an extension's session storage before it
    /// was open to them, by extension (see [`SESSION_GRACE`]).
    held_session: BTreeMap<String, Vec<Held>>,
    /// When each extension's background started.
    background_since: BTreeMap<String, Instant>,
    /// The number of the last request `webRequest` listeners were told of.
    next_request: u64,
    /// Sign-in pages open for `identity.launchWebAuthFlow`.
    auth_flows: Vec<AuthFlow>,
    /// The requests extensions were told of lately, to give their responses
    /// the same number: (tab, address, number, type, method).
    recent_requests: std::collections::VecDeque<(u64, String, u64, &'static str, String)>,
}

/// A message held until its extension's background listens.
struct Held {
    from: Endpoint,
    url: String,
    message: Value,
    since: Instant,
}

/// How long after its background starts an extension has to open its session
/// storage to its content scripts (`storage.session.setAccessLevel`): what a
/// content script asks of that storage before that waits, as it would find it
/// shut for no reason of the extension's.
const SESSION_GRACE: Duration = Duration::from_millis(1500);

/// How long a message waits for a background that does not start; then
/// it is handled as if none were there (its sender hears there is no
/// receiver).
const HOLD_AT_MOST: Duration = Duration::from_secs(10);

impl Host {
    pub fn new(io: Box<dyn PartIo>, data_root: PathBuf) -> Host {
        Host {
            runtime: Runtime::default(),
            io,
            data_root,
            loaded: BTreeMap::new(),
            backgrounds: BTreeSet::new(),
            tabs: BTreeMap::new(),
            focused_window: None,
            popup_tabs: BTreeMap::new(),
            page_tabs: BTreeMap::new(),
            held: BTreeMap::new(),
            held_session: BTreeMap::new(),
            background_since: BTreeMap::new(),
            next_request: 0,
            auth_flows: Vec::new(),
            recent_requests: std::collections::VecDeque::new(),
        }
    }

    /// The runtime, to read (an extension's button, its permissions).
    pub fn runtime(&self) -> &Runtime {
        &self.runtime
    }

    /// Runs the enabled extensions of `wanted` (the browser's plan) and
    /// stops the others; one whose files changed (an update) starts again.
    /// `private_allowed`: whether the user lets it into private windows.
    /// Returns the ones that could not be run.
    pub fn sync(
        &mut self,
        wanted: &[store::Wanted],
        private_allowed: &dyn Fn(&str) -> bool,
    ) -> Vec<NotLoaded> {
        let keep: BTreeMap<&str, &store::Wanted> = wanted
            .iter()
            .filter(|each| each.enabled)
            .map(|each| (each.id.as_str(), each))
            .collect();
        let stale: Vec<String> = self
            .loaded
            .iter()
            .filter(|(id, path)| keep.get(id.as_str()).map(|each| &each.path) != Some(*path))
            .map(|(id, _)| id.clone())
            .collect();
        for id in stale {
            self.unload(&id);
        }
        let mut failed = Vec::new();
        for (id, each) in keep {
            if self.loaded.contains_key(id) {
                continue;
            }
            if let Err(reason) = self.load(id, &each.path, private_allowed(id)) {
                failed.push(NotLoaded {
                    extension: id.to_string(),
                    reason,
                });
            }
        }
        failed
    }

    fn load(&mut self, id: &str, files: &Path, private_allowed: bool) -> Result<(), String> {
        if !crate::extensions::id::is_valid_id(id) {
            return Err("not an extension id".into());
        }
        let bytes = std::fs::read(files.join("manifest.json"))
            .map_err(|error| format!("its manifest could not be read: {error}"))?;
        let manifest = Manifest::parse(&bytes).map_err(|error| error.to_string())?;
        let background = resources::background_path(manifest.document());
        let access = Access::of(&manifest, None, private_allowed);
        self.runtime.add(Extension::new(
            id.to_string(),
            files.to_path_buf(),
            self.data_root.join(id),
            manifest,
            access,
        ));
        self.loaded.insert(id.to_string(), files.to_path_buf());
        if let Some(path) = background {
            self.backgrounds.insert(id.to_string());
            self.io
                .start_background(id, &format!("chrome-extension://{id}/{path}"));
        }
        Ok(())
    }

    /// `runtime.reload`: the extension is read from its files again and
    /// started anew (what it keeps in storage stays).
    fn reload(&mut self, id: &str) {
        let Some(files) = self.loaded.get(id).cloned() else {
            return;
        };
        let private_allowed = self
            .runtime
            .extensions
            .get(id)
            .is_some_and(|ext| ext.access.private_allowed);
        self.unload(id);
        if let Err(reason) = self.load(id, &files, private_allowed) {
            tracing::warn!(extension = id, %reason, "an extension could not be loaded again");
        }
    }

    fn unload(&mut self, id: &str) {
        self.held.remove(id);
        self.io.stop_offscreen(id);
        if self.backgrounds.remove(id) {
            self.io.stop_background(id);
        }
        let effects = self.runtime.remove(id);
        self.loaded.remove(id);
        self.send(effects);
    }

    /// The extensions running, by id.
    pub fn running(&self) -> impl Iterator<Item = &str> {
        self.loaded.keys().map(String::as_str)
    }

    /// What the browser shows for an extension's button in tab `tab` (None:
    /// it has none, or it is not running).
    pub fn button(&self, extension: &str, tab: Option<u64>) -> Option<Shown> {
        let ext = self.runtime.extensions.get(extension)?;
        Some(ext.action.as_ref()?.shown(tab))
    }

    /// The picture of an extension's button in tab `tab`, `size` pixels a
    /// side, as a `data:` image (None: it set none and its manifest names
    /// none - the browser shows the extension's own icon).
    pub fn button_icon(&self, extension: &str, tab: Option<u64>, size: u32) -> Option<String> {
        let icon = self.button(extension, tab)?.icon?;
        super::button_image::data_url(&icon, self.loaded.get(extension)?, size)
    }

    /// The browser's tabs as they are now (all of them, private ones
    /// included: the runtime hides those from extensions not allowed in
    /// private windows). A tab missing from the list closed.
    pub fn set_tabs(&mut self, tabs: Vec<TabInfo>) {
        let now: BTreeSet<u64> = tabs.iter().map(|tab| tab.id).collect();
        // A sign-in page the user closed: the call fails, as in Chrome.
        let gone: Vec<AuthFlow> = {
            let (gone, kept) = std::mem::take(&mut self.auth_flows)
                .into_iter()
                .partition(|flow| flow.tab.is_some_and(|tab| !now.contains(&tab)));
            self.auth_flows = kept;
            gone
        };
        for flow in gone {
            self.done_value(
                &flow.pending,
                Err("The user did not approve access.".into()),
            );
        }
        let closed: Vec<u64> = self
            .tabs
            .keys()
            .filter(|id| !now.contains(id))
            .copied()
            .collect();
        let before: Vec<TabInfo> = self.tabs.values().cloned().collect();
        self.tabs = tabs.into_iter().map(|tab| (tab.id, tab)).collect();
        let after: Vec<TabInfo> = self.tabs.values().cloned().collect();
        // The extensions hear of it before the closed tabs' ports close.
        let events = self.runtime.tabs_changed(&before, &after);
        self.send(events);
        for tab in closed {
            let effects = self.runtime.tab_closed(tab);
            self.send(effects);
        }
    }

    /// Fires the extensions' alarms due at `now` (milliseconds since the
    /// Unix epoch); returns when the next is due, so the browser can call
    /// again then (or every few seconds).
    pub fn tick(&mut self, now: f64) -> Option<f64> {
        let (effects, next) = self.runtime.alarms_due(now);
        self.send(effects);
        // Backgrounds that did not start in time: their messages go on.
        let late: Vec<String> = self
            .held
            .iter()
            .filter(|(_, held)| {
                held.first()
                    .is_some_and(|first| first.since.elapsed() >= HOLD_AT_MOST)
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in late {
            self.release(&id);
        }
        // Session storage that never was opened to the content scripts: what
        // waited goes on to be refused.
        let due: Vec<String> = self
            .held_session
            .iter()
            .filter(|(id, held)| {
                held.first().is_some_and(|first| {
                    let from = self
                        .background_since
                        .get(*id)
                        .copied()
                        .unwrap_or(first.since);
                    from.elapsed() >= SESSION_GRACE && first.since.elapsed() >= SESSION_GRACE
                })
            })
            .map(|(id, _)| id.clone())
            .collect();
        for id in due {
            self.release_session(&id);
        }
        next
    }

    /// Hands on what content scripts asked of `extension`'s session storage.
    fn release_session(&mut self, extension: &str) {
        for held in self.held_session.remove(extension).unwrap_or_default() {
            self.handle(&held.from, &held.url, &held.message);
        }
    }

    /// Is this a content script's call to its extension's session storage
    /// that may find it shut only because the background has not opened it
    /// yet?
    fn waits_for_session_access(&self, from: &Endpoint, message: &Value) -> bool {
        if !matches!(from.place, Place::ContentScript { .. })
            || !message
                .get("method")
                .and_then(Value::as_str)
                .is_some_and(|method| method.starts_with("storage.session."))
        {
            return false;
        }
        let opened = self
            .runtime
            .extensions
            .get(&from.extension)
            .is_none_or(|ext| ext.session_for_content_scripts);
        if opened || !self.backgrounds.contains(&from.extension) {
            return false;
        }
        match self.background_since.get(&from.extension) {
            Some(since) => since.elapsed() < SESSION_GRACE,
            None => true,
        }
    }

    /// Hands on the messages held for `extension`'s background.
    fn release(&mut self, extension: &str) {
        for held in self.held.remove(extension).unwrap_or_default() {
            self.handle(&held.from, &held.url, &held.message);
        }
    }

    /// Is this message for `extension`'s background, which was started and
    /// does not listen yet?
    fn waits_for_background(&self, from: &Endpoint, message: &Value) -> bool {
        let background = Endpoint {
            extension: from.extension.clone(),
            place: Place::Background,
        };
        let to_extension = message.get("type").and_then(Value::as_str) == Some("call")
            && matches!(
                message.get("method").and_then(Value::as_str),
                Some("runtime.sendMessage" | "runtime.connect")
            );
        to_extension
            && *from != background
            && self.backgrounds.contains(&from.extension)
            && !self.runtime.is_running(&background)
    }

    /// What the extensions' network rules (`declarativeNetRequest`) do with
    /// a request the engine is about to make: block it, send it elsewhere
    /// (a redirect or an upgrade to https), or nothing (None). Asked for
    /// every request of a tab's pages, the tab's own page first.
    pub fn net_request(&mut self, request: &super::dnr::RequestInfo) -> Option<calls::NetAction> {
        // A sign-in page going to the extension's redirect address: the flow
        // is done with it, the page closed, and the address never fetched.
        let address = request.url.as_str();
        if let Some(at) = self.auth_flows.iter().position(|flow| {
            address.starts_with(&flow.prefix) || address == flow.prefix.trim_end_matches('/')
        }) {
            let flow = self.auth_flows.remove(at);
            self.done_value(&flow.pending, Ok(Value::String(address.to_string())));
            if let Some(tab) = flow.tab {
                super::shared::for_browser(ForBrowser {
                    requests: vec![Pending {
                        to: flow.pending.to.clone(),
                        id: AUTH_INTERNAL,
                        request: Request::RemoveTabs(vec![tab]),
                    }],
                    buttons_changed: Vec::new(),
                });
            }
            return Some(calls::NetAction::Block);
        }
        // The browser's own documents, and what its pages ask for, are not
        // the extensions' to block or send elsewhere.
        let reserved = |url: &str| crate::navigation::internal::targets_reserved_origin(url);
        if reserved(request.url.as_str())
            || request
                .tab
                .and_then(|tab| self.tabs.get(&tab))
                .is_some_and(|info| reserved(&info.url))
        {
            return None;
        }
        let private = request
            .tab
            .and_then(|tab| self.tabs.get(&tab))
            .is_some_and(|info| info.private);
        let action = self.runtime.net_request(request, private);
        // What goes out is seen by `webRequest` listeners (not what a rule
        // stopped).
        if matches!(action, None | Some(calls::NetAction::ModifyHeaders(_))) {
            self.next_request += 1;
            if let Some(tab) = request.tab {
                self.recent_requests.push_back((
                    tab,
                    request.url.as_str().to_string(),
                    self.next_request,
                    request.resource_type.as_str(),
                    request.method.to_string(),
                ));
                if self.recent_requests.len() > 256 {
                    self.recent_requests.pop_front();
                }
            }
            let effects = self
                .runtime
                .web_request_seen(request, self.next_request, private);
            if !effects.send.is_empty() {
                self.send(effects);
            }
        }
        action
    }

    /// A response to a request of tab `tab` came from the network: extensions
    /// with `webRequest` hear `onHeadersReceived`, `onResponseStarted` and,
    /// for a redirect, `onBeforeRedirect` (to observe).
    pub fn response_seen(
        &mut self,
        tab: u64,
        url: &str,
        method: &str,
        status: u16,
        headers: &[(String, String)],
    ) {
        let private = self.tabs.get(&tab).is_some_and(|info| info.private);
        let page_is_reserved = self
            .tabs
            .get(&tab)
            .is_some_and(|info| crate::navigation::internal::targets_reserved_origin(&info.url));
        if page_is_reserved || crate::navigation::internal::targets_reserved_origin(url) {
            return;
        }
        // The number and type the request had when it went out.
        let known = self
            .recent_requests
            .iter()
            .rposition(|(was_tab, was_url, ..)| *was_tab == tab && was_url == url);
        let (id, kind, method) = match known.and_then(|at| self.recent_requests.remove(at)) {
            Some((_, _, id, kind, method)) => (id, kind, method),
            None => {
                self.next_request += 1;
                (self.next_request, "other", method.to_string())
            }
        };
        let effects = self
            .runtime
            .web_response_seen(tab, url, &method, id, kind, status, headers, private);
        if !effects.send.is_empty() {
            self.send(effects);
        }
    }

    /// The window the user is in now (None: none of the browser's).
    pub fn window_focused(&mut self, window: Option<u64>) {
        self.focused_window = window;
        let effects = self.runtime.window_focused(window);
        self.send(effects);
    }

    /// The browser's windows as they are now (all of them).
    pub fn set_windows(&mut self, windows: Vec<super::windows_api::WindowInfo>) {
        let effects = self.runtime.set_windows(windows);
        self.send(effects);
    }

    /// A frame of tab `tab` (0: its top frame) starts showing the document
    /// at `address`: a new page in the top frame ends what was given for
    /// the tab's last one (`activeTab`, the button's values for it); the
    /// content scripts for it are put in.
    pub fn document_started(&mut self, tab: u64, frame: u64, address: &str) -> ForBrowser {
        let out = if frame == 0 {
            self.navigation_started(tab, address)
        } else {
            ForBrowser::default()
        };
        self.scripts_for_document(tab, frame, address);
        out
    }

    /// Tab `tab` started going to `address` (its top frame): what was given
    /// for its last page ends (`activeTab`, the button's values for it).
    /// Nothing is put in: an engine that cannot yet tell the new document
    /// from the one before calls [`Host::scripts_for_document`] once the
    /// new one says it is there.
    pub fn navigation_started(&mut self, tab: u64, address: &str) -> ForBrowser {
        self.runtime.tab_navigated(tab);
        if let Some(info) = self.tabs.get_mut(&tab) {
            info.url = address.to_string();
        }
        ForBrowser {
            buttons_changed: self.runtime.extensions.keys().cloned().collect(),
            ..ForBrowser::default()
        }
    }

    /// The document at `address` in a frame of tab `tab` (0: its top
    /// frame) is there: the content scripts for it are put in.
    pub fn scripts_for_document(&mut self, tab: u64, frame: u64, address: &str) {
        let private = self.tabs.get(&tab).is_some_and(|info| info.private);
        let injections = self.runtime.injections(tab, address, frame == 0, private);
        if !injections.is_empty() {
            self.io.inject(tab, frame, address, &injections);
        }
    }

    /// The engine ran the code of `token` (files or style; a function
    /// reports through its channel): `Err` with the error it threw, or why
    /// it could not run.
    pub fn executed(&mut self, token: u64, result: Result<Value, String>) {
        let effects = self.runtime.executed(token, None, result);
        self.send(effects);
    }

    /// `webNavigation`: tab `tab`'s top document took `step` at `url`.
    pub fn navigation(&mut self, tab: u64, step: &super::web_navigation::Step, url: &str) {
        let Some(info) = self.tabs.get(&tab).cloned() else {
            return;
        };
        let effects = self.runtime.navigation(&info, step, url);
        self.send(effects);
    }

    /// A part has the API and listens (its page loaded the bridge).
    pub fn part_started(&mut self, endpoint: Endpoint) {
        if !self.loaded.contains_key(&endpoint.extension) {
            return;
        }
        let background = endpoint.place == Place::Background;
        let extension = endpoint.extension.clone();
        self.runtime.part_started(endpoint);
        if background {
            // `api.js` keeps the event until the background's script
            // listens for it.
            let effects = self.runtime.background_started(&extension);
            self.send(effects);
            self.background_since
                .insert(extension.clone(), Instant::now());
            self.release(&extension);
        }
    }

    /// The engine's layer vouches that this content script's channel is
    /// its own (see [`Runtime::part_sealed`]).
    pub fn part_sealed(&mut self, endpoint: &Endpoint) {
        self.runtime.part_sealed(endpoint);
    }

    /// A part's page or frame went away.
    pub fn part_stopped(&mut self, endpoint: &Endpoint) {
        self.page_tabs.remove(endpoint);
        let effects = self.runtime.part_stopped(endpoint);
        self.send(effects);
    }

    /// A bridge message from a running part, through its own channel;
    /// `url`: the address of the page or frame it came from, as the engine
    /// has it.
    pub fn message(&mut self, from: &Endpoint, url: &str, message: &Value) -> ForBrowser {
        if !self.runtime.is_running(from) {
            return ForBrowser::default();
        }
        if self.waits_for_session_access(from, message) {
            self.held_session
                .entry(from.extension.clone())
                .or_default()
                .push(Held {
                    from: from.clone(),
                    url: url.to_string(),
                    message: message.clone(),
                    since: Instant::now(),
                });
            return ForBrowser::default();
        }
        if self.waits_for_background(from, message) {
            self.held
                .entry(from.extension.clone())
                .or_default()
                .push(Held {
                    from: from.clone(),
                    url: url.to_string(),
                    message: message.clone(),
                    since: Instant::now(),
                });
            return ForBrowser::default();
        }
        self.handle(from, url, message)
    }

    fn handle(&mut self, from: &Endpoint, url: &str, message: &Value) -> ForBrowser {
        if !self.runtime.is_running(from) {
            return ForBrowser::default();
        }
        // The extension opened its session storage to its content scripts:
        // what they asked before goes on.
        let opens_session =
            message.get("method").and_then(Value::as_str) == Some("storage.session.setAccessLevel");
        let caller = Caller {
            endpoint: from.clone(),
            url: url.to_string(),
            windows: self.windows_of(from),
        };
        let before = self.button_state(&from.extension);
        let tabs: Vec<TabInfo> = self.tabs.values().cloned().collect();
        let effects = self.runtime.from_part(&caller, message, &tabs);
        let mut out = self.send(effects);
        if self.button_state(&from.extension) != before {
            out.buttons_changed.push(from.extension.clone());
        }
        if opens_session {
            self.release_session(&from.extension);
        }
        out
    }

    fn button_state(&self, extension: &str) -> Option<super::action::ActionState> {
        self.runtime.extensions.get(extension)?.action.clone()
    }

    /// Page `part` of an extension is in tab `tab` - or in the window that
    /// tab's button opened.
    pub fn page_in_tab(&mut self, part: Endpoint, tab: u64) {
        if matches!(part.place, Place::Page(_)) {
            self.page_tabs.insert(part.clone(), tab);
        }
        self.runtime.page_in_tab(part, tab);
    }

    /// The tab whose button last opened `extension`'s window.
    pub fn popup_tab(&self, extension: &str) -> Option<u64> {
        self.popup_tabs.get(extension).copied()
    }

    /// The windows `currentWindow` and `lastFocusedWindow` name for a
    /// part: a content script's is its tab's, a page's the window of the
    /// tab it is in (or whose button opened it), as in Chrome; the
    /// background has none of its own and gets the one the user is in.
    fn windows_of(&self, part: &Endpoint) -> WindowsOfCaller {
        let window_of = |tab: &u64| self.tabs.get(tab).map(|info| info.window_id);
        let current = match part.place {
            Place::ContentScript { tab, .. } => window_of(&tab),
            Place::Page(_) => self
                .page_tabs
                .get(part)
                .and_then(window_of)
                .or(self.focused_window),
            Place::Background => self.focused_window,
        };
        WindowsOfCaller {
            current,
            last_focused: self.focused_window,
        }
    }

    /// The user clicked an extension's button in tab `tab`: what the
    /// browser shows (its popup, a page of the extension) - or nothing,
    /// when the extension is told instead.
    pub fn button_clicked(&mut self, extension: &str, tab: u64) -> Click {
        let Some(info) = self.tabs.get(&tab).cloned() else {
            return Click::Nothing;
        };
        let (click, effects) = self.runtime.button_clicked(extension, &info);
        self.send(effects);
        if matches!(click, Click::Popup(_)) {
            self.popup_tabs.insert(extension.to_string(), tab);
        }
        click
    }

    /// The entries running extensions add to the page menu for `target`:
    /// (extension, its name, entries).
    pub fn menus_for(
        &self,
        target: &super::context_menus::Target,
        private: bool,
        name_of: &dyn Fn(&str) -> Option<String>,
    ) -> Vec<(String, String, Vec<super::context_menus::Shown>)> {
        self.runtime.menus_for(target, private, &|ext| {
            name_of(&ext.id).unwrap_or_else(|| ext.manifest.name.clone())
        })
    }

    /// The user chose entry `item` of `extension`'s in the page menu, in
    /// tab `tab`.
    pub fn menu_clicked(
        &mut self,
        extension: &str,
        item: &str,
        target: &super::context_menus::Target,
        tab: u64,
    ) -> ForBrowser {
        let Some(info) = self.tabs.get(&tab).cloned() else {
            return ForBrowser::default();
        };
        let effects = self.runtime.menu_clicked(extension, item, target, &info);
        self.send(effects)
    }

    /// The keyboard command of a running extension bound to `stroke`, if
    /// any: (extension, command).
    pub fn command_for(
        &self,
        stroke: crate::browser::shortcuts::KeyStroke,
    ) -> Option<(String, String)> {
        self.loaded.keys().find_map(|id| {
            let ext = self.runtime.extensions.get(id)?;
            super::commands::of(ext.manifest.document())
                .into_iter()
                .find(|command| command.stroke == Some(stroke))
                .map(|command| (id.clone(), command.name))
        })
    }

    /// Runs `extension`'s keyboard command `name` in tab `tab`: its action
    /// is a click on its button (what the browser is to open), any other
    /// goes to its background.
    pub fn run_command(&mut self, extension: &str, name: &str, tab: u64) -> Click {
        if super::commands::EXECUTE_ACTION.contains(&name) {
            return self.button_clicked(extension, tab);
        }
        let Some(info) = self.tabs.get(&tab).cloned() else {
            return Click::Nothing;
        };
        let effects = self.runtime.command_run(extension, name, &info);
        self.send(effects);
        Click::Nothing
    }

    /// The browser did `pending` (not a permission request). `Ok(Some(id))`:
    /// the tab it made or changed, which the extension gets as `tabs.Tab`
    /// (with its address if it may see it); for a window request, the
    /// window, as `windows.Window` with its tabs. `Ok(None)`: nothing to
    /// give back. `Err`: why it could not be done. Call [`Host::set_tabs`]
    /// (and [`Host::set_windows`]) first, so the tab or window is known.
    pub fn done(&mut self, pending: &Pending, result: Result<Option<u64>, String>) {
        // The tab a sign-in page was opened in: told to its flow, not to the
        // part (nobody asked for it).
        if pending.id == AUTH_INTERNAL {
            let extension = &pending.to.extension;
            if matches!(pending.request, Request::CreateTab(_)) {
                let at = self
                    .auth_flows
                    .iter()
                    .position(|flow| flow.tab.is_none() && flow.pending.to.extension == *extension);
                match (at, result) {
                    (Some(at), Ok(Some(tab))) => self.auth_flows[at].tab = Some(tab),
                    (Some(at), Err(error)) => {
                        let flow = self.auth_flows.remove(at);
                        self.done_value(&flow.pending, Err(error));
                    }
                    _ => {}
                }
            }
            return;
        }
        let tabs: Vec<TabInfo> = self.tabs.values().cloned().collect();
        let value = match result {
            Err(error) => Err(error),
            Ok(None) => Ok(None),
            Ok(Some(window)) if matches!(pending.request, Request::Window(_)) => Ok(self
                .runtime
                .window_value(&pending.to.extension, window, &tabs)),
            Ok(Some(tab)) => match (
                self.tabs.get(&tab),
                self.runtime.extensions.get(&pending.to.extension),
            ) {
                (Some(info), Some(ext)) => Ok(Some(tab_json(
                    info,
                    ext.access.may_see_url(&info.url, Some(tab)),
                ))),
                _ => Ok(None),
            },
        };
        let value = match (&pending.request, value) {
            // What these give back in Chrome: nothing.
            (
                Request::RemoveTabs(_)
                | Request::ReloadTab { .. }
                | Request::Window(crate::extensions::windows::Request::Remove { .. }),
                Ok(_),
            ) => Ok(None),
            (_, value) => value,
        };
        if self.runtime.is_running(&pending.to) {
            self.io
                .deliver(&pending.to, &calls::answer(pending.id, value));
        }
    }

    /// The browser did `pending` and has a value to give (cookies): `Err`,
    /// or what the call is answered with.
    pub fn done_value(&mut self, pending: &Pending, result: Result<Value, String>) {
        if self.runtime.is_running(&pending.to) {
            self.io
                .deliver(&pending.to, &calls::answer(pending.id, result.map(Some)));
        }
    }

    /// Does an extension listen to `cookies.onChanged`?
    pub fn wants_cookie_changes(&self) -> bool {
        self.runtime.wants_cookie_changes()
    }

    /// Does an extension listen to the events of `namespace`?
    pub fn wants_changes_of(&self, namespace: &str) -> bool {
        self.runtime.wants_changes_of(namespace)
    }

    /// Data of `namespace` changed since the last look.
    pub fn data_changed(
        &mut self,
        namespace: &str,
        events: &[(&'static str, Vec<serde_json::Value>)],
    ) {
        let effects = self.runtime.data_changed(namespace, events);
        self.send(effects);
    }

    /// Cookies changed since the last look (see
    /// [`Runtime::cookies_changed`]).
    pub fn cookies_changed(&mut self, changes: &[(super::cookies_api::Rec, bool, &'static str)]) {
        let effects = self.runtime.cookies_changed(changes);
        self.send(effects);
    }

    /// May `extension` see the address and title of a page at `url`?
    pub fn url_visible(&self, extension: &str, url: &str) -> bool {
        self.runtime
            .extensions
            .get(extension)
            .is_some_and(|ext| ext.access.may_see_url(url, None))
    }

    /// May `extension` see this cookie (access to its site)?
    pub fn cookie_visible(&self, extension: &str, cookie: &super::cookies_api::Rec) -> bool {
        self.runtime
            .extensions
            .get(extension)
            .is_some_and(|ext| ext.access.may_access(&cookie.address(), None))
    }

    /// The user answered a [`Request::AskPermissions`].
    pub fn permission_decision(&mut self, pending: &Pending, allowed: bool) -> ForBrowser {
        let effects = self.runtime.permission_decision(pending, allowed);
        let mut out = self.send(effects);
        out.buttons_changed.push(pending.to.extension.clone());
        out
    }

    /// Carries out `effects`: the messages go to their parts (those still
    /// running), the rest is the browser's.
    fn send(&mut self, effects: Effects) -> ForBrowser {
        for (to, message) in &effects.send {
            if self.runtime.is_running(to) {
                self.io.deliver(to, message);
            }
        }
        for execution in &effects.execute {
            self.io.execute(execution);
        }
        // The offscreen documents are the host's with the engine, not the
        // browser's: done here and answered.
        let (reloads, requests): (Vec<_>, Vec<_>) = effects
            .requests
            .into_iter()
            .partition(|pending| matches!(pending.request, Request::ReloadExtension));
        for pending in reloads {
            self.reload(&pending.to.extension);
        }
        // A sign-in page: opened as a tab; its flow waits for the address.
        let (auth, mut requests): (Vec<_>, Vec<_>) = requests
            .into_iter()
            .partition(|pending| matches!(pending.request, Request::WebAuth { .. }));
        for pending in auth {
            let Request::WebAuth { url } = &pending.request else {
                continue;
            };
            let extension = pending.to.extension.clone();
            self.auth_flows.push(AuthFlow {
                prefix: format!("https://{extension}.chromiumapp.org/"),
                tab: None,
                pending: pending.clone(),
            });
            requests.push(Pending {
                to: pending.to.clone(),
                id: AUTH_INTERNAL,
                request: Request::CreateTab(super::tabs::Create {
                    url: Some(url.clone()),
                    active: true,
                    pinned: false,
                    window_id: None,
                    index: None,
                    opener: None,
                }),
            });
        }
        let (offscreen, requests): (Vec<_>, Vec<_>) = requests
            .into_iter()
            .partition(|pending| matches!(pending.request, Request::Offscreen(_)));
        for pending in offscreen {
            let Request::Offscreen(op) = &pending.request else {
                continue;
            };
            let extension = &pending.to.extension;
            let result = match op {
                calls::OffscreenOp::Create(url) => {
                    if self.io.start_offscreen(extension, url) {
                        Ok(None)
                    } else {
                        self.runtime.set_offscreen(extension, false);
                        Err("Offscreen documents are not available here.".to_string())
                    }
                }
                calls::OffscreenOp::Close => {
                    self.io.stop_offscreen(extension);
                    Ok(None)
                }
            };
            if self.runtime.is_running(&pending.to) {
                self.io
                    .deliver(&pending.to, &calls::answer(pending.id, result));
            }
        }
        ForBrowser {
            requests,
            buttons_changed: Vec::new(),
        }
    }
}

/// The number of a request the host makes of the browser for itself: its
/// answer is the host's, not a part's.
const AUTH_INTERNAL: u64 = u64::MAX;

/// A sign-in page open for `identity.launchWebAuthFlow`.
struct AuthFlow {
    /// The call, answered when the page goes to `prefix`.
    pending: Pending,
    /// The tab it was opened in, once known.
    tab: Option<u64>,
    /// The extension's redirect address.
    prefix: String,
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;
    use std::rc::Rc;

    const ID: &str = "abcdefghijklmnopabcdefghijklmnop";

    /// What the host asked of the engine, in order.
    #[derive(Default)]
    struct Log(RefCell<Vec<String>>);

    struct Io(Rc<Log>);

    impl PartIo for Io {
        fn deliver(&self, to: &Endpoint, message: &Value) {
            self.0
                 .0
                .borrow_mut()
                .push(format!("deliver {:?} {message}", to.place));
        }
        fn start_background(&self, extension: &str, url: &str) {
            self.0
                 .0
                .borrow_mut()
                .push(format!("start {extension} {url}"));
        }
        fn stop_background(&self, extension: &str) {
            self.0 .0.borrow_mut().push(format!("stop {extension}"));
        }
        fn execute(&self, execution: &crate::extensions::runtime::execute::Execution) {
            self.0 .0.borrow_mut().push(format!(
                "execute {} {} {:?}",
                execution.token, execution.tab, execution.code
            ));
        }
        fn inject(&self, tab: u64, frame: u64, _: &str, injections: &[(String, Injection)]) {
            let js: Vec<&str> = injections
                .iter()
                .flat_map(|(_, each)| each.js.iter().map(String::as_str))
                .collect();
            self.0
                 .0
                .borrow_mut()
                .push(format!("inject {tab}/{frame} {js:?}"));
        }
    }

    fn extension(dir: &Path, manifest: Value) -> store::Wanted {
        let files = dir.join("files");
        std::fs::create_dir_all(&files).unwrap();
        std::fs::write(files.join("manifest.json"), manifest.to_string()).unwrap();
        store::Wanted {
            id: ID.into(),
            directory: "1.0_0".into(),
            path: files,
            enabled: true,
            options_page: None,
            popup_page: None,
        }
    }

    fn manifest() -> Value {
        json!({
            "manifest_version": 3,
            "name": "Test",
            "version": "1.0",
            "permissions": ["storage", "tabs"],
            "host_permissions": ["https://example.com/*"],
            "background": {"service_worker": "worker.js"},
            "action": {"default_title": "Test"},
            "content_scripts": [{"matches": ["https://example.com/*"], "js": ["content.js"]}]
        })
    }

    fn host(dir: &Path) -> (Host, Rc<Log>) {
        let log = Rc::new(Log::default());
        (Host::new(Box::new(Io(log.clone())), dir.join("data")), log)
    }

    fn tab(id: u64, url: &str) -> TabInfo {
        TabInfo {
            id,
            window_id: 1,
            url: url.into(),
            active: true,
            ..TabInfo::default()
        }
    }

    fn background() -> Endpoint {
        Endpoint {
            extension: ID.into(),
            place: Place::Background,
        }
    }

    fn taken(log: &Log) -> Vec<String> {
        std::mem::take(&mut *log.0.borrow_mut())
    }

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("velocity-host-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    #[test]
    fn an_enabled_extension_runs_with_its_background_and_stops_when_disabled() {
        let dir = temp("sync");
        let mut wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        assert_eq!(host.sync(&[wanted.clone()], &|_| false), vec![]);
        assert_eq!(
            taken(&log),
            vec![format!(
                "start {ID} chrome-extension://{ID}/_velocity/background.html"
            )]
        );
        assert_eq!(host.running().collect::<Vec<_>>(), vec![ID]);
        // Synced again unchanged: nothing restarts.
        host.sync(&[wanted.clone()], &|_| false);
        assert_eq!(taken(&log), Vec::<String>::new());
        wanted.enabled = false;
        host.sync(&[wanted], &|_| false);
        assert_eq!(taken(&log), vec![format!("stop {ID}")]);
        assert_eq!(host.running().count(), 0);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_extension_with_a_bad_manifest_is_reported_not_run() {
        let dir = temp("bad");
        let mut wanted = extension(&dir, manifest());
        std::fs::write(wanted.path.join("manifest.json"), "{").unwrap();
        let (mut host, log) = host(&dir);
        let failed = host.sync(&[wanted.clone()], &|_| false);
        assert_eq!(failed.len(), 1);
        assert_eq!(failed[0].extension, ID);
        assert!(taken(&log).is_empty());
        wanted.id = "../../elsewhere".into();
        let failed = host.sync(&[wanted], &|_| false);
        assert_eq!(failed[0].reason, "not an extension id");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn content_scripts_go_into_the_pages_they_are_for() {
        let dir = temp("inject");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "about:blank"), tab(8, "about:blank")]);
        taken(&log);
        host.document_started(7, 0, "https://example.com/page");
        host.document_started(8, 0, "https://other.example/page");
        assert_eq!(taken(&log), vec!["inject 7/0 [\"content.js\"]".to_string()]);
        // Not in a private tab: the user did not allow it there.
        let mut private = tab(9, "about:blank");
        private.private = true;
        host.set_tabs(vec![tab(7, "https://example.com/page"), private]);
        host.document_started(9, 0, "https://example.com/page");
        assert!(taken(&log).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_navigation_puts_nothing_in_until_its_document_is_there() {
        let dir = temp("navigation");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://other.example/before")]);
        taken(&log);
        // Started: what was given for the page before ends, and nothing
        // goes in yet - the view may still show the page before.
        let out = host.navigation_started(7, "https://example.com/page");
        assert_eq!(out.buttons_changed, vec![ID.to_string()]);
        assert!(taken(&log).is_empty());
        // The new document says it is there: its scripts go in.
        host.scripts_for_document(7, 0, "https://example.com/page");
        assert_eq!(taken(&log), vec!["inject 7/0 [\"content.js\"]".to_string()]);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_page_s_current_window_is_the_one_its_tab_is_in() {
        let dir = temp("current-window");
        let wanted = extension(&dir, manifest());
        let (mut host, _log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        let mut other = tab(8, "https://example.com/other");
        other.window_id = 2;
        host.set_tabs(vec![tab(7, "https://example.com/page"), other]);
        // The user is in the other window now.
        host.window_focused(Some(2));
        let popup = Endpoint {
            extension: ID.into(),
            place: Place::Page(1),
        };
        host.part_started(popup.clone());
        assert_eq!(host.windows_of(&popup).current, Some(2));
        // Opened by the button in tab 7: that tab's window, as in Chrome.
        host.page_in_tab(popup.clone(), 7);
        assert_eq!(host.windows_of(&popup).current, Some(1));
        assert_eq!(host.windows_of(&popup).last_focused, Some(2));
        assert_eq!(host.windows_of(&background()).current, Some(2));
        host.part_stopped(&popup);
        assert!(host.page_tabs.is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_call_is_answered_to_the_part_that_made_it() {
        let dir = temp("call");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        host.window_focused(Some(1));
        taken(&log);
        // Not started yet: not heard.
        let out = host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 1, "method": "tabs.query", "args": [{}]}),
        );
        assert_eq!(out, ForBrowser::default());
        assert!(taken(&log).is_empty());
        host.part_started(background());
        // (It hears of its install first.)
        assert!(taken(&log)[0].contains("runtime.onInstalled"));
        host.message(
            &background(),
            &format!("chrome-extension://{ID}/_velocity/background.html"),
            &json!({"type": "call", "id": 2, "method": "tabs.query", "args": [{"currentWindow": true}]}),
        );
        let sent = taken(&log);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].starts_with("deliver Background "), "{sent:?}");
        assert!(sent[0].contains("\"id\":2"), "{sent:?}");
        assert!(sent[0].contains("https://example.com/page"), "{sent:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_tab_the_browser_opened_is_given_back_as_a_tab() {
        let dir = temp("create");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        taken(&log);
        let out = host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 3, "method": "tabs.create", "args": [{"url": "https://example.com/new"}]}),
        );
        assert_eq!(out.requests.len(), 1);
        assert!(matches!(out.requests[0].request, Request::CreateTab(_)));
        host.set_tabs(vec![tab(11, "https://example.com/new")]);
        assert!(taken(&log)[0].contains("tabs.onCreated"));
        host.done(&out.requests[0], Ok(Some(11)));
        let sent = taken(&log);
        assert_eq!(sent.len(), 1);
        assert!(sent[0].contains("\"id\":3"), "{sent:?}");
        assert!(sent[0].contains("\"id\":11"), "{sent:?}");
        // Refused by the browser: the call fails with its words.
        host.done(&out.requests[0], Err("No window.".into()));
        assert!(taken(&log)[0].contains("No window."));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_button_change_is_reported_and_a_click_reaches_the_background() {
        let dir = temp("button");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        host.part_started(background());
        taken(&log);
        let out = host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 4, "method": "action.setBadgeText", "args": [{"text": "5"}]}),
        );
        assert_eq!(out.buttons_changed, vec![ID.to_string()]);
        assert_eq!(host.button(ID, Some(7)).unwrap().badge_text, "5");
        taken(&log);
        assert_eq!(host.button_clicked(ID, 7), Click::Clicked);
        let sent = taken(&log);
        assert!(sent[0].contains("action.onClicked"), "{sent:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_button_s_picture_is_the_extension_s_file_until_it_draws_one() {
        let dir = temp("icon");
        let mut document = manifest();
        document["action"]["default_icon"] = json!({"16": "icon16.png"});
        let wanted = extension(&dir, document);
        std::fs::write(wanted.path.join("icon16.png"), b"sixteen").unwrap();
        let (mut host, _log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        host.part_started(background());
        let icon = host.button_icon(ID, Some(7), 16).unwrap();
        assert!(icon.starts_with("data:image/png;base64,"), "{icon}");
        let rgba = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, [9u8; 4]);
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 5, "method": "action.setIcon",
                    "args": [{"tabId": 7, "imageData": {"width": 1, "height": 1, "rgba": rgba}}]}),
        );
        let drawn = host.button_icon(ID, Some(7), 16).unwrap();
        assert_ne!(drawn, icon);
        // In another tab, the extension's file still.
        assert_eq!(host.button_icon(ID, Some(8), 16).unwrap(), icon);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_background_hears_of_its_install_then_of_each_startup() {
        let dir = temp("lifecycle");
        let wanted = extension(&dir, manifest());
        let started = |expect: &str| {
            let (mut host, log) = host(&dir);
            host.sync(std::slice::from_ref(&wanted), &|_| false);
            taken(&log);
            host.part_started(background());
            // Once per run of the browser.
            host.part_stopped(&background());
            host.part_started(background());
            let sent = taken(&log);
            assert_eq!(sent.len(), 1, "{sent:?}");
            assert!(sent[0].contains(expect), "{sent:?}");
        };
        started(r#"{"args":[{"reason":"install"}],"name":"runtime.onInstalled""#);
        started("runtime.onStartup");
        // A new version: an update, with the version it had.
        let mut newer = manifest();
        newer["version"] = json!("2.0");
        std::fs::write(wanted.path.join("manifest.json"), newer.to_string()).unwrap();
        started(r#"{"previousVersion":"1.0","reason":"update"}"#);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn tab_events_reach_the_background_with_what_it_may_see() {
        let dir = temp("tab-events");
        let mut document = manifest();
        document["permissions"] = json!(["storage"]);
        let wanted = extension(&dir, document);
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        taken(&log);
        let mut other = tab(8, "https://other.example/");
        other.active = false;
        let mut private = tab(9, "https://example.com/private");
        private.private = true;
        private.active = false;
        host.set_tabs(vec![tab(7, "https://example.com/page"), other, private]);
        let sent = taken(&log);
        // Tab 8 is told of, without its address (no tabs permission, no
        // host permission for its site); tab 9, private, not at all.
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].contains("tabs.onCreated"), "{sent:?}");
        assert!(sent[0].contains("\"id\":8"), "{sent:?}");
        assert!(!sent[0].contains("other.example"), "{sent:?}");
        // Its own site's tab: with the address.
        host.set_tabs(vec![tab(7, "https://example.com/next")]);
        let sent = taken(&log);
        assert!(
            sent.iter()
                .any(|line| line.contains("tabs.onUpdated")
                    && line.contains("https://example.com/next")),
            "{sent:?}"
        );
        assert!(
            sent.iter().any(|line| line.contains("tabs.onRemoved")
                && line.contains("\"isWindowClosing\":false")),
            "{sent:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_alarm_reaches_the_background_when_due() {
        let dir = temp("alarms");
        let mut document = manifest();
        document["permissions"] = json!(["alarms"]);
        let wanted = extension(&dir, document);
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        taken(&log);
        let now = 1_700_000_000_000.0;
        host.runtime.set_now(now);
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 1, "method": "alarms.create", "args": ["poll", {"periodInMinutes": 1}]}),
        );
        taken(&log);
        assert_eq!(host.tick(now + 59_000.0), Some(now + 60_000.0));
        assert!(taken(&log).is_empty());
        assert_eq!(host.tick(now + 60_000.0), Some(now + 120_000.0));
        let sent = taken(&log);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(
            sent[0].contains("alarms.onAlarm") && sent[0].contains("\"poll\""),
            "{sent:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn alarms_need_their_permission() {
        let dir = temp("alarms-refused");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        taken(&log);
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 1, "method": "alarms.create", "args": ["x", {"delayInMinutes": 1}]}),
        );
        let sent = taken(&log);
        assert!(sent[0].contains("permission is required"), "{sent:?}");
        assert_eq!(host.tick(f64::MAX), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn window(id: u64, private: bool) -> super::super::windows_api::WindowInfo {
        super::super::windows_api::WindowInfo {
            id,
            kind: crate::extensions::windows::Kind::Normal,
            left: 0,
            top: 0,
            width: 1000,
            height: 700,
            state: "normal",
            private,
        }
    }

    #[test]
    fn windows_are_read_watched_and_opened_through_the_browser() {
        let dir = temp("windows");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        host.set_windows(vec![window(1, false)]);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        host.window_focused(Some(1));
        taken(&log);
        // A private window is not this extension's to know of.
        host.set_windows(vec![window(1, false), window(2, true), window(3, false)]);
        let sent = taken(&log);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(
            sent[0].contains("windows.onCreated") && sent[0].contains("\"id\":3"),
            "{sent:?}"
        );
        // A window that moved is told, a private one's moving is not.
        let mut moved = window(1, false);
        moved.left += 5;
        let mut private_moved = window(2, true);
        private_moved.width += 1;
        host.set_windows(vec![moved, private_moved, window(3, false)]);
        let sent = taken(&log);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(
            sent[0].contains("windows.onBoundsChanged") && sent[0].contains("\"id\":1"),
            "{sent:?}"
        );
        host.window_focused(Some(2));
        assert!(taken(&log)[0].contains("\"args\":[-1]"));
        host.window_focused(Some(1));
        taken(&log);
        let call = |host: &mut Host, id: u64, method: &str, args: Value| {
            host.message(
                &background(),
                "",
                &json!({"type": "call", "id": id, "method": method, "args": args}),
            )
        };
        call(
            &mut host,
            1,
            "windows.getCurrent",
            json!([{"populate": true}]),
        );
        let sent = taken(&log);
        assert!(
            sent[0].contains("\"focused\":true") && sent[0].contains("https://example.com/page"),
            "{sent:?}"
        );
        call(&mut host, 2, "windows.getAll", json!([]));
        let sent = taken(&log);
        // Windows 1 and 3; not the private one.
        assert!(
            sent[0].contains("\"id\":3,") && !sent[0].contains("\"incognito\":true"),
            "{sent:?}"
        );
        call(&mut host, 3, "windows.get", json!([2]));
        assert!(taken(&log)[0].contains("No window with id: 2."));
        // Opening one is the browser's; another extension's page is refused.
        let out = call(
            &mut host,
            4,
            "windows.create",
            json!([{"url": "popup.html", "type": "popup"}]),
        );
        assert!(matches!(out.requests[0].request, Request::Window(_)));
        call(
            &mut host,
            5,
            "windows.create",
            json!([{"url": "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/x.html"}]),
        );
        assert!(taken(&log)[0].contains("cannot be opened"));
        host.set_windows(vec![
            window(1, false),
            window(2, true),
            window(3, false),
            window(4, false),
        ]);
        taken(&log);
        host.done(&out.requests[0], Ok(Some(4)));
        let sent = taken(&log);
        assert!(
            sent[0].contains("\"id\":4") && sent[0].contains("\"tabs\":[]"),
            "{sent:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn net(
        host: &mut Host,
        url: &str,
        kind: super::super::dnr::ResourceType,
    ) -> Option<calls::NetAction> {
        let url = url::Url::parse(url).unwrap();
        host.net_request(&super::super::dnr::RequestInfo {
            url: &url,
            method: "GET",
            resource_type: kind,
            initiator: Some("news.example"),
            third_party: true,
            tab: Some(7),
            headers: &[],
        })
    }

    #[test]
    fn network_rules_block_redirect_and_let_a_page_through() {
        use super::super::dnr::ResourceType::{MainFrame, Script};
        use calls::NetAction;
        let dir = temp("dnr");
        let mut document = manifest();
        document["permissions"] = json!(["declarativeNetRequest"]);
        document["declarative_net_request"] =
            json!({"rule_resources": [{"id": "base", "enabled": true, "path": "rules.json"}]});
        let wanted = extension(&dir, document);
        std::fs::write(
            wanted.path.join("rules.json"),
            json!([
                {"id": 1, "action": {"type": "block"}, "condition": {"urlFilter": "||ads.example^"}},
                {"id": 2, "action": {"type": "upgradeScheme"}, "condition": {"requestDomains": ["plain.example"]}},
                {"id": 3, "action": {"type": "redirect", "redirect": {"extensionPath": "/noop.js"}},
                 "condition": {"urlFilter": "||example.com/track.js"}},
                {"id": 4, "action": {"type": "allowAllRequests"},
                 "condition": {"requestDomains": ["trusted.example"], "resourceTypes": ["main_frame"]}}
            ])
            .to_string(),
        )
        .unwrap();
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        host.set_tabs(vec![tab(7, "https://news.example/")]);
        taken(&log);
        assert_eq!(
            net(&mut host, "https://cdn.ads.example/a.js", Script),
            Some(NetAction::Block)
        );
        assert_eq!(
            net(&mut host, "http://plain.example/x.js", Script),
            Some(NetAction::Redirect("https://plain.example/x.js".into()))
        );
        // A redirect needs host access: the manifest's is example.com only.
        assert_eq!(
            net(&mut host, "https://example.com/track.js", Script),
            Some(NetAction::Redirect(format!(
                "chrome-extension://{ID}/noop.js"
            )))
        );
        assert_eq!(net(&mut host, "https://news.example/a.js", Script), None);
        // A trusted page: its requests are let through, until another page.
        assert_eq!(net(&mut host, "https://trusted.example/", MainFrame), None);
        assert_eq!(net(&mut host, "https://cdn.ads.example/a.js", Script), None);
        assert_eq!(net(&mut host, "https://news.example/", MainFrame), None);
        assert_eq!(
            net(&mut host, "https://cdn.ads.example/a.js", Script),
            Some(NetAction::Block)
        );
        // Header changes: only where the extension has host access, only for
        // a request nothing else stops.
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 21, "method": "declarativeNetRequest.updateDynamicRules",
                    "args": [{"addRules": [{"id": 21, "action": {"type": "modifyHeaders", "requestHeaders": [
                        {"header": "X-Velocity", "operation": "set", "value": "1"}]},
                        "condition": {"urlFilter": "||example.com/api"}},
                        {"id": 22, "action": {"type": "modifyHeaders", "requestHeaders": [
                        {"header": "X-Velocity", "operation": "set", "value": "1"}]},
                        "condition": {"urlFilter": "||news.example/api"}}]}]}),
        );
        taken(&log);
        match net(&mut host, "https://example.com/api/x", Script) {
            Some(NetAction::ModifyHeaders(edits)) => {
                assert_eq!(edits.len(), 1);
                assert_eq!(edits[0].name, "x-velocity");
            }
            other => panic!("header changes expected, got {other:?}"),
        }
        assert_eq!(net(&mut host, "https://news.example/api/x", Script), None);
        // Dynamic rules: kept on disk, and the rule sets switched off.
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 1, "method": "declarativeNetRequest.updateDynamicRules",
                    "args": [{"addRules": [{"id": 9, "action": {"type": "block"}, "condition": {"urlFilter": "||news.example/a.js"}}]}]}),
        );
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 2, "method": "declarativeNetRequest.updateEnabledRulesets",
                    "args": [{"disableRulesetIds": ["base"]}]}),
        );
        let sent = taken(&log);
        assert!(
            sent.iter().all(|line| line.contains("\"type\":\"result\"")),
            "{sent:?}"
        );
        assert_eq!(
            net(&mut host, "https://news.example/a.js", Script),
            Some(NetAction::Block)
        );
        assert_eq!(net(&mut host, "https://cdn.ads.example/a.js", Script), None);
        let kept =
            std::fs::read_to_string(dir.join("data").join(ID).join("dnr-dynamic-rules.json"))
                .unwrap();
        assert!(kept.contains("news.example/a.js"), "{kept}");
        // A private tab: not this extension's.
        let mut private = tab(7, "https://news.example/");
        private.private = true;
        host.set_tabs(vec![private]);
        assert_eq!(net(&mut host, "https://news.example/a.js", Script), None);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_closed_tab_ends_its_content_scripts_ports() {
        let dir = temp("closed");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        let content = Endpoint {
            extension: ID.into(),
            place: Place::ContentScript { tab: 7, frame: 0 },
        };
        host.part_started(background());
        host.part_started(content.clone());
        host.message(
            &content,
            "https://example.com/page",
            &json!({"type": "call", "id": 1, "method": "runtime.connect", "args": [null, "chan"]}),
        );
        taken(&log);
        host.set_tabs(Vec::new());
        let sent = taken(&log);
        assert!(
            sent.iter()
                .any(|line| line.starts_with("deliver Background") && line.contains("port.closed")),
            "{sent:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_message_waits_for_the_background_to_start() {
        let dir = temp("waits");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        let content = Endpoint {
            extension: ID.into(),
            place: Place::ContentScript { tab: 7, frame: 0 },
        };
        host.part_started(content.clone());
        taken(&log);
        host.message(
            &content,
            "https://example.com/page",
            &json!({"type": "call", "id": 1, "method": "runtime.sendMessage", "args": [{"hello": 1}]}),
        );
        // Not an error ("no receiver"): held while the background starts.
        assert!(taken(&log).is_empty());
        host.part_started(background());
        let sent = taken(&log);
        assert!(
            sent.iter()
                .any(|line| line.starts_with("deliver Background") && line.contains("\"hello\":1")),
            "{sent:?}"
        );
        assert!(
            !sent.iter().any(|line| line.contains("Receiving end")),
            "{sent:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_script_runs_in_a_tab_and_answers_with_its_result() {
        let dir = temp("execute");
        let mut with_scripting = manifest();
        with_scripting["permissions"] = json!(["scripting", "tabs", "webNavigation"]);
        let wanted = extension(&dir, with_scripting);
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![
            tab(7, "https://example.com/page"),
            tab(8, "https://other.example/"),
        ]);
        host.part_started(background());
        taken(&log);
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 4, "method": "scripting.executeScript",
                    "args": [{"target": {"tabId": 7}, "funcSource": "() => 5"}]}),
        );
        let sent = taken(&log);
        assert_eq!(sent.len(), 1, "{sent:?}");
        assert!(sent[0].starts_with("execute 1 7 Function"), "{sent:?}");
        // Only the extension's channel in that tab reports it.
        let elsewhere = Endpoint {
            extension: ID.into(),
            place: Place::ContentScript { tab: 8, frame: 0 },
        };
        let content = Endpoint {
            extension: ID.into(),
            place: Place::ContentScript { tab: 7, frame: 0 },
        };
        host.part_started(elsewhere.clone());
        host.part_started(content.clone());
        taken(&log);
        let report = json!({"type": "executed", "token": 1, "result": 5});
        host.message(&elsewhere, "https://other.example/", &report);
        assert!(taken(&log).is_empty());
        host.message(&content, "https://example.com/page", &report);
        let sent = taken(&log);
        assert!(
            sent.iter()
                .any(|line| line.starts_with("deliver Background")
                    && line.contains("\"id\":4")
                    && line.contains("\"result\":5")),
            "{sent:?}"
        );
        // A site it has no access to: refused.
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 5, "method": "scripting.executeScript",
                    "args": [{"target": {"tabId": 8}, "funcSource": "() => 5"}]}),
        );
        assert!(taken(&log)[0].contains("Cannot access contents"));
        // Its navigation is told, with the permission.
        host.navigation(
            7,
            &super::super::web_navigation::Step::Completed,
            "https://example.com/page",
        );
        assert!(taken(&log)[0].contains("webNavigation.onCompleted"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_search_goes_to_the_browser_with_the_permission_only() {
        let dir = temp("search");
        let mut searching = manifest();
        searching["permissions"] = json!(["search"]);
        let wanted = extension(&dir, searching);
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        taken(&log);
        let call = |host: &mut Host, id: u64, args: Value| {
            host.message(
                &background(),
                "",
                &json!({"type": "call", "id": id, "method": "search.query", "args": args}),
            )
        };
        let out = call(
            &mut host,
            1,
            json!([{"text": " rust servo ", "disposition": "NEW_TAB"}]),
        );
        assert!(matches!(&out.requests[..], [pending] if pending.request
            == Request::Search { text: "rust servo".into(), new_tab: true, tab: None }));
        let out = call(&mut host, 2, json!([{"text": "x", "tabId": 4}]));
        assert!(matches!(&out.requests[..], [pending] if pending.request
            == Request::Search { text: "x".into(), new_tab: false, tab: Some(4) }));
        for bad in [
            json!([{"text": ""}]),
            json!([{"text": "x", "disposition": "ELSEWHERE"}]),
        ] {
            let out = call(&mut host, 3, bad);
            assert!(out.requests.is_empty());
        }
        let _ = std::fs::remove_dir_all(&dir);
        // Without the permission: nothing.
        let dir = temp("search-none");
        let wanted = extension(&dir, manifest());
        let (mut quiet, log) = super::tests::host(&dir);
        quiet.sync(&[wanted], &|_| false);
        quiet.part_started(background());
        taken(&log);
        let out = call(&mut quiet, 1, json!([{"text": "x"}]));
        assert!(out.requests.is_empty());
        assert!(taken(&log)[0].contains("permission is required"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_sign_in_page_ends_at_the_extension_s_redirect_address() {
        use super::super::dnr::{RequestInfo, ResourceType::MainFrame};
        let dir = temp("auth");
        let mut signing = manifest();
        signing["permissions"] = json!(["identity"]);
        let wanted = extension(&dir, signing);
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        host.part_started(background());
        taken(&log);
        let call = |host: &mut Host, id: u64, args: Value| {
            host.message(
                &background(),
                "",
                &json!({"type": "call", "id": id, "method": "identity.launchWebAuthFlow", "args": args}),
            )
        };
        // Without the user at the page there is nothing to try.
        let out = call(&mut host, 1, json!([{"url": "https://login.example/auth"}]));
        assert!(out.requests.is_empty());
        assert!(taken(&log)[0].contains("User interaction required"));
        // A page that is not an address of the web is refused.
        call(
            &mut host,
            2,
            json!([{"url": "file:///etc/passwd", "interactive": true}]),
        );
        assert!(taken(&log)[0].contains("Invalid url"));
        // The page is opened as a tab; its number is the flow's.
        let out = call(
            &mut host,
            3,
            json!([{"url": "https://login.example/auth", "interactive": true}]),
        );
        assert_eq!(out.requests.len(), 1, "{:?}", out.requests);
        let opened = out.requests[0].clone();
        assert!(matches!(&opened.request, Request::CreateTab(create)
            if create.url.as_deref() == Some("https://login.example/auth") && create.active));
        host.done(&opened, Ok(Some(9)));
        assert!(taken(&log).is_empty(), "nobody asked the part for the tab");
        // The page goes to the redirect address: the call is answered with
        // it, the tab is closed, the address is never fetched.
        let to = format!("https://{ID}.chromiumapp.org/cb?code=abc");
        let target = url::Url::parse(&to).unwrap();
        let action = host.net_request(&RequestInfo {
            url: &target,
            method: "GET",
            resource_type: MainFrame,
            initiator: None,
            third_party: false,
            tab: Some(9),
            headers: &[],
        });
        assert_eq!(action, Some(calls::NetAction::Block));
        let told = taken(&log);
        assert!(
            told[0].contains("code=abc") && told[0].contains("\"id\":3"),
            "{told:?}"
        );
        let queued = super::super::shared::take_for_browser();
        assert!(
            matches!(&queued[..], [out] if matches!(&out.requests[..], [closing]
                if closing.request == Request::RemoveTabs(vec![9]))),
            "{queued:?}"
        );
        // A page the user closes: the call fails.
        let out = call(
            &mut host,
            4,
            json!([{"url": "https://login.example/auth", "interactive": true}]),
        );
        host.done(&out.requests[0].clone(), Ok(Some(11)));
        host.set_tabs(vec![
            tab(7, "https://example.com/page"),
            tab(11, "https://login.example/auth"),
        ]);
        assert!(!taken(&log)
            .iter()
            .any(|told| told.contains("did not approve")));
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        assert!(taken(&log)
            .iter()
            .any(|told| told.contains("did not approve")));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn web_request_listeners_see_what_goes_out_and_only_with_the_permission() {
        use super::super::dnr::ResourceType::Script;
        let dir = temp("webrequest");
        let mut watching = manifest();
        watching["permissions"] = json!(["webRequest"]);
        let wanted = extension(&dir, watching);
        let (mut seeing, log) = host(&dir);
        seeing.sync(&[wanted], &|_| false);
        seeing.set_tabs(vec![tab(7, "https://example.com/page")]);
        seeing.part_started(background());
        taken(&log);
        assert_eq!(net(&mut seeing, "https://example.com/app.js", Script), None);
        let sent = taken(&log);
        assert_eq!(sent.len(), 3, "{sent:?}");
        assert!(sent[0].contains("webRequest.onBeforeRequest"), "{sent:?}");
        assert!(
            sent[1].contains("webRequest.onBeforeSendHeaders"),
            "{sent:?}"
        );
        assert!(sent[2].contains("webRequest.onSendHeaders"), "{sent:?}");
        assert!(sent[1].contains("\"requestHeaders\""), "{sent:?}");
        assert!(!sent[0].contains("requestHeaders"), "{sent:?}");
        assert!(
            sent[0].contains("\"type\":\"script\"") && sent[0].contains("\"tabId\":7"),
            "{sent:?}"
        );
        // A site it has no host permission for: not told.
        net(&mut seeing, "https://other.example/app.js", Script);
        assert!(taken(&log).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
        // Without the permission: nothing.
        let dir = temp("webrequest-none");
        let wanted = extension(&dir, manifest());
        let (mut quiet, log) = host(&dir);
        quiet.sync(&[wanted], &|_| false);
        quiet.set_tabs(vec![tab(7, "https://example.com/page")]);
        quiet.part_started(background());
        taken(&log);
        net(&mut quiet, "https://example.com/app.js", Script);
        assert!(taken(&log).is_empty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_extension_that_reloads_itself_is_started_anew() {
        let dir = temp("reload");
        let wanted = extension(&dir, manifest());
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.part_started(background());
        taken(&log);
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 1, "method": "runtime.reload", "args": []}),
        );
        let sent = taken(&log);
        let stopped = sent
            .iter()
            .position(|line| line.starts_with("stop "))
            .unwrap();
        let started = sent
            .iter()
            .position(|line| line.starts_with("start "))
            .unwrap();
        assert!(stopped < started, "{sent:?}");
        // Still there, and its parts are to start again.
        assert_eq!(host.running().count(), 1);
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_content_script_asking_for_session_storage_waits_for_the_extension_to_open_it() {
        let dir = temp("session-wait");
        let mut with_storage = manifest();
        with_storage["permissions"] = json!(["storage"]);
        let wanted = extension(&dir, with_storage);
        let (mut host, log) = host(&dir);
        host.sync(&[wanted], &|_| false);
        host.set_tabs(vec![tab(7, "https://example.com/page")]);
        let content = Endpoint {
            extension: ID.into(),
            place: Place::ContentScript { tab: 7, frame: 0 },
        };
        host.part_started(content.clone());
        host.part_started(background());
        taken(&log);
        let ask = json!({"type": "call", "id": 4, "method": "storage.session.get", "args": [null]});
        host.message(&content, "https://example.com/page", &ask);
        // Not refused at once: the background has just started.
        assert!(taken(&log).is_empty());
        host.message(
            &background(),
            "",
            &json!({"type": "call", "id": 5, "method": "storage.session.setAccessLevel",
                    "args": [{"accessLevel": "TRUSTED_AND_UNTRUSTED_CONTEXTS"}]}),
        );
        let sent = taken(&log);
        assert!(
            sent.iter()
                .any(|line| line.starts_with("deliver ContentScript") && line.contains("\"id\":4")),
            "{sent:?}"
        );
        assert!(
            !sent.iter().any(|line| line.contains("not allowed")),
            "{sent:?}"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
}
