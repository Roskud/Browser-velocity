//! The browser's side of the bridge of `api.js`: what comes from a part of
//! an extension (a call, an answer to a message, a port's message) and what
//! goes back - answers, events, messages to other parts, and what the
//! browser itself has to do (open a tab...).
//!
//! The engine's layer gives every bridge message to [`Runtime::from_part`]
//! with who sent it, sends what [`Effects::send`] holds, and does what
//! [`Effects::requests`] asks, answering each with [`answer`].

use std::collections::{BTreeMap, HashMap};
use std::path::PathBuf;

use serde_json::{json, Value};

use super::access::Access;
use super::action::{ActionState, Click};
use super::messaging::{Delivery, Endpoint, Place, Router, Sender, Sent, NO_RECEIVER};
use super::storage::{self, changes_json, Area, StorageArea};
use super::tabs::{self, tab_json, Create, TabInfo, Update, WindowsOfCaller};
use crate::extensions::manifest::Manifest;

/// One installed, enabled extension as the runtime keeps it.
#[derive(Debug)]
pub struct Extension {
    pub id: String,
    /// Where its storage files are.
    pub data_dir: PathBuf,
    pub manifest: Manifest,
    pub access: Access,
    pub action: Option<ActionState>,
    storage: HashMap<Area, StorageArea>,
}

impl Extension {
    pub fn new(id: String, data_dir: PathBuf, manifest: Manifest, access: Access) -> Extension {
        let action = ActionState::of(manifest.document());
        Extension {
            id,
            data_dir,
            manifest,
            access,
            action,
            storage: HashMap::new(),
        }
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

/// What the browser itself has to do for a call; when it is done (or
/// failed), it answers call `id` of `to` with [`answer`].
#[derive(Debug, Clone, PartialEq)]
pub enum Request {
    CreateTab(Create),
    UpdateTab(u64, Update),
    RemoveTabs(Vec<u64>),
    ReloadTab {
        tab: u64,
        bypass_cache: bool,
    },
    /// Open this page of the extension (a path in it) as its options.
    OpenOptionsPage(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Pending {
    pub to: Endpoint,
    pub id: u64,
    pub request: Request,
}

/// What follows a bridge message.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct Effects {
    /// Bridge messages to send, each to a part.
    pub send: Vec<(Endpoint, Value)>,
    pub requests: Vec<Pending>,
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

/// The browser's extension runtime: its extensions and their messages.
#[derive(Default)]
pub struct Runtime {
    pub extensions: BTreeMap<String, Extension>,
    router: Router,
    /// A message's call in the router, to the asker's call id.
    asked: BTreeMap<u64, u64>,
}

impl Runtime {
    pub fn add(&mut self, extension: Extension) {
        self.extensions.insert(extension.id.clone(), extension);
    }

    /// A part started: its page or frame has the API and listens.
    pub fn part_started(&mut self, endpoint: Endpoint) {
        self.router.started(endpoint);
    }

    /// A part stopped: its ports close at their other ends.
    pub fn part_stopped(&mut self, endpoint: &Endpoint) -> Effects {
        let mut effects = Effects::default();
        for (port, other) in self.router.stopped(endpoint) {
            effects.to(&other, json!({"type": "port.closed", "port": port.id}));
        }
        effects
    }

    /// Tab `tab` went to another page: what was given or set for it alone
    /// goes (`activeTab`, the button's values), and its content scripts
    /// stop (the engine's layer reports their frames with `part_stopped`).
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
        let mut effects = Effects::default();
        for (port, other) in self.router.tab_closed(tab) {
            effects.to(&other, json!({"type": "port.closed", "port": port.id}));
        }
        effects
    }

    /// The user clicked `extension`'s button in tab `tab`: it gets the tab
    /// with `activeTab`; with no popup, its background hears of it.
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
        // the rest is for the extension's own pages.
        if from_content
            && !matches!(method, "runtime.sendMessage" | "runtime.connect")
            && !namespace.starts_with("storage.")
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
        if area == Area::Session && matches!(caller.endpoint.place, Place::ContentScript { .. }) {
            return fail("Access to storage is not allowed from this context.");
        }
        let arg = args.first().unwrap_or(&Value::Null);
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
            for part in self.router.running_of(&extension) {
                if area == Area::Session && matches!(part.place, Place::ContentScript { .. }) {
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
        let background = part(Place::Background);
        let content = part(Place::ContentScript { tab: 3, frame: 0 });
        runtime.part_started(background.clone());
        runtime.part_started(content.clone());
        let from = caller(
            Place::ContentScript { tab: 3, frame: 0 },
            "https://www.youtube.com/",
        );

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
        let effects = runtime.from_part(&popup, &call(9, "bookmarks.get", json!([])), &tabs);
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
}
