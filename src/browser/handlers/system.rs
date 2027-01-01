//! Page plumbing, application info, profiles, error page and the read-only
//! status commands of the proxy / privacy / performance features.

use serde::Deserialize;
use serde_json::{json, Value};

use super::{unknown, Caller, Handled};
use crate::{
    app::shell::{
        state::{AppAction, Responder},
        Core,
    },
    browser::window::BrowserWindow,
    navigation::{self, omnibox::http_fallback},
    profiles,
    ui::ipc::{args, CmdError},
};

macro_rules! parse {
    ($raw:expr) => {
        match args($raw) {
            Ok(value) => value,
            Err(err) => return Some(Err(err)),
        }
    };
}

fn profile_error(err: profiles::ProfileError) -> CmdError {
    use profiles::ProfileError as E;
    match err {
        E::NotFound => CmdError::not_found("profile not found"),
        E::InvalidName | E::InvalidColor => CmdError::invalid(err.to_string()),
        E::LastProfile => CmdError::new("last_profile", err.to_string()),
        E::InUse => CmdError::new("profile_in_use", err.to_string()),
        E::Storage(err) => err.into(),
        E::Io(err) => CmdError::internal(err),
    }
}

/// Switches to the next proxy of the rotation pool right now.
pub fn rotate_proxy_now(win: &mut BrowserWindow, core: &mut Core) {
    match core.rotate_proxy() {
        Some(name) => win.toast("info", "toast.proxy_rotated", json!({ "name": name })),
        None => win.request_popup("proxy"),
    }
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    caller: &Caller,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    let namespace = command.split('.').next().unwrap_or("");
    match namespace {
        "proxy" => {
            return crate::proxy::commands::handle(win, core, caller, command, raw, responder)
        }
        "privacy" => {
            return crate::privacy::commands::handle(win, core, caller, command, raw, responder)
        }
        "perf" => return crate::performance::commands::handle(win, core, command, raw, responder),
        "migration" => {
            return crate::migration::commands::handle(win, core, caller, command, raw, responder)
        }
        "extensions" => {
            return crate::extensions::commands::handle(win, core, caller, command, raw, responder)
        }
        "update" => return crate::update::commands::handle(win, core, command, raw, responder),
        "passwords" => return crate::passwords::commands::handle(core, command, raw, responder),
        "report" => return crate::report::commands::handle(win, core, command, raw, responder),
        _ => {}
    }
    match command {
        "page.init" | "page.subscribe" => {
            let section = caller
                .tab
                .and_then(|tab| win.strip.get(tab))
                .and_then(|tab| navigation::internal::parse_display(&tab.url))
                .map(|(_, section)| section)
                .unwrap_or_default();
            Some(Ok(json!({
                "ui": core.ui_config(),
                "profile": { "id": core.profile.id, "name": core.profile.name, "color": core.profile.color },
                "version": crate::VERSION,
                "platform": if cfg!(windows) { "windows" } else { "other" },
                "private": win.private,
                "section": section,
                "tab": caller.tab,
                "onboarding_completed": core.settings.onboarding_completed || core.args.self_test.is_some(),
            })))
        }
        "app.info" => Some(Ok(core.app_info())),
        "app.restart" => {
            core.queue(AppAction::Restart);
            Some(Ok(Value::Null))
        }

        // ---- profiles ----------------------------------------------------
        "profiles.list" => {
            let current = core.profile.id.clone();
            let paths = core.paths.clone();
            core.global_db.spawn(
                move |conn| {
                    profiles::list(conn).map_err(|e| crate::storage::Error::Invalid(e.to_string()))
                },
                move |result| {
                    let list = match result {
                        Ok(list) => list,
                        Err(err) => return responder.send(Err(err.into())),
                    };
                    crate::app::shell::platform::on_shell_thread(
                        move || {
                            let profiles: Vec<Value> = list
                                .into_iter()
                                .map(|profile| {
                                    let running = paths
                                        .profile(&profile.id)
                                        .map(|p| crate::app::instance::is_running(&p))
                                        .unwrap_or(false);
                                    let mut value =
                                        serde_json::to_value(&profile).unwrap_or(Value::Null);
                                    value["running"] = json!(running);
                                    value
                                })
                                .collect();
                            Ok(json!({
                                "profiles": profiles,
                                "current": current,
                                "colors": profiles::PROFILE_COLORS,
                                "palette": profiles::palette(),
                            }))
                        },
                        move |reply| responder.send(reply.map_err(CmdError::internal)),
                    );
                },
            );
            None
        }
        "profiles.open" => {
            #[derive(Deserialize)]
            struct Id {
                id: String,
            }
            let id: Id = parse!(raw);
            if !crate::app::paths::is_valid_profile_id(&id.id) {
                return Some(Err(CmdError::invalid("invalid profile id")));
            }
            if id.id != core.profile.id {
                core.queue(AppAction::OpenProfile(id.id));
            }
            Some(Ok(Value::Null))
        }
        "profiles.create" => {
            #[derive(Deserialize)]
            struct Create {
                name: String,
                color: String,
            }
            let create: Create = parse!(raw);
            core.global_db_then(
                move |conn| {
                    Ok(profiles::create(conn, &create.name, &create.color).map_err(profile_error))
                },
                move |app, result| match result {
                    Ok(Ok(profile)) => {
                        for w in app.windows.values_mut() {
                            w.broadcast_page_event("profiles.changed", &json!({}));
                        }
                        responder.send(serde_json::to_value(profile).map_err(CmdError::internal));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "profiles.rename" => {
            #[derive(Deserialize)]
            struct Rename {
                id: String,
                name: String,
            }
            let rename: Rename = parse!(raw);
            let id = rename.id;
            let raw_name = rename.name;
            core.global_db_then(
                move |conn| {
                    let out = (|| -> crate::ui::ipc::CmdResult {
                        let cleaned = profiles::clean_name(&raw_name).map_err(profile_error)?;
                        profiles::rename(conn, &id, &cleaned).map_err(profile_error)?;
                        Ok(json!({ "id": id, "name": cleaned }))
                    })();
                    Ok(out)
                },
                move |app, result| match result {
                    Ok(Ok(val)) => {
                        if val["id"].as_str() == Some(app.core.profile.id.as_str()) {
                            if let Some(cleaned) = val["name"].as_str() {
                                app.core.profile.name = cleaned.to_string();
                            }
                        }
                        for w in app.windows.values_mut() {
                            w.mark_dirty();
                            w.broadcast_page_event("profiles.changed", &json!({}));
                        }
                        responder.send(Ok(Value::Null));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "profiles.set_color" => {
            #[derive(Deserialize)]
            struct Color {
                id: String,
                color: String,
            }
            let color: Color = parse!(raw);
            let id = color.id;
            let new_color = color.color;
            core.global_db_then(
                move |conn| {
                    let out = (|| -> crate::ui::ipc::CmdResult {
                        profiles::set_color(conn, &id, &new_color).map_err(profile_error)?;
                        Ok(json!({ "id": id, "color": new_color }))
                    })();
                    Ok(out)
                },
                move |app, result| match result {
                    Ok(Ok(val)) => {
                        if val["id"].as_str() == Some(app.core.profile.id.as_str()) {
                            if let Some(c) = val["color"].as_str() {
                                app.core.profile.color = c.to_string();
                            }
                        }
                        for w in app.windows.values_mut() {
                            w.mark_dirty();
                            w.broadcast_page_event("profiles.changed", &json!({}));
                        }
                        responder.send(Ok(Value::Null));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "profiles.update" => {
            #[derive(Deserialize)]
            struct Update {
                id: String,
                name: Option<String>,
                color: Option<String>,
            }
            let upd: Update = parse!(raw);
            let id = upd.id;
            let req_name = upd.name;
            let req_color = upd.color;
            core.global_db_then(
                move |conn| {
                    let out = (|| -> crate::ui::ipc::CmdResult {
                        let tx = conn.transaction().map_err(crate::storage::Error::from)?;
                        let mut saved_name: Option<String> = None;
                        let mut saved_color: Option<String> = None;
                        if let Some(name) = req_name {
                            let cleaned = profiles::clean_name(&name).map_err(profile_error)?;
                            profiles::rename(&tx, &id, &cleaned).map_err(profile_error)?;
                            saved_name = Some(cleaned);
                        }
                        if let Some(color) = req_color {
                            profiles::set_color(&tx, &id, &color).map_err(profile_error)?;
                            saved_color = Some(color);
                        }
                        tx.commit().map_err(crate::storage::Error::from)?;
                        Ok(json!({ "id": id, "name": saved_name, "color": saved_color }))
                    })();
                    Ok(out)
                },
                move |app, result| match result {
                    Ok(Ok(val)) => {
                        if val["id"].as_str() == Some(app.core.profile.id.as_str()) {
                            if let Some(n) = val["name"].as_str() {
                                app.core.profile.name = n.to_string();
                            }
                            if let Some(c) = val["color"].as_str() {
                                app.core.profile.color = c.to_string();
                            }
                        }
                        for w in app.windows.values_mut() {
                            w.mark_dirty();
                            w.broadcast_page_event("profiles.changed", &json!({}));
                        }
                        responder.send(Ok(Value::Null));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }
        "profiles.delete" => {
            #[derive(Deserialize)]
            struct Delete {
                id: String,
                /// The UI must send the profile's exact name back, proving
                /// the user confirmed deleting this particular profile.
                confirm_name: String,
            }
            let delete: Delete = parse!(raw);
            if delete.id == core.profile.id {
                return Some(Err(CmdError::new(
                    "profile_in_use",
                    "the profile that is currently open cannot be deleted",
                )));
            }
            let paths = core.paths.clone();
            core.global_db_then(
                move |conn| {
                    let out = (|| -> crate::ui::ipc::CmdResult {
                        let profile = profiles::get(conn, &delete.id).map_err(profile_error)?;
                        if profile.name != delete.confirm_name {
                            return Err(CmdError::new(
                                "confirmation_mismatch",
                                "the profile name does not match",
                            ));
                        }
                        profiles::delete(conn, &paths, &delete.id).map_err(profile_error)?;
                        Ok(Value::Null)
                    })();
                    Ok(out)
                },
                move |app, result| match result {
                    Ok(Ok(val)) => {
                        for w in app.windows.values_mut() {
                            w.broadcast_page_event("profiles.changed", &json!({}));
                        }
                        responder.send(Ok(val));
                    }
                    Ok(Err(err)) => responder.send(Err(err)),
                    Err(err) => responder.send(Err(err.into())),
                },
            );
            None
        }

        // ---- error page --------------------------------------------------
        "error.info" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Info {
                url: String,
                code: String,
            }
            let info: Info = parse!(raw);
            let host = navigation::host_of(&info.url);
            let tab = caller.tab.and_then(|tab| win.strip.get(tab));
            let tab_has_proxy = tab.is_some_and(|tab| tab.proxy_id().is_some());
            let summary = core.route_for_host(&host, tab);
            let offer_http = info.url.starts_with("https://")
                && matches!(
                    info.code.as_str(),
                    "unreachable" | "connection_lost" | "timeout" | "bad_response"
                );
            Some(Ok(json!({
                // Codes and the proxy's name: the page says it in the
                // user's language.
                "route": summary.route_value(),
                "via_proxy": summary.via_proxy,
                "problem": summary.problem_value(),
                // "Nothing was sent directly" is said only where it is
                // true: a tab bound to a proxy, a mandatory proxy that is in
                // force, or tabs held back until the restart.
                "kill_switch_active": tab_has_proxy
                    || core.route_paused
                    || (core.settings.proxy_is_mandatory() && !core.route_restart_needed()),
                "restart_needed": core.route_restart_needed(),
                "http_fallback": if offer_http { http_fallback(&info.url) } else { None },
            })))
        }
        _ => unknown(command),
    }
}
