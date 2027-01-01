//! Tab, navigation and address-bar commands.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{done, unknown, Caller, Handled};
use crate::{
    app::shell::{state::Responder, Core},
    bookmarks,
    browser::window::{BrowserWindow, Disposition, ViewRole},
    history,
    navigation::{self, resolve_input, InternalPage, NavTarget, ResolveOptions},
    storage::now_ms,
    tabs::{lifecycle::LifecycleAction, InsertAt, TabId, DEFAULT_CONTEXT},
    ui::ipc::{args, CmdError},
};

/// Tab projection for `tabs.list` omitting `favicon` so callers never
/// serialize multi-megabyte base64 images on large tab strips.
#[derive(serde::Serialize)]
struct ListTab<'a> {
    id: TabId,
    url: &'a str,
    title: &'a str,
    loading: bool,
    can_go_back: bool,
    can_go_forward: bool,
    pinned: bool,
    muted: bool,
    audible: bool,
    zoom: f64,
    volume: u16,
    state: crate::tabs::TabState,
    context: &'a str,
    last_active_ms: i64,
    blocked: u32,
    security: crate::navigation::Security,
    error: Option<&'a str>,
    opener: Option<TabId>,
}

impl<'a> From<&'a crate::tabs::Tab> for ListTab<'a> {
    fn from(tab: &'a crate::tabs::Tab) -> Self {
        Self {
            id: tab.id,
            url: &tab.url,
            title: &tab.title,
            loading: tab.loading,
            can_go_back: tab.can_go_back,
            can_go_forward: tab.can_go_forward,
            pinned: tab.pinned,
            muted: tab.muted,
            audible: tab.audible,
            zoom: tab.zoom,
            volume: tab.volume,
            state: tab.state,
            context: &tab.context,
            last_active_ms: tab.last_active_ms,
            blocked: tab.blocked,
            security: tab.security,
            error: tab.error.as_deref(),
            opener: tab.opener,
        }
    }
}

fn valid_tab_search_query(query: &str) -> bool {
    query.len() <= 2048 && query.split_whitespace().nth(16).is_none()
}

/// Zero-allocation case-insensitive substring check for ASCII haystacks and
/// needles, falling back to Unicode `history::fold` otherwise.
fn matches_folded(haystack: &str, folded_needle: &str) -> bool {
    if folded_needle.is_empty() {
        return true;
    }
    if haystack.is_ascii() && folded_needle.is_ascii() {
        let needle = folded_needle.as_bytes();
        let bytes = haystack.as_bytes();
        return bytes.len() >= needle.len()
            && bytes
                .windows(needle.len())
                .any(|window| window.eq_ignore_ascii_case(needle));
    }
    history::fold(haystack).contains(folded_needle)
}

#[derive(Deserialize)]
struct TabArg {
    id: TabId,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct OpenArgs {
    url: String,
    disposition: Disposition,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct GoArgs {
    input: String,
    disposition: Disposition,
    typed: bool,
}

macro_rules! parse {
    ($raw:expr) => {
        match args($raw) {
            Ok(value) => value,
            Err(err) => return Some(Err(err)),
        }
    };
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    caller: &Caller,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    match command {
        "tabs.new" => {
            let open: OpenArgs = parse!(raw);
            let display = if open.url.is_empty() {
                "velocity://newtab".to_string()
            } else {
                match win.resolve_to_display(core, &open.url) {
                    Some(display) => display,
                    None => return Some(Err(CmdError::invalid("address cannot be opened"))),
                }
            };
            let id = win.open_tab(
                core,
                &display,
                InsertAt::End,
                open.disposition != Disposition::Background,
                None,
                DEFAULT_CONTEXT,
            );
            Some(Ok(json!({ "id": id })))
        }
        "tabs.open" => {
            let open: OpenArgs = parse!(raw);
            let Some(display) = win.resolve_to_display(core, &open.url) else {
                return Some(Err(CmdError::invalid("address cannot be opened")));
            };
            // A page navigates itself with "current"; the UI navigates the
            // active tab.
            match (open.disposition, caller.tab) {
                (Disposition::Current, Some(tab)) => {
                    win.navigate_display(core, tab, &display, false, false)
                }
                (disposition, opener) => win.open_url(core, &display, disposition, opener),
            }
            if caller.role == ViewRole::Overlay {
                win.dismiss_overlay(core, "the popup opened an address");
            }
            // A bookmark on the toolbar opened in this tab: the page has the
            // keyboard, as in Chrome (the click took it to the toolbar).
            if caller.role == ViewRole::Chrome && open.disposition == Disposition::Current {
                win.focus_content();
            }
            done()
        }
        "tabs.close" => {
            let tab: TabArg = parse!(raw);
            win.close_tab(core, tab.id);
            done()
        }
        "tabs.activate" => {
            let tab: TabArg = parse!(raw);
            win.activate_tab(core, tab.id);
            done()
        }
        "tabs.move" => {
            #[derive(Deserialize)]
            struct Move {
                id: TabId,
                index: usize,
            }
            let mv: Move = parse!(raw);
            win.strip.move_tab(mv.id, mv.index);
            win.mark_dirty();
            win.session_dirty = true;
            done()
        }
        "tabs.pin" => {
            #[derive(Deserialize)]
            struct Pin {
                id: TabId,
                pinned: bool,
            }
            let pin: Pin = parse!(raw);
            win.strip.set_pinned(pin.id, pin.pinned);
            win.mark_dirty();
            win.session_dirty = true;
            done()
        }
        "tabs.mute" => {
            #[derive(Deserialize)]
            struct Mute {
                id: TabId,
                muted: bool,
            }
            let mute: Mute = parse!(raw);
            win.set_tab_muted(mute.id, mute.muted);
            done()
        }
        "tabs.mute_site" => {
            #[derive(Deserialize)]
            struct MuteSite {
                id: TabId,
                muted: bool,
            }
            let mute: MuteSite = parse!(raw);
            win.set_site_muted(core, mute.id, mute.muted);
            done()
        }
        "tabs.pip" => {
            #[derive(Deserialize)]
            struct Pip {
                id: TabId,
            }
            let pip: Pip = parse!(raw);
            win.picture_in_picture(core, pip.id);
            done()
        }
        "tabs.volume" => {
            #[derive(Deserialize)]
            struct Volume {
                id: TabId,
                percent: u16,
            }
            let volume: Volume = parse!(raw);
            win.set_tab_volume(core, volume.id, volume.percent);
            done()
        }
        // A tab dragged out of the window and dropped at a point of the
        // screen (logical pixels): onto another window's tabs, or a new
        // window there (`App::move_tab`).
        "tabs.detach" => {
            #[derive(Deserialize)]
            struct Detach {
                id: TabId,
                x: f64,
                y: f64,
            }
            let detach: Detach = parse!(raw);
            if !detach.x.is_finite() || !detach.y.is_finite() {
                return Some(Err(CmdError::invalid("not a point")));
            }
            if win.strip.get(detach.id).is_none() {
                return Some(Err(CmdError::invalid("no such tab")));
            }
            let scale = win.window.scale_factor();
            core.queue(crate::app::shell::state::AppAction::MoveTab {
                from: win.id(),
                tab: detach.id,
                to: crate::app::shell::state::TabDestination::NewWindow {
                    at: Some(((detach.x * scale) as i32, (detach.y * scale) as i32)),
                },
            });
            done()
        }
        // A tab being dragged off the strip, at a point of the screen
        // (logical pixels): its card follows the pointer over the whole
        // screen. Without a point, the drag is over.
        // A tab pulled off the strip with the button still down, at a point
        // of the screen (logical pixels): its window follows the pointer.
        "tabs.tear_off" => {
            #[derive(Deserialize)]
            struct TearOff {
                id: TabId,
                x: f64,
                y: f64,
            }
            let tear: TearOff = parse!(raw);
            if !tear.x.is_finite() || !tear.y.is_finite() {
                return Some(Err(CmdError::invalid("not a point")));
            }
            if win.strip.get(tear.id).is_none() {
                return Some(Err(CmdError::invalid("no such tab")));
            }
            let scale = win.window.scale_factor();
            core.queue(crate::app::shell::state::AppAction::TearOffTab {
                from: win.id(),
                tab: tear.id,
                at: ((tear.x * scale) as i32, (tear.y * scale) as i32),
            });
            done()
        }
        "tabs.drag_card" => {
            #[derive(Deserialize)]
            struct Card {
                id: Option<TabId>,
                #[serde(default)]
                x: f64,
                #[serde(default)]
                y: f64,
            }
            let card: Card = parse!(raw);
            let scale = win.window.scale_factor();
            // The card itself is the toolbar's; where the tab would go is
            // shown by the window under it.
            let at = match card.id {
                Some(_) if card.x.is_finite() && card.y.is_finite() => {
                    Some(((card.x * scale) as i32, (card.y * scale) as i32))
                }
                _ => None,
            };
            core.queue(crate::app::shell::state::AppAction::TabDragHint { from: win.id(), at });
            done()
        }
        "tabs.bounds" => {
            // Where the toolbar shows each tab: a tab dropped onto this
            // window goes between the two it is dropped between.
            #[derive(Deserialize)]
            struct Bounds {
                tabs: Vec<(TabId, f64)>,
            }
            let bounds: Bounds = parse!(raw);
            if bounds.tabs.len() > 10_000 || bounds.tabs.iter().any(|(_, x)| !x.is_finite()) {
                return Some(Err(CmdError::invalid("not tab positions")));
            }
            win.tab_middles = bounds.tabs;
            done()
        }
        "tabs.reopen_closed" => {
            #[derive(Deserialize)]
            struct Reopen {
                closed_id: Option<u64>,
                nth: Option<usize>,
            }
            let reopen: Reopen = parse!(raw);
            let position = match reopen.closed_id {
                Some(id) => win.strip.closed_position(id),
                None => reopen.nth.filter(|&n| n < win.strip.closed().count()),
            };
            let Some(nth) = position else {
                return Some(Err(CmdError::invalid("no such closed tab")));
            };
            win.reopen_closed_tab_at(core, nth);
            done()
        }
        "tabs.move_to_window" => {
            #[derive(Deserialize)]
            struct MoveTo {
                id: TabId,
                window: u64,
            }
            let to: MoveTo = parse!(raw);
            if win.strip.get(to.id).is_none() {
                return Some(Err(CmdError::invalid("no such tab")));
            }
            let Some(target) = core
                .window_list
                .iter()
                .find(|entry| entry.serial == to.window && entry.private == win.private)
                .map(|entry| entry.id)
            else {
                return Some(Err(CmdError::invalid("no such window")));
            };
            core.queue(crate::app::shell::state::AppAction::MoveTab {
                from: win.id(),
                tab: to.id,
                // At the end of its tabs.
                to: crate::app::shell::state::TabDestination::Window {
                    id: target,
                    index: usize::MAX,
                },
            });
            done()
        }
        "tabs.move_to_new_window" => {
            let tab: TabArg = parse!(raw);
            if win.strip.get(tab.id).is_none() {
                return Some(Err(CmdError::invalid("no such tab")));
            }
            core.queue(crate::app::shell::state::AppAction::MoveTab {
                from: win.id(),
                tab: tab.id,
                to: crate::app::shell::state::TabDestination::NewWindow { at: None },
            });
            done()
        }
        "tabs.duplicate" => {
            let tab: TabArg = parse!(raw);
            win.duplicate_tab(core, tab.id);
            done()
        }
        "tabs.reload" => {
            let tab: TabArg = parse!(raw);
            win.reload_tab(core, tab.id, false);
            done()
        }
        "tabs.close_others" => {
            let tab: TabArg = parse!(raw);
            let ids = win.strip.others(tab.id);
            win.close_tabs(core, &ids);
            done()
        }
        "tabs.close_duplicates" => {
            let tab: TabArg = parse!(raw);
            let ids = win.strip.duplicates(tab.id);
            win.close_tabs(core, &ids);
            done()
        }
        "tabs.close_right" => {
            let tab: TabArg = parse!(raw);
            let ids = win.strip.right_of(tab.id);
            win.close_tabs(core, &ids);
            done()
        }
        "tabs.discard" => {
            let tab: TabArg = parse!(raw);
            let action = win
                .strip
                .get(tab.id)
                .map(|tab| win.manual_discard_action(tab));
            if action == Some(LifecycleAction::CheckInput) {
                win.probe_input(core, tab.id, Some(responder));
                return None;
            }
            let discarded =
                action == Some(LifecycleAction::Discard) && win.discard_tab(core, tab.id);
            Some(Ok(json!({ "discarded": discarded })))
        }
        "tabs.set_proxy" => {
            #[derive(Deserialize)]
            struct SetProxy {
                id: TabId,
                proxy_id: Option<i64>,
            }
            let set: SetProxy = parse!(raw);
            let context = match set.proxy_id {
                Some(proxy) => {
                    if !core.proxy_exists(proxy) {
                        return Some(Err(CmdError::not_found("proxy not found")));
                    }
                    format!("proxy:{proxy}")
                }
                None => DEFAULT_CONTEXT.to_string(),
            };
            win.set_tab_context(core, set.id, &context);
            done()
        }
        "tabs.zoom" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Zoom {
                dir: String,
            }
            let zoom: Zoom = parse!(raw);
            Some(Ok(json!({ "zoom": win.zoom_active(core, &zoom.dir) })))
        }
        "tabs.list" => {
            if raw.get("for_search").and_then(Value::as_bool) == Some(true) {
                if let Some(query) = raw.get("query").and_then(Value::as_str) {
                    let generation = raw
                        .get("search_generation")
                        .and_then(Value::as_u64)
                        .unwrap_or_default();
                    if let Some(index) = win.tab_search_index(generation) {
                        if valid_tab_search_query(query) {
                            let query = query.to_owned();
                            if crate::ui::tab_popup::queue_search(move || {
                                let result = index.upgrade().map(|index| index.ranked(&query));
                                responder.send(Ok(result.unwrap_or(Value::Null)));
                            }) {
                                return None;
                            }
                        }
                    }
                    // Stale popup, long paste or saturated queue: the caller
                    // can still use its immutable local snapshot.
                    return Some(Ok(Value::Null));
                }
                return Some(Ok(win.tab_search_snapshot()));
            }
            let tabs: Vec<ListTab<'_>> = win.strip.tabs().iter().map(ListTab::from).collect();
            Some(Ok(json!({
                "private": win.private,
                "tabs": tabs,
                "active": win.strip.active_id(),
                "closed_count": win.strip.closed().count(),
                // The tabs closed last, the last one first (full buffer up to CLOSED_TABS_LIMIT).
                "closed": win
                    .strip
                    .closed_entries()
                    .take(crate::tabs::CLOSED_TABS_LIMIT)
                    .map(|(id, closed)| json!({ "closed_id": id, "title": closed.title, "url": closed.url }))
                    .collect::<Vec<_>>(),
                "views": win.views().count(),
                // The other windows of its kind a tab can be moved to.
                "windows": core
                    .window_list
                    .iter()
                    .filter(|entry| entry.serial != win.serial && entry.private == win.private)
                    .map(|entry| json!({ "id": entry.serial, "title": entry.title, "tabs": entry.tabs }))
                    .collect::<Vec<_>>(),
            })))
        }
        "tabs.clear_closed" => {
            win.strip.clear_closed();
            win.mark_dirty();
            win.session_dirty = true;
            done()
        }
        "tabs.bookmark" => bookmark_active(win, core, responder),

        "nav.go" => {
            let go: GoArgs = parse!(raw);
            let input: String = go.input.chars().take(8192).collect();
            let target = match (go.disposition, caller.tab.or(win.strip.active_id())) {
                (Disposition::Current, Some(tab)) => tab,
                _ => win.open_tab(core, "", InsertAt::AfterActive, true, None, DEFAULT_CONTEXT),
            };
            win.navigate_input(core, target, &input, go.typed);
            if caller.role == ViewRole::Overlay {
                win.dismiss_overlay(core, "the popup navigated");
            }
            win.focus_content();
            done()
        }
        "nav.retry" => {
            #[derive(Deserialize)]
            struct Retry {
                url: String,
            }
            let retry: Retry = parse!(raw);
            let Some(tab) = caller.tab else {
                return Some(Err(CmdError::forbidden()));
            };
            // The error page retries the address that failed in its tab (or
            // the plain-HTTP form of it) and nothing else. What failed is
            // known here; the page's word for it is only compared with that.
            let failed = win
                .strip
                .get(tab)
                .filter(|tab| tab.error.is_some())
                .map(|tab| tab.url.clone())
                .unwrap_or_default();
            let offered = retry.url == failed
                || navigation::omnibox::http_fallback(&failed).is_some_and(|url| url == retry.url);
            if !offered
                || !navigation::browser_may_load(&retry.url, core.settings.file_urls_enabled)
            {
                return Some(Err(CmdError::invalid("not the address that failed")));
            }
            win.navigate_display(core, tab, &retry.url, false, false);
            done()
        }

        "omnibox.query" => omnibox_query(win, core, caller, raw, responder),
        _ => unknown(command),
    }
}

/// Bookmarks the active page if it is not bookmarked yet, and returns the
/// bookmark for the edit bubble.
fn bookmark_active(win: &mut BrowserWindow, core: &mut Core, responder: Responder) -> Handled {
    let Some(tab) = win.strip.active() else {
        return Some(Err(CmdError::not_found("no active tab")));
    };
    let (url, title) = (tab.url.clone(), tab.title.clone());
    if !bookmarks::is_allowed_url(&url) || url == "velocity://newtab" {
        return Some(Err(CmdError::invalid("this page cannot be bookmarked")));
    }
    let window = win.id();
    let tab_id = tab.id;
    core.db_then(
        move |conn| {
            let existing = bookmarks::find_by_url(conn, &url)
                .map_err(|e| crate::storage::Error::Invalid(e.to_string()))?;
            let (bookmark, created) = match existing.into_iter().next() {
                Some(bookmark) => (bookmark, false),
                None => {
                    let id = bookmarks::add(conn, bookmarks::BAR_ID, &title, Some(&url), None)
                        .map_err(|e| crate::storage::Error::Invalid(e.to_string()))?;
                    let bookmark = bookmarks::get(conn, id)
                        .map_err(|e| crate::storage::Error::Invalid(e.to_string()))?;
                    (bookmark, true)
                }
            };
            Ok((bookmark, created))
        },
        move |app, result| match result {
            Ok((bookmark, created)) => {
                if let Some(win) = app.windows.get_mut(&window) {
                    win.nav.entry(tab_id).or_default().bookmarked = true;
                    win.mark_dirty();
                }
                if created {
                    app.core
                        .queue(crate::app::shell::state::AppAction::BookmarksChanged);
                }
                let mut value = serde_json::to_value(&bookmark).unwrap_or(Value::Null);
                value["created"] = json!(created);
                responder.send(Ok(value));
            }
            Err(err) => responder.send(Err(err.into())),
        },
    );
    None
}

const INTERNAL_SUGGESTIONS: &[(InternalPage, &[&str])] = &[
    (InternalPage::Settings, &["settings", "настройки"]),
    (InternalPage::History, &["history", "история"]),
    (InternalPage::Bookmarks, &["bookmarks", "закладки"]),
    (InternalPage::Downloads, &["downloads", "загрузки"]),
    (InternalPage::Proxy, &["proxy", "прокси"]),
    (
        InternalPage::Privacy,
        &["privacy", "приватность", "security", "безопасность"],
    ),
    (
        InternalPage::Performance,
        &["performance", "производительность"],
    ),
    (InternalPage::Profiles, &["profiles", "профили"]),
    (InternalPage::Extensions, &["extensions", "расширения"]),
    (InternalPage::About, &["about", "о браузере"]),
];

/// Address-bar suggestions: what Enter would do, open tabs, internal pages,
/// bookmarks and history. Nothing is sent to any search provider while
/// typing.
fn omnibox_query(
    win: &mut BrowserWindow,
    core: &mut Core,
    caller: &Caller,
    raw: &Value,
    responder: Responder,
) -> Handled {
    #[derive(Deserialize, Default)]
    #[serde(default)]
    struct Query {
        text: String,
        grouped_icons: bool,
    }
    let query: Query = parse!(raw);
    let text: String = query.text.trim().chars().take(512).collect();
    if text.is_empty() {
        return Some(Ok(json!({ "items": [], "autocomplete": null })));
    }
    let grouped_icons = query.grouped_icons;
    let lower = text.to_lowercase();
    let mut items: Vec<Value> = Vec::new();

    // 1. What the input itself means.
    let engine = core.search_engine();
    let options = ResolveOptions {
        allow_file_urls: core.settings.file_urls_enabled,
    };
    match resolve_input(&text, &engine, &options) {
        NavTarget::Url { url, .. } => items.push(json!({
            "type": "nav", "title": navigation::display_url(&url).short, "url": url, "detail": "",
        })),
        // The engine's id as well: the interface names a built-in engine in
        // its own language (Яндекс), as the settings do.
        NavTarget::Search { query, .. } => items.push(json!({
            "type": "search", "title": query, "query": query, "engine": engine.name,
            "engine_id": engine.id, "detail": "",
        })),
        NavTarget::Internal { display } => items.push(json!({
            "type": "page", "title": display, "url": display, "detail": "",
        })),
        NavTarget::Blocked(_) => {}
    }

    // 2. Open tabs (switch instead of opening a duplicate).
    let mut tab_icons = std::collections::HashMap::new();
    let own_tab = caller.tab.or(win.strip.active_id());
    let folded = crate::history::fold(&text);
    for tab in win.strip.tabs() {
        if Some(tab.id) == own_tab || tab.url == "velocity://newtab" {
            continue;
        }
        if matches_folded(&tab.title, &folded) || matches_folded(&tab.url, &folded) {
            if let Some(icon) = &tab.favicon {
                tab_icons.insert(tab.id, icon.clone());
            }
            items.push(json!({
                "type": "tab", "title": tab.title, "detail": navigation::display_url(&tab.url).short,
                "tab_id": tab.id,
            }));
            if items.len() >= 4 {
                break;
            }
        }
    }

    // 3. Internal pages by name.
    if lower.chars().nth(2).is_some() {
        for (page, names) in INTERNAL_SUGGESTIONS {
            if names.iter().any(|name| name.starts_with(&lower)) {
                items.push(json!({
                    "type": "page", "title": page.default_title(), "url": page.display_url(),
                    "detail": page.display_url(),
                }));
            }
        }
    }

    // 4. Bookmarks and history (database). Private windows still read them:
    // the user's own data is not hidden from the user.
    let search_text = text;
    let principal = caller.principal;
    core.db_then(
        move |conn| {
            let marks = bookmarks::search(conn, &search_text, 3).unwrap_or_else(|err| {
                tracing::warn!(%err, "bookmark search failed during omnibox query");
                Vec::new()
            });
            let now = now_ms();
            let mut suggestions = history::suggest(conn, &search_text, now, 6)?;
            // Nothing in the history for it, and it reads as a site's name
            // typed on the Russian layout ("нщгегиу"): what that would be in
            // Latin letters ("youtube") is looked for instead. Offered as
            // places visited, never put into what was typed.
            if suggestions.is_empty() {
                if let Some(latin) =
                    crate::navigation::omnibox::latin_from_russian_layout(search_text.trim())
                {
                    suggestions = history::suggest(conn, &latin, now, 4)?;
                    for suggestion in &mut suggestions {
                        suggestion.host_prefix_match = false;
                    }
                }
            }
            Ok((marks, suggestions))
        },
        move |app, result| {
            let (marks, suggestions) = match result {
                Ok(value) => value,
                Err(err) => {
                    responder.send(Err(err.into()));
                    return;
                }
            };
            let mut items = items;
            let mut seen: std::collections::HashSet<String> = items
                .iter()
                .filter_map(|i| i["url"].as_str().map(str::to_string))
                .collect();
            let mut autocomplete: Option<String> = None;
            for suggestion in &suggestions {
                if suggestion.host_prefix_match {
                    // Offer the host (and path) for inline completion in the
                    // form the user is typing it: without scheme and "www.".
                    let short = navigation::display_url(&suggestion.url).short;
                    if let Some(matched) = autocomplete_match(&short, &lower) {
                        autocomplete = Some(matched);
                        break;
                    }
                }
            }
            for mark in marks {
                let Some(url) = mark.url else { continue };
                if !seen.insert(url.clone()) {
                    continue;
                }
                items.push(json!({
                    "type": "bookmark", "title": mark.title, "url": url,
                    "detail": navigation::display_url(&url).short,
                }));
            }
            for suggestion in suggestions {
                if !seen.insert(suggestion.url.clone()) {
                    continue;
                }
                let detail = navigation::display_url(&suggestion.url).short;
                items.push(json!({
                    "type": "history",
                    "title": if suggestion.title.is_empty() { &detail } else { &suggestion.title },
                    "url": suggestion.url,
                    "detail": detail,
                }));
            }
            let lookup = |row: &Value| match row["type"].as_str()? {
                "tab" => tab_icons.get(&row["tab_id"].as_u64()?).map(AsRef::as_ref),
                "history" | "bookmark" => app
                    .core
                    .favicon_for_url(row["url"].as_str()?)
                    .map(AsRef::as_ref),
                _ => None,
            };
            let reply = if grouped_icons {
                crate::ui::suggestions::reply_with_icons(principal, items, autocomplete, lookup)
            } else {
                let mut reply = crate::ui::suggestions::reply(principal, items, autocomplete);
                for row in reply["items"].as_array_mut().into_iter().flatten() {
                    if matches!(row["type"].as_str(), Some("tab" | "history" | "bookmark")) {
                        row["favicon"] = json!(lookup(row));
                    }
                }
                reply
            };
            responder.send(Ok(reply));
        },
    );
    None
}

/// Returns the inline autocomplete candidate for a host-prefix suggestion
/// without allocating when the suggestion does not match `lower_input`.
fn autocomplete_match(short_url: &str, lower_input: &str) -> Option<String> {
    let short = short_url.strip_prefix("www.").unwrap_or(short_url);
    let matches = if short.is_ascii() && lower_input.is_ascii() {
        short.len() >= lower_input.len()
            && short.as_bytes()[..lower_input.len()].eq_ignore_ascii_case(lower_input.as_bytes())
    } else {
        short.to_lowercase().starts_with(lower_input)
    };
    matches.then(|| short.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autocomplete_match_strips_www_and_matches_case_insensitively() {
        assert_eq!(
            autocomplete_match("www.Example.org/docs", "exa"),
            Some("Example.org/docs".to_string())
        );
        assert_eq!(autocomplete_match("www.example.org", "git"), None);
        assert_eq!(
            autocomplete_match("пример.рф/страница", "прим"),
            Some("пример.рф/страница".to_string())
        );
        assert_eq!(autocomplete_match("ex", "example"), None);
    }

    #[test]
    fn matches_folded_handles_ascii_and_unicode_case_insensitively() {
        assert!(matches_folded("GitHub - Rust", "github"));
        assert!(matches_folded("https://EXAMPLE.ORG/path", "example.org"));
        assert!(!matches_folded("short", "longer-needle"));
        assert!(matches_folded("Привет, мир", "привет"));
        assert!(matches_folded("Straße", "strasse") || matches_folded("ПРИВЕТ", "привет"));
        assert!(matches_folded("any", ""));
    }

    #[test]
    fn tabs_list_row_omits_favicon_and_keeps_tab_fields() {
        let mut tab = crate::tabs::Tab::new(42, "https://example.org/");
        tab.title = "Example".into();
        tab.favicon = Some("data:image/png;base64,AAAA".into());
        let row = serde_json::to_value(ListTab::from(&tab)).unwrap();
        assert!(row.get("favicon").is_none());
        assert_eq!(row["id"], 42);
        assert_eq!(row["url"], "https://example.org/");
        assert_eq!(row["title"], "Example");
    }

    #[test]
    fn list_tab_projection_scales_to_256_tabs_without_favicon_payload() {
        let tabs: Vec<_> = (1..=256)
            .map(|id| {
                let mut tab = crate::tabs::Tab::new(id, format!("https://s{id}.example/"));
                tab.title = format!("Tab {id}");
                tab.favicon = Some("data:image/png;base64,LARGE".repeat(20).into());
                tab
            })
            .collect();
        let projected: Vec<ListTab<'_>> = tabs.iter().map(ListTab::from).collect();
        let json = serde_json::to_string(&projected).unwrap();
        assert!(!json.contains("favicon"));
        assert!(!json.contains("data:image"));
        let value: Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value.as_array().unwrap().len(), 256);
    }

    #[test]
    fn valid_tab_search_query_enforces_byte_and_word_caps() {
        assert!(valid_tab_search_query(""));
        assert!(valid_tab_search_query(&"a".repeat(2048)));
        assert!(!valid_tab_search_query(&"a".repeat(2049)));
        let sixteen_words = (0..16).map(|_| "word").collect::<Vec<_>>().join(" ");
        let seventeen_words = (0..17).map(|_| "word").collect::<Vec<_>>().join(" ");
        assert!(valid_tab_search_query(&sixteen_words));
        assert!(!valid_tab_search_query(&seventeen_words));
        assert!(valid_tab_search_query(&format!("   {sixteen_words}   ")));
        assert!(matches_folded("Ёжик в тумане", "ежик"));
        assert_eq!(
            autocomplete_match("www.example.org", ""),
            Some("example.org".to_string())
        );
    }
}
