//! Commands from the browser UI itself: toolbar, window frame, popups.

use crate::{app::shell::services::PermissionReply, privacy::permissions::Change};
use serde::Deserialize;
use serde_json::{json, Value};

use super::{done, unknown, Caller, Handled};
use crate::{
    app::shell::{state::AppAction, Core},
    browser::{
        layout::{PopupAlign, Rect},
        shortcuts::{self, KeyStroke},
        window::{BrowserWindow, ViewRole},
        Command,
    },
    ui::ipc::{args, CmdError},
};

/// Popup kinds the toolbar may request.
const POPUP_KINDS: &[&str] = &[
    "omnibox",
    "omnibox_menu",
    "main_menu",
    "tab_menu",
    "tab_search",
    "tab_card",
    "bookmark_folder",
    "bookmark_menu",
    "bookmark",
    "proxy",
    "shield",
    "downloads",
    "profile",
    "zoom",
    "site_info",
    "extensions_menu",
    "extension_menu",
];

fn truncate_chars(text: &str, max_chars: usize) -> &str {
    let end = text
        .char_indices()
        .nth(max_chars)
        .map_or(text.len(), |(idx, _)| idx);
    &text[..end]
}

fn is_valid_chrome_height(height: f64) -> bool {
    height.is_finite() && height >= 0.0
}

#[derive(Deserialize)]
struct KeyArgs {
    vk: u32,
    #[serde(default)]
    ctrl: bool,
    #[serde(default)]
    shift: bool,
    #[serde(default)]
    alt: bool,
}

#[derive(Deserialize)]
struct OverlayOpenArgs {
    kind: String,
    anchor: Rect,
    #[serde(default)]
    align: PopupAlign,
    #[serde(default)]
    data: Value,
}

#[derive(Deserialize)]
struct OverlayResizeArgs {
    width: f64,
    height: f64,
    #[serde(default)]
    generation: u64,
}

#[derive(Deserialize)]
struct InfobarArgs {
    id: u64,
    action: String,
    #[serde(default)]
    checked: bool,
    /// What was typed into the bar's fields, by their ids.
    #[serde(default)]
    values: std::collections::HashMap<String, String>,
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    caller: &Caller,
    command: &str,
    raw: &Value,
) -> Handled {
    match command {
        // ---- toolbar -----------------------------------------------------
        "chrome.ready" => {
            core.metrics.mark("chrome_ready");
            win.forget_toolbar_state();
            let mut snapshot = win.next_snapshot(core);
            // The icons of the extensions on the toolbar travel apart from
            // the state, which is sent often.
            if !win.private {
                snapshot["extension_icons"] =
                    crate::extensions::toolbar::icons(&core.extensions_installed);
            }
            Some(Ok(snapshot))
        }
        "chrome.layout" => {
            #[derive(Deserialize)]
            struct Layout {
                height: f64,
                /// Number of the state snapshot this height was measured for.
                #[serde(default)]
                rev: u64,
                /// Whether the engine considers the toolbar document visible.
                #[serde(default = "yes")]
                visible: bool,
                /// The theme the document shows: "dark" or "light".
                #[serde(default)]
                theme: String,
                /// The language the document is in: "en" or "ru".
                #[serde(default)]
                lang: String,
                /// How many bookmarks the bookmarks bar shows.
                #[serde(default)]
                bookmarks: u32,
            }
            fn yes() -> bool {
                true
            }
            let layout: Layout = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            if is_valid_chrome_height(layout.height) {
                tracing::debug!(
                    height = layout.height,
                    rev = layout.rev,
                    visible = layout.visible,
                    "toolbar layout reported"
                );
                // Unlike chrome_ready (request for the first snapshot),
                // this follows layout of a numbered snapshot in a visible
                // toolbar document. It does not measure compositor paint.
                if layout.visible
                    && layout.height > 0.0
                    && layout.rev > 0
                    && layout.rev <= win.chrome_rev()
                {
                    core.metrics.mark("chrome_visible_layout");
                }
                win.set_chrome_layout(layout.height, layout.rev);
            }
            win.set_chrome_theme(&layout.theme);
            win.set_chrome_language(&layout.lang);
            win.set_chrome_bookmarks(layout.bookmarks);
            done()
        }
        "chrome.key" | "overlay.key" => {
            let key: KeyArgs = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            if let Some(command) = KeyStroke::from_vk(key.vk, key.ctrl, key.shift, key.alt)
                .and_then(shortcuts::resolve)
            {
                win.run_command(core, command);
            }
            done()
        }

        // ---- window frame ------------------------------------------------
        "window.minimize" => {
            win.window.set_minimized(true);
            done()
        }
        "window.maximize" => {
            let maximized = win.window.is_maximized();
            win.window.set_maximized(!maximized);
            win.mark_dirty();
            done()
        }
        "window.close" => {
            core.queue(AppAction::CloseWindow(win.id()));
            done()
        }
        "window.drag" => {
            // Only while the primary button is still down: if the user already
            // released it before this IPC arrived, Windows would keep moving
            // the window until the next click.
            if crate::app::shell::pointer_state().is_none_or(|(down, _)| down) {
                let _ = win.window.drag_window();
            }
            done()
        }
        "window.resize" => {
            #[derive(Deserialize)]
            struct Resize {
                edge: String,
            }
            let resize: Resize = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            use tao::window::ResizeDirection as D;
            let direction = match resize.edge.as_str() {
                "n" => D::North,
                "nw" => D::NorthWest,
                "ne" => D::NorthEast,
                _ => return Some(Err(CmdError::invalid("unknown edge"))),
            };
            if crate::app::shell::pointer_state().is_none_or(|(down, _)| down) {
                let _ = win.window.drag_resize_window(direction);
            }
            done()
        }

        // ---- popups ------------------------------------------------------
        "overlay.open" => {
            let open: OverlayOpenArgs = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            if !POPUP_KINDS.contains(&open.kind.as_str()) {
                return Some(Err(CmdError::invalid("unknown popup")));
            }
            win.open_overlay(
                core,
                &open.kind,
                open.anchor,
                open.align,
                popup_data(win, core, &open.kind, open.data),
                None,
            );
            done()
        }
        "overlay.ready" => {
            win.overlay_ready();
            done()
        }
        "overlay.resize" => {
            // Only the popup document reports its own size.
            if caller.role != ViewRole::Overlay {
                return Some(Err(CmdError::forbidden()));
            }
            let size: OverlayResizeArgs = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            win.overlay_resized(size.width, size.height, size.generation);
            done()
        }
        "overlay.close" => {
            #[derive(Deserialize)]
            struct Close {
                #[serde(default)]
                reason: String,
                /// Closes the popup only if it is of this kind: the toolbar
                /// takes away a tab's card, never a menu opened meanwhile.
                #[serde(default)]
                kind: Option<String>,
            }
            let close = args::<Close>(raw).ok();
            if let Some(kind) = close.as_ref().and_then(|close| close.kind.as_deref()) {
                if win.overlay_kind() != Some(kind) {
                    return done();
                }
            }
            // Why the popup closed itself is for the log only.
            let why = match close.map(|close| close.reason).ok_or(()) {
                Ok(reason) if reason == "blur" => "the popup lost the focus",
                Ok(reason) if reason == "escape" => "Escape in the popup",
                _ => "the popup closed itself",
            };
            win.dismiss_overlay(core, why);
            done()
        }

        // ---- appearance --------------------------------------------------
        // The theme switch of the main menu. It can set this one setting and
        // nothing else: the popup has no general access to the settings.
        "ui.set_theme" => {
            #[derive(Deserialize)]
            struct SetTheme {
                theme: crate::settings::Theme,
            }
            let set: SetTheme = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            Some(
                super::set_setting(win, core, "theme", json!(set.theme))
                    .map(|_| json!({ "theme": core.settings.theme })),
            )
        }

        // ---- commands ----------------------------------------------------
        "command.run" => {
            #[derive(Deserialize)]
            struct Run {
                name: String,
            }
            let run: Run = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            match Command::from_name(&run.name) {
                Some(command) => {
                    if caller.role == ViewRole::Overlay {
                        win.dismiss_overlay(core, "the popup ran a command");
                    }
                    win.run_command(core, command);
                    done()
                }
                None => Some(Err(CmdError::invalid("unknown command"))),
            }
        }

        // ---- find in page ------------------------------------------------
        "find.start" | "find.next" | "find.prev" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Find {
                text: String,
            }
            let find: Find = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            let text = truncate_chars(&find.text, 512);
            win.find_in_page(text, command == "find.prev");
            done()
        }
        "find.clear_recent" => {
            win.clear_recent_find();
            done()
        }
        "find.stop" => {
            win.close_find();
            done()
        }

        // ---- info bars ---------------------------------------------------
        "infobar.action" => {
            let action: InfobarArgs = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            infobar_action(
                win,
                core,
                action.id,
                &action.action,
                action.checked,
                &action.values,
            );
            done()
        }

        // ---- page context menu -------------------------------------------
        "contextmenu.select" => {
            #[derive(Deserialize)]
            struct Select {
                request_id: u64,
                /// An engine command...
                #[serde(default)]
                id: Option<i32>,
                /// ...or one of the browser's own entries, by its index.
                #[serde(default)]
                custom: Option<usize>,
            }
            let select: Select = match args(raw) {
                Ok(v) => v,
                Err(err) => return Some(Err(err)),
            };
            // Only the request the open popup was created for can be answered.
            if select.id.is_some() != select.custom.is_some()
                && win.overlay_request() == Some(select.request_id)
            {
                win.answer_page_menu(core, select.id, select.custom);
            }
            done()
        }
        _ => unknown(command),
    }
}

// Hover cards need a site name, never a full URL, a blob token or an
// inline document. Apply the same Unicode host policy as the address bar.
fn tab_card(tab: &crate::tabs::Tab, active: bool) -> Value {
    let site = if tab.url.starts_with("https://") || tab.url.starts_with("http://") {
        crate::navigation::display_site(&tab.url)
    } else {
        String::new()
    };
    let title = if tab.title == tab.url {
        ""
    } else {
        truncate_chars(&tab.title, 256)
    };
    json!({
        "id": tab.id,
        "title": title,
        "site": site,
        "favicon": tab.favicon,
        "state": tab.state,
        "proxied": tab.context != crate::tabs::DEFAULT_CONTEXT,
        "audible": tab.audible,
        "muted": tab.muted,
        "blocked": tab.blocked,
        "pinned": tab.pinned,
        "unsaved": matches!(tab.input_check, crate::tabs::InputCheck::Unsaved),
        "zoom_percent": if tab.zoom.is_finite() {
            (tab.zoom * 100.0).round() as i64
        } else {
            100
        },
        "last_active": (!active && tab.last_active_ms > 0).then_some(tab.last_active_ms)
    })
}

/// Data the host adds to a popup request (the popup document fetches the
/// rest itself through its own commands).
fn popup_data(win: &BrowserWindow, core: &Core, kind: &str, data: Value) -> Value {
    match kind {
        "main_menu" => json!({
            "zoom": win.strip.active().map(|t| t.zoom).unwrap_or(1.0),
            "show_bookmarks_bar": core.settings.show_bookmarks_bar,
            "devtools": core.settings.devtools_enabled,
            "private": win.private,
            "theme": core.settings.theme,
            // "Translate page" is offered for web pages not already
            // showing a translation of themselves.
            "web_page": win.strip.active().is_some_and(|tab| {
                crate::navigation::is_web_url(&tab.url)
                    && !win.nav.get(&tab.id).is_some_and(|meta| meta.translated)
            }),
        }),
        "omnibox" | "omnibox_menu" => {
            // Never trust text supplied for the address bar beyond its size.
            let text = truncate_chars(data.get("text").and_then(Value::as_str).unwrap_or(""), 4096);
            let mut payload = json!({ "text": text });
            if kind == "omnibox_menu" {
                if let Some(actions) = win
                    .strip
                    .active()
                    .and_then(|tab| crate::browser::context_menu::address_actions(&tab.url))
                {
                    payload["actions"] = actions;
                }
            }
            payload
        }
        // What the card under the pointer says of a tab: the host's own
        // facts of it, never what the toolbar said.
        "tab_card" => {
            let id = data.get("id").and_then(Value::as_u64).unwrap_or(0);
            match win.strip.get(id) {
                Some(tab) => tab_card(tab, win.strip.active_id() == Some(id)),
                None => json!({}),
            }
        }
        "tab_menu" => {
            let id = data.get("id").and_then(Value::as_u64).unwrap_or(0);
            let mut menu = crate::ui::tab_popup::menu(
                &win.strip,
                id,
                core.window_list
                    .iter()
                    .filter(|entry| entry.serial != win.serial && entry.private == win.private)
                    .map(|entry| (entry.serial, entry.title.as_str())),
                core.proxy
                    .profiles()
                    .iter()
                    .map(|profile| (profile.id, profile.name.as_str())),
            );
            if let Some(tab) = win.strip.get(id) {
                if let Some(share) =
                    crate::browser::context_menu::tab_share_data(&tab.url, &tab.title)
                {
                    menu["share"] = share;
                }
                if crate::navigation::is_web_url(&tab.url) {
                    let host = crate::navigation::host_of(&tab.url);
                    if !host.is_empty() {
                        menu["host"] = json!(host);
                        menu["site_muted"] = json!(!win.private && core.site_muted.contains(&host));
                    }
                }
            }
            menu
        }
        "bookmark_menu" => {
            json!({ "id": data.get("id").and_then(Value::as_u64).unwrap_or(0) })
        }
        // A folder of bookmarks; `skip` leaves out the first children (the
        // ones that fit on the bookmarks bar).
        "bookmark_folder" => json!({
            "id": data.get("id").and_then(Value::as_u64).unwrap_or(0),
            "skip": data.get("skip").and_then(Value::as_u64).unwrap_or(0).min(10_000),
        }),
        "extensions_menu" => win.extensions_menu_data(core),
        // The menu of one extension's button: what the host knows of it,
        // never what the toolbar said.
        "extension_menu" => {
            let id = data
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| crate::extensions::id::is_valid_id(id))
                .unwrap_or("");
            win.extension_menu_data(core, id)
        }
        _ => json!({}),
    }
}

fn infobar_action(
    win: &mut BrowserWindow,
    core: &mut Core,
    id: u64,
    action: &str,
    checked: bool,
    values: &std::collections::HashMap<String, String>,
) {
    let Some(bar) = win.remove_infobar(id) else {
        return;
    };
    let tag = bar.tag.as_str();
    if let Some(answer) = crate::browser::infobars::login_answer(&bar, action, values) {
        let login = answer
            .login
            .as_ref()
            .map(|(user, password)| (user.as_str(), password.as_str()));
        win.answer_login(answer.tab, answer.request, login);
        return;
    }
    let text = values.get("text").map(String::as_str);
    if let Some(answer) = crate::browser::infobars::dialog_answer(&bar, action, text) {
        // A prompt's answer is the page's to have; kept to a sane length.
        let text = answer.text.as_deref().map(|t| truncate_chars(t, 10_000));
        win.answer_dialog(answer.tab, answer.request, answer.ok, text);
        return;
    }
    if tag.starts_with("permission:") {
        // Dismissed, it is refused this time and nothing is remembered; the
        // answer is remembered for the site's origin, not for the name the
        // bar shows.
        if let Some(answer) = crate::browser::infobars::permission_answer(&bar, action) {
            win.resolve_permission(answer.tab, answer.request, Some(answer.allow));
            // A private window remembers nothing.
            if !win.private && !answer.remember.is_empty() {
                core.change_permissions(
                    Change::Decide(answer.remember, answer.allow),
                    PermissionReply::Prompt(win.id()),
                );
            }
        }
        return;
    }
    if tag.starts_with("external:") {
        if let Some(answer) = crate::browser::infobars::external_answer(&bar, action, checked) {
            if answer.allow {
                let app = bar.params["app"].as_str().unwrap_or("");
                win.launch_external(core, &answer.url, app);
            }
            if let Some((origin, kind)) = answer.remember.filter(|_| !win.private) {
                core.change_permissions(
                    Change::Decide(vec![(origin, kind)], true),
                    PermissionReply::Prompt(win.id()),
                );
            }
        }
        return;
    }
    if let Some(tab) = tag
        .strip_prefix("popup-blocked:")
        .and_then(|tab| tab.parse().ok())
    {
        // Opened only if the user asks for it, and only if the tab that
        // wanted it is still there; dismissing the notice forgets it.
        let blocked = win.take_blocked_popup(tab);
        if action == "open" && win.strip.get(tab).is_some() {
            if let Some(url) = blocked.filter(|url| crate::navigation::is_web_url(url)) {
                win.open_url(
                    core,
                    &url,
                    crate::browser::window::Disposition::Foreground,
                    Some(tab),
                );
            }
        }
        return;
    }
    if let Some(tab) = tag
        .strip_prefix("unresponsive:")
        .and_then(|tab| tab.parse().ok())
    {
        if action == "reload" {
            win.reload_tab(core, tab, false);
        }
        return;
    }
    if let Some(tab) = tag
        .strip_prefix("translate:")
        .and_then(|tab| tab.parse().ok())
    {
        let from = bar.params.get("from_lang").and_then(Value::as_str);
        match action {
            "translate" => win.translate_tab(core, tab, from),
            "original" => win.show_original(core, tab),
            "never" => {
                if let Some(from) = from {
                    let mut never = core.settings.translate_never.clone();
                    if !never.iter().any(|lang| lang == from) {
                        never.push(from.to_string());
                    }
                    if let Err(err) = super::set_setting(win, core, "translate_never", json!(never))
                    {
                        tracing::warn!(?err, "cannot remember a language not to translate");
                    }
                }
            }
            // Not now: not offered again for this site in this window.
            _ => {
                let site = win.strip.get(tab).and_then(|tab| {
                    let host = crate::navigation::host_of(&tab.url);
                    let key = crate::proxy::rules::site_key(&host);
                    (!key.is_empty()).then(|| key.to_string())
                });
                if let Some(site) = site {
                    win.translate_declined.insert(site);
                }
            }
        }
        return;
    }
    if win.password_bar_action(core, tag, action) {
        return;
    }
    if tag == "export-passwords" {
        // Anything but the explicit "save" drops the request.
        win.finish_export_with_passwords(core, action == "export");
        return;
    }
    match (tag, action) {
        ("restore-session", "restore") => core.queue(AppAction::RestorePreviousSession(win.id())),
        ("restart-required", "restart")
        | ("runtime-updated", "restart")
        | ("engine-unstable", "restart") => core.queue(AppAction::Restart),
        ("update-available", "update") => {
            win.open_display_or_focus(core, "velocity://settings/about")
        }
        ("gpu-unstable", "settings") => {
            win.open_display_or_focus(core, "velocity://settings/advanced")
        }
        ("proxy-down", "open_proxy") => {
            win.open_internal(core, crate::navigation::InternalPage::Proxy)
        }
        ("close-with-downloads" | "close-multiple-tabs", "close_anyway") => {
            core.queue(AppAction::ForceCloseWindow(win.id()))
        }
        ("quit-with-downloads", "quit_anyway") => core.queue(AppAction::ForceQuit),
        ("default-browser", "make_default") => {
            // Windows Settings opens at Velocity's entry: the choice itself
            // is made there, by the user (see `app::default_browser`).
            let events = core.events.clone();
            let window = win.id();
            crate::app::shell::platform::make_default_browser(move |outcome| {
                let Err(err) = outcome else { return };
                tracing::warn!(error = %err, "could not offer to make the browser the default");
                let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(
                    move |app: &mut crate::app::shell::App| {
                        if let Some(win) = app.windows.get(&window) {
                            win.toast("danger", "toast.default_browser_failed", json!({}));
                        }
                    },
                )));
            });
        }
        ("default-browser", "never") => {
            if let Err(err) = super::set_setting(win, core, "default_browser_prompt", json!(false))
            {
                tracing::warn!(?err, "cannot turn the default browser question off");
            }
        }
        // The report is shown on the Settings page, which sends it only at
        // the user's word; closing the bar sends nothing. The box ticked
        // turns the question off either way.
        ("crash-report", action) => {
            if checked {
                if let Err(err) = super::set_setting(win, core, "crash_reports_ask", json!(false)) {
                    tracing::warn!(?err, "cannot turn the error report question off");
                }
            }
            if action == "review" {
                win.open_display_or_focus(core, &crate::report::crash_report_url());
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hover_cards_omit_private_paths_and_bound_untrusted_titles() {
        let mut tab = crate::tabs::Tab::new(1, "https://example.org:8443/path?token=secret");
        tab.title = "я".repeat(1_000);
        tab.last_active_ms = 123;
        tab.zoom = 1.25;
        let card = tab_card(&tab, false);
        assert_eq!(card["site"], "example.org:8443");
        assert_eq!(card["title"].as_str().unwrap().chars().count(), 256);
        assert_eq!(card["last_active"], 123);
        assert_eq!(card["zoom_percent"], 125);
        assert!(!card.to_string().contains("secret"));
        tab.url = "data:text/html,private".into();
        tab.title.clone_from(&tab.url);
        tab.zoom = f64::NAN;
        let card = tab_card(&tab, true);
        assert_eq!(card["zoom_percent"], 100);
        assert!(card["last_active"].is_null());
        assert!(!card.to_string().contains("private"));
    }

    #[test]
    fn truncate_chars_respects_utf8_boundaries() {
        assert_eq!(truncate_chars("", 5), "");
        assert_eq!(truncate_chars("abc", 5), "abc");
        assert_eq!(truncate_chars("Привет, мир", 6), "Привет");
        assert_eq!(truncate_chars("a🚀b", 2), "a🚀");
    }

    #[test]
    fn chrome_height_rejects_negative_and_non_finite_values() {
        assert!(is_valid_chrome_height(0.0));
        assert!(is_valid_chrome_height(72.5));
        assert!(!is_valid_chrome_height(-1.0));
        assert!(!is_valid_chrome_height(f64::NAN));
        assert!(!is_valid_chrome_height(f64::INFINITY));
        assert!(!is_valid_chrome_height(f64::NEG_INFINITY));
    }

    #[test]
    fn popup_kinds_are_unique() {
        let mut seen = std::collections::HashSet::new();
        for kind in POPUP_KINDS {
            assert!(seen.insert(*kind), "duplicate popup kind: {kind}");
        }
        for core_kind in ["omnibox", "main_menu", "tab_menu", "proxy", "downloads"] {
            assert!(seen.contains(core_kind), "missing popup kind: {core_kind}");
        }
        assert_eq!(truncate_chars("абв", 3), "абв");
        assert_eq!(truncate_chars("абв", 0), "");
        assert!(is_valid_chrome_height(1e6));
    }
}
