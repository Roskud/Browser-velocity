//! The browser's side of the extensions' runtime, where the browser runs
//! them itself (Servo): the host (`extensions::runtime::shared`) is told
//! what the browser's tabs and windows are, its alarms are kept, and what it
//! leaves for the browser - a tab to open, change, reload or close, an
//! extension's options to show, a permission to ask the user for - is done
//! here, and answered.

use std::cell::RefCell;
use std::collections::HashMap;
use std::time::{Duration, Instant};

use serde_json::json;
use tao::window::WindowId;

use super::App;
use crate::browser::infobars::InfobarAction;
use crate::extensions::runtime::calls::{Pending, Request};
use crate::extensions::runtime::cookies_api;
use crate::extensions::runtime::host::ForBrowser;
use crate::extensions::runtime::shared;
use crate::extensions::runtime::tabs::TabInfo;
use crate::extensions::runtime::windows_api::WindowInfo;
use crate::extensions::windows::Kind;

/// How often the host is given the time, at most, for its alarms.
const TICK_EVERY: Duration = Duration::from_secs(1);

/// What the browser keeps of the host's world between turns.
#[derive(Default)]
pub struct ExtensionHost {
    /// The number each window has for extensions.
    window_numbers: HashMap<WindowId, u64>,
    next_window_number: u64,
    told_tabs: Vec<TabInfo>,
    told_windows: Vec<WindowInfo>,
    told_focus: Option<Option<u64>>,
    next_tick: Option<Instant>,
    /// The buttons' pictures each window was sent, and for which tab.
    icons_sent: HashMap<WindowId, (Option<u64>, String)>,
    /// The pictures may have changed in every tab.
    icons_stale: bool,
    /// The cookies as the last look found them (none before the first), for
    /// `cookies.onChanged`.
    cookies_seen: std::rc::Rc<RefCell<Option<Vec<cookies_api::Rec>>>>,
    /// The downloads, history and bookmarks as the last look found them.
    data_seen: HashMap<&'static str, Vec<serde_json::Value>>,
    /// Those whose first look was asked for (and may not be answered yet).
    data_asked: std::collections::HashSet<&'static str>,
}

impl ExtensionHost {
    /// The extensions changed: their buttons' pictures are sent again.
    pub fn icons_stale(&mut self) {
        self.icons_stale = true;
    }
}

thread_local! {
    /// Permission requests waiting for the user, by the notice's number.
    static ASKED: RefCell<HashMap<u64, Pending>> = RefCell::new(HashMap::new());
}

/// The milliseconds since the Unix epoch, as alarms count them.
fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|since| since.as_secs_f64() * 1000.0)
        .unwrap_or(0.0)
}

impl App {
    /// The extensions' turn: the host learns what changed, and what it left
    /// for the browser is done.
    pub(super) fn extensions_turn(&mut self) {
        if !shared::installed() {
            return;
        }
        if shared::ui_language() != self.core.language {
            shared::set_ui_language(&self.core.language);
        }
        self.tell_extensions_the_browser();
        let now = Instant::now();
        if self.extension_host.next_tick.is_none_or(|at| now >= at) {
            self.extension_host.next_tick = Some(now + TICK_EVERY);
            shared::with(|host| host.tick(now_ms()));
            self.look_for_cookie_changes();
            self.look_for_data_changes(false);
        } else if self.extension_host.cookies_seen.borrow().is_none() {
            // The first look is at once: what happens before it would be
            // missed, and a page that listens has just begun to.
            self.look_for_cookie_changes();
        }
        // A page that listens has just begun to: its first look is at once
        // (what happens before it would be missed).
        self.look_for_data_changes(true);
        for out in shared::take_for_browser() {
            self.do_for_extensions(out);
        }
        for (extension, command) in shared::take_key_commands() {
            let Some(id) = self.current_window_id() else {
                continue;
            };
            let core = &mut self.core;
            if let Some(win) = self.windows.get_mut(&id) {
                if let Err(err) = win.run_extension_command(core, &extension, &command) {
                    tracing::debug!(%extension, %command, ?err, "an extension's keyboard command did nothing");
                }
            }
        }
        self.send_button_icons();
    }

    /// Sends each window the pictures of the extensions' buttons in its
    /// active tab, when they changed or another tab became active.
    fn send_button_icons(&mut self) {
        let stale = std::mem::take(&mut self.extension_host.icons_stale);
        let sent = &mut self.extension_host.icons_sent;
        sent.retain(|id, _| self.windows.contains_key(id));
        for (id, win) in self.windows.iter_mut() {
            let tab = win.strip.active_id();
            let before = sent.get(id);
            if !stale && before.is_some_and(|(shown, _)| *shown == tab) {
                continue;
            }
            let icons = win.extension_icons(&self.core);
            let text = icons.to_string();
            if before.map(|(_, sent)| sent) != Some(&text) {
                win.chrome_event("extension_icons", &json!({ "icons": icons }));
            }
            sent.insert(*id, (tab, text));
        }
    }

    /// The number of window `id` for extensions.
    fn extension_window_number(&mut self, id: WindowId) -> u64 {
        let host = &mut self.extension_host;
        *host.window_numbers.entry(id).or_insert_with(|| {
            host.next_window_number += 1;
            host.next_window_number
        })
    }

    /// Tells the host the browser's windows, tabs and focus, when they
    /// changed.
    pub(super) fn tell_extensions_the_browser(&mut self) {
        let ids: Vec<WindowId> = self.windows.keys().copied().collect();
        let mut windows = Vec::new();
        let mut tabs = Vec::new();
        for id in ids {
            let number = self.extension_window_number(id);
            let Some(win) = self.windows.get(&id) else {
                continue;
            };
            let (width, height) = win.logical_size();
            let placement = win.placement();
            windows.push(WindowInfo {
                id: number,
                kind: Kind::Normal,
                left: placement.as_ref().map_or(0, |p| i64::from(p.x)),
                top: placement.as_ref().map_or(0, |p| i64::from(p.y)),
                width: width as i64,
                height: height as i64,
                state: if win.is_minimized() {
                    "minimized"
                } else if placement.as_ref().is_some_and(|p| p.maximized) {
                    "maximized"
                } else {
                    "normal"
                },
                private: win.private,
            });
            let active = win.strip.active_id();
            for (index, tab) in win.strip.tabs().iter().enumerate() {
                tabs.push(TabInfo {
                    id: tab.id,
                    window_id: number,
                    index,
                    url: tab.url.clone(),
                    title: tab.title.clone(),
                    favicon_url: tab.favicon.clone(),
                    active: active == Some(tab.id),
                    pinned: tab.pinned,
                    audible: tab.audible,
                    muted: tab.muted,
                    loading: tab.loading,
                    discarded: tab.state != crate::tabs::TabState::Live,
                    private: win.private,
                    opener: None,
                    width: width as u32,
                    height: height as u32,
                    zoom: tab.zoom,
                });
            }
        }
        self.extension_host
            .window_numbers
            .retain(|id, _| self.windows.contains_key(id));
        // The windows of extensions' own, as windows with one tab each.
        for (window, tab) in self.extension_windows.for_host() {
            windows.push(window);
            tabs.push(tab);
        }
        let focus = self
            .current_window_id()
            .and_then(|id| self.extension_host.window_numbers.get(&id).copied());
        let host = &mut self.extension_host;
        if host.told_windows != windows {
            host.told_windows = windows.clone();
            shared::with(|h| h.set_windows(windows));
        }
        if host.told_tabs != tabs {
            host.told_tabs = tabs.clone();
            shared::with(|h| h.set_tabs(tabs));
        }
        if host.told_focus != Some(focus) {
            host.told_focus = Some(focus);
            shared::with(|h| h.window_focused(focus));
        }
    }

    /// The number window `id` has for extensions.
    pub(crate) fn window_number_of(&self, id: WindowId) -> Option<u64> {
        self.extension_host.window_numbers.get(&id).copied()
    }

    /// The window an extension's request is for: its number, or the one the
    /// user is in.
    fn window_for_extension(&self, number: Option<u64>) -> Option<WindowId> {
        number
            .and_then(|number| {
                self.extension_host
                    .window_numbers
                    .iter()
                    .find(|(_, n)| **n == number)
                    .map(|(id, _)| *id)
            })
            .filter(|id| self.windows.contains_key(id))
            .or_else(|| self.current_window_id())
    }

    /// The window that has tab `tab`.
    fn window_of_tab(&self, tab: u64) -> Option<WindowId> {
        self.windows
            .iter()
            .find(|(_, win)| win.strip.get(tab).is_some())
            .map(|(id, _)| *id)
    }

    /// Does what the host left for the browser, and answers it.
    fn do_for_extensions(&mut self, out: ForBrowser) {
        if !out.buttons_changed.is_empty() {
            self.extension_host.icons_stale = true;
            for win in self.windows.values_mut() {
                win.mark_dirty();
            }
        }
        for pending in out.requests {
            let result = self.do_extension_request(&pending);
            if let Some(result) = result {
                // What was done shows in the tabs first.
                self.tell_extensions_the_browser();
                shared::with(|host| host.done(&pending, result));
            }
        }
    }

    /// One request: its answer, or None when it is answered later (a
    /// permission the user is asked for).
    fn do_extension_request(&mut self, pending: &Pending) -> Option<Result<Option<u64>, String>> {
        let result = match &pending.request {
            Request::CreateTab(create) => {
                let Some(id) = self.window_for_extension(create.window_id) else {
                    return Some(Err("No window to open the tab in.".into()));
                };
                let core = &mut self.core;
                let Some(win) = self.windows.get_mut(&id) else {
                    return Some(Err("No window to open the tab in.".into()));
                };
                let url = create
                    .url
                    .clone()
                    .unwrap_or_else(|| "velocity://newtab".into());
                let at = create
                    .index
                    .map(crate::tabs::InsertAt::Index)
                    .unwrap_or(crate::tabs::InsertAt::End);
                let tab = win.open_tab(
                    core,
                    &url,
                    at,
                    create.active,
                    create.opener,
                    crate::tabs::DEFAULT_CONTEXT,
                );
                Ok(Some(tab))
            }
            Request::UpdateTab(tab, update) => {
                let Some(id) = self.window_of_tab(*tab) else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                let core = &mut self.core;
                let Some(win) = self.windows.get_mut(&id) else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                if let Some(url) = &update.url {
                    win.navigate_display(core, *tab, url, false, false);
                }
                if update.active == Some(true) {
                    win.activate_tab(core, *tab);
                }
                if let Some(muted) = update.muted {
                    win.set_tab_muted(*tab, muted);
                }
                Ok(Some(*tab))
            }
            Request::RemoveTabs(tabs) => {
                for tab in tabs {
                    if let Some(id) = self.window_of_tab(*tab) {
                        if let Some(win) = self.windows.get_mut(&id) {
                            win.close_tab(&mut self.core, *tab);
                        }
                    }
                }
                Ok(None)
            }
            Request::Data(call) => {
                let (call, pending) = (call.clone(), pending.clone());
                let writes = call.changes_bookmarks();
                let control = call.control();
                self.core.db_then(
                    move |conn| Ok(crate::extensions::data_api::answer(conn, &call)),
                    move |app, result| {
                        let result = match result {
                            Ok(answer) => answer,
                            Err(error) => Err(error.to_string()),
                        };
                        if let (Some((row, action)), true) = (control, result.is_ok()) {
                            use crate::extensions::data_api::DownloadControl;
                            use crate::webview::host::DownloadAction;
                            app.core
                                .queue(crate::app::shell::state::AppAction::ControlDownload {
                                    row,
                                    action: match action {
                                        DownloadControl::Pause => DownloadAction::Pause,
                                        DownloadControl::Resume => DownloadAction::Resume,
                                        DownloadControl::Cancel => DownloadAction::Cancel,
                                    },
                                });
                        }
                        if writes && result.is_ok() {
                            app.core
                                .queue(crate::app::shell::state::AppAction::BookmarksChanged);
                        }
                        shared::with(|host| host.done_value(&pending, result));
                    },
                );
                return None;
            }
            // The host and the engine's layer keep these; they never come here.
            Request::Search { text, new_tab, tab } => {
                let url = self.core.search_engine().search_url(text);
                let target = tab.and_then(|tab| self.window_of_tab(tab).map(|id| (id, Some(tab))));
                let (id, tab) = match (new_tab, target) {
                    (false, Some(found)) => found,
                    (false, None) if tab.is_some() => {
                        return Some(Err(format!("No tab with id: {}.", tab.unwrap_or_default())))
                    }
                    _ => {
                        let Some(id) = self.window_for_extension(None) else {
                            return Some(Err("No window to search in.".into()));
                        };
                        let active = self
                            .windows
                            .get(&id)
                            .and_then(|win| win.strip.active_id())
                            .filter(|_| !new_tab);
                        (id, active)
                    }
                };
                let core = &mut self.core;
                let Some(win) = self.windows.get_mut(&id) else {
                    return Some(Err("No window to search in.".into()));
                };
                match tab {
                    Some(tab) => win.navigate_display(core, tab, &url, false, false),
                    None => {
                        win.open_tab(
                            core,
                            &url,
                            crate::tabs::InsertAt::End,
                            true,
                            None,
                            crate::tabs::DEFAULT_CONTEXT,
                        );
                    }
                }
                Ok(None)
            }
            Request::Offscreen(_) | Request::ReloadExtension | Request::WebAuth { .. } => {
                Err("An offscreen document is not the browser's to make.".into())
            }
            Request::Sessions(call) => {
                let extension = pending.to.extension.clone();
                let shown = |tab: &crate::tabs::ClosedTab| {
                    let visible = shared::with(|host| host.url_visible(&extension, &tab.url))
                        .unwrap_or(false);
                    let mut value = json!({
                        "sessionId": tab.closed_at_ms.to_string(),
                        "index": tab.index,
                        "pinned": tab.pinned,
                        "windowId": -1,
                    });
                    if visible {
                        value["url"] = json!(tab.url);
                        value["title"] = json!(tab.title);
                    }
                    json!({ "lastModified": tab.closed_at_ms / 1000, "tab": value })
                };
                let Some(id) = self.current_window_id() else {
                    return Some(Err("No window.".into()));
                };
                let core = &mut self.core;
                let Some(win) = self.windows.get_mut(&id).filter(|win| !win.private) else {
                    return Some(Err("No window.".into()));
                };
                let result = match call {
                    crate::extensions::runtime::calls::SessionsCall::Recent { max } => {
                        Ok(serde_json::Value::Array(
                            win.strip.closed().take(*max).map(shown).collect(),
                        ))
                    }
                    crate::extensions::runtime::calls::SessionsCall::Restore { id } => {
                        let nth = match id {
                            None => Some(0),
                            Some(id) => win
                                .strip
                                .closed()
                                .position(|tab| tab.closed_at_ms.to_string() == *id),
                        };
                        match nth {
                            Some(nth) => {
                                let restored = win.strip.closed().nth(nth).map(&shown);
                                win.reopen_closed_tab_at(core, nth);
                                restored.ok_or_else(|| {
                                    "There are no recently closed sessions.".to_string()
                                })
                            }
                            None if id.is_none() => {
                                Err("There are no recently closed sessions.".to_string())
                            }
                            None => Err("Invalid session id.".to_string()),
                        }
                    }
                };
                shared::with(|host| host.done_value(pending, result));
                return None;
            }
            Request::Cookies(call) => {
                self.extension_cookies(pending, call);
                return None;
            }
            Request::Capture(tab) => {
                use base64::Engine as _;
                let pending = pending.clone();
                let view = self
                    .window_of_tab(*tab)
                    .and_then(|id| self.windows.get(&id))
                    .and_then(|win| win.view(*tab));
                let Some(view) = view else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                view.capture_png(move |picture| {
                    let result = picture.map(|png| {
                        serde_json::Value::String(format!(
                            "data:image/png;base64,{}",
                            base64::engine::general_purpose::STANDARD.encode(png)
                        ))
                    });
                    shared::with(|host| host.done_value(&pending, result));
                });
                return None;
            }
            Request::Notify { title, message } => {
                let name = shared::with(|host| {
                    host.runtime()
                        .extensions
                        .get(&pending.to.extension)
                        .map(|ext| ext.manifest.name.clone())
                })
                .flatten()
                .unwrap_or_else(|| pending.to.extension.clone());
                let name = self
                    .core
                    .extensions_installed
                    .iter()
                    .find(|each| each.id == pending.to.extension)
                    .map(|each| each.name.clone())
                    .unwrap_or(name);
                if let Some(win) = self
                    .current_window_id()
                    .and_then(|id| self.windows.get(&id))
                {
                    let _ = win.show_site_notification(&self.core, None, &name, title, message);
                }
                Ok(None)
            }
            Request::SetZoom { tab, factor } => {
                let Some(id) = self.window_of_tab(*tab) else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                let core = &mut self.core;
                if let Some(win) = self.windows.get_mut(&id) {
                    win.set_tab_zoom(core, *tab, *factor);
                }
                Ok(None)
            }
            Request::DuplicateTab(tab) => {
                let Some(id) = self.window_of_tab(*tab) else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                let core = &mut self.core;
                match self
                    .windows
                    .get_mut(&id)
                    .and_then(|win| win.duplicate_tab(core, *tab))
                {
                    Some(new) => Ok(Some(new)),
                    None => Err(format!("No tab with id: {tab}.")),
                }
            }
            Request::MoveTab { tab, index } => {
                let Some(id) = self.window_of_tab(*tab) else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                if let Some(win) = self.windows.get_mut(&id) {
                    win.strip.move_tab(*tab, *index);
                    win.mark_dirty();
                }
                Ok(Some(*tab))
            }
            Request::ReloadTab { tab, bypass_cache } => {
                let Some(id) = self.window_of_tab(*tab) else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                let Some(win) = self.windows.get_mut(&id) else {
                    return Some(Err(format!("No tab with id: {tab}.")));
                };
                win.reload_tab(&mut self.core, *tab, *bypass_cache);
                Ok(None)
            }
            Request::OpenOptionsPage(path) => {
                let url = format!(
                    "chrome-extension://{}/{}",
                    pending.to.extension,
                    path.trim_start_matches('/')
                );
                let Some(id) = self.current_window_id() else {
                    return Some(Err("No window to open the options in.".into()));
                };
                let Some(win) = self.windows.get_mut(&id) else {
                    return Some(Err("No window to open the options in.".into()));
                };
                win.open_tab(
                    &mut self.core,
                    &url,
                    crate::tabs::InsertAt::End,
                    true,
                    None,
                    crate::tabs::DEFAULT_CONTEXT,
                );
                Ok(None)
            }
            Request::AskPermissions(wanted) => {
                let name = shared::with(|host| {
                    host.runtime()
                        .extensions
                        .get(&pending.to.extension)
                        .map(|ext| ext.manifest.name.clone())
                })
                .flatten()
                .unwrap_or_else(|| pending.to.extension.clone());
                let what: Vec<String> = wanted
                    .apis
                    .iter()
                    .chain(wanted.origins.iter())
                    .cloned()
                    .collect();
                let Some(id) = self.current_window_id() else {
                    return Some(Err("No window to ask in.".into()));
                };
                let Some(win) = self.windows.get_mut(&id) else {
                    return Some(Err("No window to ask in.".into()));
                };
                let number = win.add_infobar(
                    "info",
                    &format!("ext-permission:{}", pending.id),
                    "infobar.ext_permission",
                    json!({ "name": name, "what": what.join(", ") }),
                    vec![
                        InfobarAction {
                            id: "allow".into(),
                            label_key: "infobar.ext_allow".into(),
                            primary: true,
                        },
                        InfobarAction {
                            id: "deny".into(),
                            label_key: "infobar.ext_deny".into(),
                            primary: false,
                        },
                    ],
                );
                ASKED.with(|asked| asked.borrow_mut().insert(number, pending.clone()));
                return None;
            }
            // Windows of extensions' own, and what asks for them.
            Request::Window(window) => return self.extension_window_for_host(pending, window),
        };
        Some(result)
    }
}

/// A cookie of the engine as an extension is told of it.
fn cookie_rec(cookie: &crate::webview::host::StoredCookie) -> cookies_api::Rec {
    use crate::migration::SameSite;
    cookies_api::Rec {
        name: cookie.name.clone(),
        value: cookie.value.clone(),
        domain: cookie.domain.clone(),
        path: cookie.path.clone(),
        secure: cookie.secure,
        http_only: cookie.http_only,
        same_site: match cookie.same_site {
            SameSite::Unspecified => "unspecified",
            SameSite::None => "no_restriction",
            SameSite::Lax => "lax",
            SameSite::Strict => "strict",
        },
        expires: cookie.expires_unix_s.map(|seconds| seconds as f64),
    }
}

/// What changed between two looks at the cookies: (cookie, removed, cause).
fn cookie_changes(
    before: &[cookies_api::Rec],
    after: &[cookies_api::Rec],
    now: f64,
) -> Vec<(cookies_api::Rec, bool, &'static str)> {
    let same = |a: &cookies_api::Rec, b: &cookies_api::Rec| {
        a.name == b.name && a.domain == b.domain && a.path == b.path
    };
    let mut changes = Vec::new();
    for old in before {
        match after.iter().find(|new| same(old, new)) {
            None => {
                let expired = old.expires.is_some_and(|at| at <= now);
                changes.push((
                    old.clone(),
                    true,
                    if expired { "expired" } else { "explicit" },
                ));
            }
            Some(new) if new != old => {
                changes.push((old.clone(), true, "overwrite"));
                changes.push((new.clone(), false, "explicit"));
            }
            Some(_) => {}
        }
    }
    for new in after {
        if !before.iter().any(|old| same(old, new)) {
            changes.push((new.clone(), false, "explicit"));
        }
    }
    changes
}

impl App {
    /// The events of `downloads`, `history` and `bookmarks`: while an
    /// extension listens, the data is read once a tick and what differs
    /// from the last look is told (the database says nothing of changes).
    fn look_for_data_changes(&mut self, first_only: bool) {
        type Read = fn(&rusqlite::Connection) -> Result<Vec<serde_json::Value>, String>;
        type Diff = fn(
            &[serde_json::Value],
            &[serde_json::Value],
        ) -> Vec<(&'static str, Vec<serde_json::Value>)>;
        use crate::extensions::data_api as api;
        let spaces: [(&'static str, Read, Diff); 3] = [
            ("downloads", api::download_items, api::download_events),
            ("history", api::history_items, api::history_events),
            ("bookmarks", api::bookmark_items, api::bookmark_events),
        ];
        for (space, read, diff) in spaces {
            if !shared::with(|host| host.wants_changes_of(space)).unwrap_or(false) {
                self.extension_host.data_seen.remove(space);
                self.extension_host.data_asked.remove(space);
                continue;
            }
            if first_only && !self.extension_host.data_asked.insert(space) {
                continue;
            }
            self.extension_host.data_asked.insert(space);
            self.core.db_then(
                move |conn| Ok(read(conn)),
                move |app, result| {
                    let Ok(Ok(after)) = result else {
                        return;
                    };
                    let before = app.extension_host.data_seen.insert(space, after.clone());
                    if let Some(before) = before {
                        let events = diff(&before, &after);
                        if !events.is_empty() {
                            shared::with(|host| host.data_changed(space, &events));
                        }
                    }
                },
            );
        }
    }

    /// `cookies.onChanged`: while an extension listens, the ordinary
    /// profile's cookies are looked at once a tick and what differs from the
    /// last look is told (the engine does not say when a cookie changes).
    fn look_for_cookie_changes(&mut self) {
        if !shared::with(|host| host.wants_cookie_changes()).unwrap_or(false) {
            *self.extension_host.cookies_seen.borrow_mut() = None;
            return;
        }
        let view = self
            .windows
            .values()
            .filter(|win| !win.private)
            .find_map(|win| {
                win.strip
                    .active_id()
                    .and_then(|id| win.view(id))
                    .or_else(|| win.strip.tabs().iter().find_map(|tab| win.view(tab.id)))
            });
        let Some(view) = view else {
            return;
        };
        let seen = self.extension_host.cookies_seen.clone();
        view.read_cookies("", move |read| {
            let Ok(list) = read else {
                return;
            };
            let after: Vec<_> = list.iter().map(cookie_rec).collect();
            let before = seen.borrow_mut().replace(after.clone());
            if let Some(before) = before {
                let changes = cookie_changes(&before, &after, now_ms() / 1000.0);
                if !changes.is_empty() {
                    shared::with(|host| host.cookies_changed(&changes));
                }
            }
        });
    }

    /// `chrome.cookies`: reads or changes the ordinary profile's cookies
    /// through a tab's view of it, and answers the call.
    fn extension_cookies(&mut self, pending: &Pending, call: &cookies_api::Call) {
        use cookies_api::Call;
        let answer = |pending: &Pending, result: Result<serde_json::Value, String>| {
            shared::with(|host| host.done_value(pending, result));
        };
        // A view of the ordinary profile: a private window's cookies are not
        // the extension's.
        let view = self
            .windows
            .values()
            .filter(|win| !win.private)
            .find_map(|win| {
                win.strip
                    .active_id()
                    .and_then(|id| win.view(id))
                    .or_else(|| win.strip.tabs().iter().find_map(|tab| win.view(tab.id)))
            });
        let Some(view) = view else {
            return answer(
                pending,
                Err("There is no tab to read the cookies through.".into()),
            );
        };
        let extension = pending.to.extension.clone();
        let visible = {
            let extension = extension.clone();
            move |cookie: &cookies_api::Rec| {
                shared::with(|host| host.cookie_visible(&extension, cookie)).unwrap_or(false)
            }
        };
        let pending = pending.clone();
        match call.clone() {
            Call::Get { url, name } => view.read_cookies(&url, move |read| {
                let result = read.map(|list| {
                    let found: Vec<_> = list
                        .iter()
                        .map(cookie_rec)
                        .filter(|cookie| visible(cookie))
                        .collect();
                    cookies_api::pick(&name, &found)
                        .map_or(serde_json::Value::Null, cookies_api::Rec::to_json)
                });
                answer(&pending, result);
            }),
            Call::GetAll(filter) => {
                let uri = filter.url.clone().unwrap_or_default();
                view.read_cookies(&uri, move |read| {
                    let result = read.map(|list| {
                        serde_json::Value::Array(
                            list.iter()
                                .map(cookie_rec)
                                .filter(|cookie| filter.matches(cookie) && visible(cookie))
                                .map(|cookie| cookie.to_json())
                                .collect(),
                        )
                    });
                    answer(&pending, result);
                });
            }
            Call::Set(set) => {
                let Ok(address) = url::Url::parse(&set.url) else {
                    return answer(&pending, Err("Invalid url.".into()));
                };
                let host = address.host_str().unwrap_or_default().to_string();
                // Where the url's own page keeps its cookies when no path
                // is given: its directory.
                let path = set.path.clone().unwrap_or_else(|| {
                    let path = address.path();
                    match path.rfind('/') {
                        Some(0) | None => "/".to_string(),
                        Some(at) => path[..at].to_string(),
                    }
                });
                let imported = crate::migration::Cookie {
                    host: match &set.domain {
                        Some(domain) => format!(".{}", domain.trim_start_matches('.')),
                        None => host,
                    },
                    name: set.name.clone(),
                    value: set.value.clone(),
                    path,
                    expires_unix_s: set.expires.map(|seconds| seconds as i64),
                    secure: set.secure,
                    http_only: set.http_only,
                    same_site: match set.same_site {
                        "no_restriction" => crate::migration::SameSite::None,
                        "lax" => crate::migration::SameSite::Lax,
                        "strict" => crate::migration::SameSite::Strict,
                        _ => crate::migration::SameSite::Unspecified,
                    },
                };
                match view.add_cookies(&[imported]) {
                    Some((1, _)) => {}
                    _ => {
                        return answer(
                            &pending,
                            Err(format!(
                                "Failed to parse or set cookie named \"{}\".",
                                set.name
                            )),
                        )
                    }
                }
                // What is there now: nothing if the cookie was set already
                // expired (which deletes).
                let (url, name) = (set.url.clone(), set.name.clone());
                view.read_cookies(&url, move |read| {
                    let result = read.and_then(|list| {
                        let found: Vec<_> = list.iter().map(cookie_rec).collect();
                        match cookies_api::pick(&name, &found) {
                            Some(cookie) => Ok(cookie.to_json()),
                            // Refused by the engine (a domain of a public suffix,
                            // say), or already expired.
                            None => Err(format!("Failed to parse or set cookie named \"{name}\".")),
                        }
                    });
                    answer(&pending, result);
                });
            }
            Call::Remove { url, name } => {
                // The cookies of the name are read, and each is deleted
                // through this view: the engine reads at once (an engine
                // that did not could not delete here).
                let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
                let hold = slot.clone();
                view.read_cookies(&url, move |read| *hold.borrow_mut() = Some(read));
                let Some(read) = slot.borrow_mut().take() else {
                    return answer(&pending, Err("The cookies could not be read now.".into()));
                };
                let result = read.map(|list| {
                    let found: Vec<_> = list
                        .iter()
                        .filter(|cookie| cookie.name == name)
                        .filter(|cookie| visible(&cookie_rec(cookie)))
                        .collect();
                    for cookie in &found {
                        let mut gone = crate::webview::host::Cookie::build((
                            cookie.name.clone(),
                            cookie.value.clone(),
                        ))
                        .path(cookie.path.clone())
                        .secure(cookie.secure)
                        .build();
                        gone.set_domain(cookie.domain.clone());
                        view.delete_cookie(&gone);
                    }
                    if found.is_empty() {
                        serde_json::Value::Null
                    } else {
                        serde_json::json!({
                            "url": url,
                            "name": name,
                            "storeId": cookies_api::STORE_ID,
                        })
                    }
                });
                answer(&pending, result);
            }
        }
    }
}

/// The user answered (or dismissed: not allowed) the permission notice
/// `number`.
pub fn permission_answer(number: u64, allowed: bool) {
    let Some(pending) = ASKED.with(|asked| asked.borrow_mut().remove(&number)) else {
        return;
    };
    if let Some(out) = shared::with(|host| host.permission_decision(&pending, allowed)) {
        shared::for_browser(out);
    }
}

#[cfg(test)]
mod cookie_change_tests {
    use super::*;

    fn rec(name: &str, value: &str, expires: Option<f64>) -> cookies_api::Rec {
        cookies_api::Rec {
            name: name.into(),
            value: value.into(),
            domain: ".a.example".into(),
            path: "/".into(),
            secure: true,
            http_only: false,
            same_site: "lax",
            expires,
        }
    }

    #[test]
    fn a_look_tells_what_was_added_changed_and_removed() {
        let before = [
            rec("a", "1", None),
            rec("b", "1", Some(10.0)),
            rec("c", "1", None),
        ];
        let after = [
            rec("a", "2", None),
            rec("c", "1", None),
            rec("d", "1", None),
        ];
        let changes = cookie_changes(&before, &after, 100.0);
        let words: Vec<_> = changes
            .iter()
            .map(|(cookie, removed, cause)| {
                (
                    cookie.name.as_str(),
                    cookie.value.as_str(),
                    *removed,
                    *cause,
                )
            })
            .collect();
        assert_eq!(
            words,
            [
                ("a", "1", true, "overwrite"),
                ("a", "2", false, "explicit"),
                ("b", "1", true, "expired"),
                ("d", "1", false, "explicit"),
            ]
        );
        assert!(cookie_changes(&after, &after, 0.0).is_empty());
    }
}
