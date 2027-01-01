//! IPC commands of the privacy features.

use crate::app::shell::services::PermissionReply;
use std::collections::HashSet;

use serde::Deserialize;
use serde_json::{json, Value};

use super::{permissions, CUSTOM_RULES_KEY, SITE_PROTECTION_KEY};
use crate::{
    app::shell::{state::Responder, Core},
    browser::{
        handlers::{Caller, Handled},
        window::BrowserWindow,
    },
    navigation,
    proxy::config::ProxyMode,
    ui::ipc::{args, CmdError},
    webview::host::DataKinds,
};

/// How names are resolved for the default route, as a code the UI explains.
/// `has_gateway`, not `core: &Core`: whether the gateway of the default
/// route is already up (`core.proxy.default_gateway_port().is_some()`),
/// its only other reading of `core` - so this can be tested on its own.
fn dns_path(proxy_mode: ProxyMode, has_gateway: bool) -> &'static str {
    match proxy_mode {
        ProxyMode::Fixed | ProxyMode::Rotation if has_gateway => "proxy",
        ProxyMode::Fixed | ProxyMode::Rotation => "pending_restart",
        ProxyMode::Pac => "pac",
        ProxyMode::System => "system",
        ProxyMode::Direct => "local",
    }
}

fn valid_host(host: &str) -> bool {
    if host.is_empty() || host.len() > 253 {
        return false;
    }
    // An IPv6 address is in brackets, as the address bar has it
    // (`http://[::1]:8080/`) and the content filter looks it up; written,
    // as addresses always are, in hexadecimal groups.
    if let Some(address) = host
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
    {
        return address.parse::<std::net::Ipv6Addr>().is_ok();
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b':'))
}

/// Switches blocking on or off for the pages of `host`, and says whether
/// they are protected now: a site switched on stays off while a domain it
/// belongs to is switched off, and nothing is protected with blocking off.
fn switch_site_protection(filter: &super::FilterShared, host: &str, protect: bool) -> bool {
    filter.set_site_protection(host, protect);
    filter.protects(host)
}

/// Makes the filter anew of the built-in rules, the lists switched on and
/// the user's rules - read and compiled off the window's thread - and puts
/// it in place. The count of rules of each list goes into what is known of
/// it.
pub fn rebuild_filter(core: &mut Core) {
    use super::lists;
    let dir = lists::dir(core.profile_paths.dir());
    let enabled = core.filter_lists.enabled.clone();
    let custom = core.custom_rules.clone();
    let filter = core.filter.clone();
    let revision = filter.begin_rebuild();
    let events = core.events.clone();
    let spawned = std::thread::Builder::new()
        .name("velocity-filter-lists".into())
        .spawn(move || {
            let texts = lists::read(&dir, &enabled);
            let started = std::time::Instant::now();
            let (set, counts, _) = lists::compile(&texts, &custom);
            tracing::info!(
                lists = texts.len(),
                rules = set.len(),
                ms = started.elapsed().as_millis() as u64,
                "the content filter was made of its lists"
            );
            if !filter.install_rebuild(revision, set) {
                return;
            }
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                if !app.core.filter.is_latest_rebuild(revision) {
                    return;
                }
                #[cfg(windows)]
                app.refresh_cosmetics();
                for (id, rules) in counts {
                    app.core.filter_lists.meta.entry(id).or_default().rules = rules;
                }
                broadcast_lists_changed(app);
            })));
        });
    if spawned.is_err() {
        tracing::warn!("could not spawn the thread that makes the content filter");
    }
}

#[cfg(windows)]
impl crate::app::shell::App {
    pub(crate) fn refresh_cosmetics(&self) {
        for window in self.windows.values() {
            for (_, view) in window.views() {
                view.refresh_cosmetics();
            }
        }
    }
}

/// Fetches the lists that are due a while after the start (not while the
/// browser opens its windows), unless this is a self-test, which decides
/// on its filter itself.
pub fn refresh_lists_later(core: &mut Core) {
    if core.args.self_test.is_some() {
        return;
    }
    let events = core.events.clone();
    let _ = std::thread::Builder::new()
        .name("velocity-filter-lists-wait".into())
        .spawn(move || {
            std::thread::sleep(std::time::Duration::from_secs(20));
            let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(|app| {
                let due = app.core.filter_lists.stale(crate::storage::now_ms());
                fetch_lists(&mut app.core, due);
            })));
        });
}

/// Stores which lists are on and what is known of them.
fn store_lists(core: &mut Core) {
    let json = core.filter_lists.to_json();
    core.db.execute("store filter lists", move |conn| {
        conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            rusqlite::params![super::lists::LISTS_KEY, json],
        )?;
        Ok(())
    });
}

fn reserve_list_fetch(
    fetching: &mut HashSet<&'static str>,
    id: &str,
) -> Option<(&'static str, url::Url)> {
    let list = super::lists::info(id)?;
    let address = url::Url::parse(list.url).ok()?;
    fetching.insert(list.id).then_some((list.id, address))
}

/// Fetches the lists given, keeps each that is one, and makes the filter
/// anew once they are all in.
pub fn fetch_lists(core: &mut Core, ids: Vec<String>) {
    use super::lists;
    if ids.is_empty() {
        return;
    }
    let dir = lists::dir(core.profile_paths.dir());
    for requested in ids {
        let Some((id, address)) = reserve_list_fetch(&mut core.filter_lists_fetching, &requested)
        else {
            continue;
        };
        let events = core.events.clone();
        let dir = dir.clone();
        core.proxy.download_with(
            move |fetcher| async move {
                let bytes = fetcher
                    .get(
                        &address,
                        "Velocity-Browser",
                        super::filter::MAX_LIST_BYTES,
                        std::time::Duration::from_secs(90),
                    )
                    .await?;
                // Cache writes can block while the same runtime relays tabs.
                tokio::task::spawn_blocking(move || {
                    let text = String::from_utf8_lossy(&bytes);
                    if !lists::looks_like_list(&text) {
                        return Err("the answer is not a filter list".into());
                    }
                    lists::store(&dir, id, &text)?;
                    Ok::<(), Box<dyn std::error::Error + Send + Sync>>(())
                })
                .await?
            },
            move |outcome| {
                let _ = events.send_event(crate::app::shell::UserEvent::Task(Box::new(move |app| {
                    let core = &mut app.core;
                    let meta = core.filter_lists.meta.entry(id.to_owned()).or_default();
                    match outcome {
                        Ok(()) => {
                            meta.updated_ms = crate::storage::now_ms();
                            meta.error = None;
                        }
                        Err(err) => {
                            tracing::warn!(list = %id, %err, "a filter list could not be fetched");
                            meta.error = Some(err.to_string());
                        }
                    }
                    core.filter_lists_fetching.remove(id);
                    store_lists(core);
                    if core.filter_lists_fetching.is_empty() {
                        rebuild_filter(core);
                    }
                    broadcast_lists_changed(app);
                })));
            },
        );
    }
}

fn broadcast_lists_changed(app: &crate::app::shell::App) {
    let payload = lists_value(&app.core);
    for win in app.windows.values() {
        win.broadcast_page_event("privacy.lists_changed", &payload);
    }
}

/// What the privacy page shows of the lists.
fn lists_value(core: &Core) -> Value {
    let lists: Vec<Value> = super::lists::CATALOG
        .iter()
        .map(|list| {
            let meta = core.filter_lists.meta.get(list.id);
            json!({
                "id": list.id,
                "name": list.name,
                "url": list.url,
                "enabled": core.filter_lists.is_on(list.id),
                "updated_ms": meta.map_or(0, |m| m.updated_ms),
                "rules": meta.map_or(0, |m| m.rules),
                "error": meta.and_then(|m| m.error.as_deref()),
            })
        })
        .collect();
    json!({ "lists": lists, "fetching": !core.filter_lists_fetching.is_empty() })
}

pub fn handle(
    win: &mut BrowserWindow,
    core: &mut Core,
    _caller: &Caller,
    command: &str,
    raw: &Value,
    responder: Responder,
) -> Handled {
    macro_rules! parse {
        ($ty:ty) => {
            match args::<$ty>(raw) {
                Ok(value) => value,
                Err(err) => return Some(Err(err)),
            }
        };
    }
    match command {
        "privacy.site_state" => {
            let tab = win.strip.active();
            let url = tab.map_or("", |t| t.url.as_str());
            let display = navigation::display_url(url);
            // Only a web page has a site to protect or to clear. One of the
            // browser's own pages has none ("history" is not a host).
            let host = if navigation::is_web_url(url) {
                navigation::host_of(url)
            } else {
                String::new()
            };
            let origin = if navigation::is_web_url(url) {
                navigation::origin_of(url).unwrap_or_default()
            } else {
                String::new()
            };
            let site_perms = if win.private || origin.is_empty() {
                Vec::new()
            } else {
                core.site_permissions(&origin)
            };
            Some(Ok(json!({
                "host": host,
                "origin": origin,
                "private": win.private,
                "permissions": site_perms,
                "security": display.security,
                "protection": !host.is_empty() && core.filter.protects(&host),
                "blocked": tab.map(|t| t.blocked).unwrap_or(0),
                "tracking_level": core.settings.tracking_prevention,
                "adblock_enabled": core.settings.adblock_enabled,
                // Codes and the proxy's name, put into words by the popup;
                // none for a page that is not loaded from the network.
                "route": if host.is_empty() {
                    Value::Null
                } else {
                    core.route_for_host(&host, tab).route_value()
                },
            })))
        }
        "privacy.state" => {
            let filter = core.filter.current();
            let blocked = core.metrics.counters();
            let private = win.private;
            let summary = json!({
                "adblock_enabled": core.settings.adblock_enabled,
                "tracking_prevention": core.settings.tracking_prevention,
                "webrtc_policy": core.settings.webrtc_policy,
                "block_notification_requests": core.settings.block_notification_requests,
                "clear_on_exit": core.settings.clear_on_exit,
                "filter": {
                    "builtin": super::filter::BUILTIN_BLOCKLIST.len(),
                    "total": filter.len(),
                    "custom_rules": &core.custom_rules,
                    // Requests are intercepted by the WebView2 integration.
                    "active": cfg!(windows),
                },
                "counters": blocked,
                "diagnostics": {
                    "proxy_mode": core.settings.proxy_mode,
                    // Whether a check that goes out directly is confirmed
                    // first: whenever traffic is meant to leave through a
                    // proxy and the kill switch is on - also with a PAC
                    // script, where the switch cannot be enforced.
                    "kill_switch": core.settings.effective_kill_switch()
                        && core.settings.proxy_mode.is_proxied(),
                    "is_proxied": core.settings.proxy_mode.is_proxied(),
                    "dns": dns_path(
                        core.settings.proxy_mode,
                        core.proxy.default_gateway_port().is_some()
                    ),
                    "gateway": core.proxy.default_gateway_port().is_some(),
                },
                "private": win.private,
                // Tabs bound to a proxy keep their data in a store of their
                // own; "unused" are the stores no open tab uses.
                "stores": {
                    "open": core.open_proxy_stores(),
                    "unused": core.unused_proxy_stores().len(),
                },
                "lists": lists_value(core),

            });
            core.db_reply(responder, move |conn| {
                let mut summary = summary;
                let sites: Vec<String> = conn
                    .prepare_cached(
                        "SELECT host FROM site_settings WHERE key = ?1 AND value = 'off' ORDER BY host",
                    )?
                    .query_map([SITE_PROTECTION_KEY], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                summary["sites_off"] = json!(sites);
                let items = if private {Vec::new()} else {permissions::list(conn)?};
                summary["permissions_summary"] = json!(permissions::list_summary(&items));
                summary["permissions"] = json!(items);
                summary["manageable_permissions"] = json!(permissions::MANAGEABLE_KINDS);
                Ok(summary)
            });
            None
        }
        "privacy.set_site_protection" => {
            #[derive(Deserialize)]
            struct Protect {
                /// Defaults to the site of the active tab.
                #[serde(default)]
                host: Option<String>,
                protect: bool,
            }
            let protect = parse!(Protect);
            let host = protect.host.unwrap_or_else(|| {
                win.strip
                    .active()
                    .map(|tab| navigation::host_of(&tab.url))
                    .unwrap_or_default()
            });
            if !valid_host(&host) {
                return Some(Err(CmdError::invalid("no site to change")));
            }
            // What the shield's popup shows: what holds now, not what was asked.
            let protection = switch_site_protection(&core.filter, &host, protect.protect);
            // The shield of every window that shows this site says whether
            // it is protected, not only this window's.
            win.mark_dirty();
            core.post(|app| {
                for window in app.windows.values_mut() {
                    window.mark_dirty();
                }
                #[cfg(windows)]
                app.refresh_cosmetics();
            });
            let stored = host.clone();
            core.db.execute("store site protection", move |conn| {
                if protect.protect {
                    conn.execute(
                        "DELETE FROM site_settings WHERE host = ?1 AND key = ?2",
                        rusqlite::params![stored, SITE_PROTECTION_KEY],
                    )?;
                } else {
                    conn.execute(
                        "INSERT INTO site_settings (host, key, value) VALUES (?1, ?2, 'off')
                         ON CONFLICT(host, key) DO UPDATE SET value = 'off'",
                        rusqlite::params![stored, SITE_PROTECTION_KEY],
                    )?;
                }
                Ok(())
            });
            Some(Ok(json!({ "host": host, "protection": protection })))
        }
        "privacy.lists" => Some(Ok(lists_value(core))),
        // A list switched on is fetched at once when it is not kept yet.
        "privacy.set_list" => {
            #[derive(Deserialize)]
            struct SetList {
                id: String,
                enabled: bool,
            }
            let set = parse!(SetList);
            if !core.filter_lists.set(&set.id, set.enabled) {
                return Some(Err(CmdError::invalid("no such list")));
            }
            store_lists(core);
            let fetched = core
                .filter_lists
                .meta
                .get(&set.id)
                .is_some_and(|meta| meta.updated_ms > 0);
            if set.enabled && !fetched {
                fetch_lists(core, vec![set.id]);
            } else {
                rebuild_filter(core);
            }
            Some(Ok(lists_value(core)))
        }
        "privacy.update_lists" => {
            let enabled = core.filter_lists.enabled.clone();
            fetch_lists(core, enabled);
            Some(Ok(lists_value(core)))
        }
        "privacy.set_rules" => {
            #[derive(Deserialize)]
            struct Rules {
                text: String,
            }
            let rules = parse!(Rules);
            if rules.text.len() > super::filter::MAX_LIST_BYTES {
                return Some(Err(CmdError::new("too_large", "the list is too large")));
            }
            let before = core.filter.current();
            let stats = core.filter.set_custom_rules(&rules.text);
            core.custom_rules = rules.text.clone();
            // The lists too, which `set_custom_rules` alone leaves out.
            rebuild_filter(core);
            // Open tabs only watch the hosts that were listed when they were
            // created; show them the new ones.
            let after = core.filter.current();
            let added: Vec<String> = after
                .blocked_domains()
                .filter(|domain| !before.is_listed(domain))
                .map(str::to_string)
                .collect();
            if !added.is_empty() {
                core.queue(crate::app::shell::state::AppAction::FilterDomainsAdded(
                    added,
                ));
            }
            core.db.execute("store filter rules", move |conn| {
                conn.execute(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                    rusqlite::params![CUSTOM_RULES_KEY, rules.text],
                )?;
                Ok(())
            });
            Some(Ok(json!({
                "blocked": stats.blocked,
                "allowed": stats.allowed,
                "ignored": stats.ignored,
                "total": after.len(),
            })))
        }
        "privacy.permissions_query" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Query {
                query: String,
                kind: Option<String>,
                allow: Option<bool>,
            }
            let q = parse!(Query);
            if win.private {
                return Some(Ok(json!({"items":[],"total":0,"allowed":0,"blocked":0})));
            }
            core.db_reply(responder, move |conn| {
                let all = permissions::list(conn)?;
                let summary = permissions::list_summary(&all);
                let items = permissions::filter_and_sort(all, &q.query, q.kind.as_deref(), q.allow);
                Ok(json!({
                    "items": items,
                    "total": summary.total,
                    "allowed": summary.allowed,
                    "blocked": summary.blocked,
                }))
            });
            None
        }
        "privacy.permission_set" => {
            if win.private {
                return Some(Err(CmdError::invalid(
                    "cannot save site permissions in a private window",
                )));
            }
            #[derive(Deserialize)]
            struct SetPerm {
                origin: String,
                kind: String,
                allow: bool,
            }
            let set = parse!(SetPerm);
            let Some(origin) = permissions::normalize_origin(&set.origin) else {
                return Some(Err(CmdError::invalid("invalid site origin")));
            };
            if !permissions::is_settable_kind(&set.kind) {
                return Some(Err(CmdError::invalid("permission cannot be saved")));
            }
            core.change_permissions(
                permissions::Change::Decide(vec![(origin, set.kind)], set.allow),
                PermissionReply::Command(responder),
            );
            None
        }
        "privacy.permission_remove" => {
            if win.private {
                return Some(Err(CmdError::invalid(
                    "cannot remove site permissions from a private window",
                )));
            }
            #[derive(Deserialize)]
            struct Remove {
                origin: String,
                #[serde(default)]
                kind: Option<String>,
            }
            let remove = parse!(Remove);
            core.change_permissions(
                permissions::Change::Forget(remove.origin, remove.kind),
                PermissionReply::Command(responder),
            );
            None
        }
        "privacy.permissions_clear" => {
            if win.private {
                return Some(Err(CmdError::invalid(
                    "cannot clear site permissions from a private window",
                )));
            }
            core.change_permissions(
                permissions::Change::Clear,
                PermissionReply::Command(responder),
            );
            None
        }
        "privacy.clear_data" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Clear {
                history: bool,
                downloads: bool,
                /// Remove the separate stores of proxy tabs that are not
                /// open (they cannot be cleared kind by kind).
                proxy_stores: bool,
                #[serde(flatten)]
                engine: DataKinds,
            }
            let clear = parse!(Clear);
            let private = win.private;
            let history = clear.history && !private;
            let stores = clear.proxy_stores && !private;
            let window = win.id();
            let kinds = clear.engine;
            if !history && !clear.downloads {
                core.post(move |app| app.clear_engine_data(window, kinds, stores, responder));
                return None;
            }
            core.clear_records(history, clear.downloads, private, move |app, result| {
                if let Err(err) = result {
                    responder.send(Err(err));
                } else if kinds.any() || stores {
                    app.clear_engine_data(window, kinds, stores, responder);
                } else {
                    responder.send(Ok(json!({"cleared": true})));
                }
            });
            None
        }
        "privacy.clear_site" => {
            #[derive(Deserialize, Default)]
            #[serde(default)]
            struct Site {
                host: Option<String>,
            }
            let site = parse!(Site);
            let active = win.strip.active_id();
            let tab_url = win
                .strip
                .active()
                .map(|tab| tab.url.clone())
                .unwrap_or_default();
            let host = site.host.unwrap_or_else(|| navigation::host_of(&tab_url));
            if !valid_host(&host) {
                return Some(Err(CmdError::invalid("no site to clear")));
            }
            // The cookies this site receives, and those of its subdomains,
            // in the cookie store the active tab uses.
            let Some(view) = active.and_then(|id| win.views.get(&id)) else {
                return Some(Err(CmdError::invalid("the tab is not loaded")));
            };
            let mut removed = 0;
            for cookie in view.cookies() {
                if super::cookie_belongs_to_site(cookie.domain().unwrap_or(""), &host) {
                    view.delete_cookie(&cookie);
                    removed += 1;
                }
            }
            // Other storage is kept per origin; the origin is the one of the
            // page in the active tab, when that page is on this site.
            let storage_cleared = url::Url::parse(&tab_url)
                .ok()
                .filter(|url| {
                    matches!(url.scheme(), "http" | "https")
                        && url
                            .host_str()
                            .is_some_and(|h| h.eq_ignore_ascii_case(&host))
                })
                .is_some_and(|url| view.clear_origin_storage(&url.origin().ascii_serialization()));
            win.toast(
                "info",
                if storage_cleared {
                    "toast.site_data_cleared"
                } else {
                    "toast.site_cookies_cleared"
                },
                json!({ "host": host, "cookies": removed }),
            );
            Some(Ok(json!({
                "host": host,
                "cookies_removed": removed,
                "storage_cleared": storage_cleared,
            })))
        }
        "privacy.check_direct" => {
            // The address sites see without any proxy. Started only by an
            // explicit click on the diagnostics page.
            core.proxy.check_route(None, move |result| {
                responder.send(serde_json::to_value(result).map_err(CmdError::internal));
            });
            None
        }
        _ => Some(Err(CmdError::new(
            "unknown_command",
            format!("no handler for '{command}'"),
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::{dns_path, reserve_list_fetch, switch_site_protection, valid_host, HashSet};
    use crate::{privacy::FilterShared, proxy::config::ProxyMode};

    #[test]
    fn overlapping_refreshes_schedule_each_list_once() {
        let mut fetching = HashSet::new();
        assert!(reserve_list_fetch(&mut fetching, "easylist").is_some());
        assert!(reserve_list_fetch(&mut fetching, "easylist").is_none());
        assert!(reserve_list_fetch(&mut fetching, "ruadlist").is_some());
        assert!(reserve_list_fetch(&mut fetching, "unknown").is_none());
        assert_eq!(fetching.len(), 2);

        assert!(fetching.remove("easylist"));
        assert!(reserve_list_fetch(&mut fetching, "easylist").is_some());
    }

    #[test]
    fn dns_path_follows_the_route_names_use_match() {
        // A fixed or rotating proxy: through it once its gateway is up,
        // otherwise still pending the restart that will bring it up.
        assert_eq!(dns_path(ProxyMode::Fixed, true), "proxy");
        assert_eq!(dns_path(ProxyMode::Fixed, false), "pending_restart");
        assert_eq!(dns_path(ProxyMode::Rotation, true), "proxy");
        assert_eq!(dns_path(ProxyMode::Rotation, false), "pending_restart");
        // The other modes don't depend on the gateway at all.
        assert_eq!(dns_path(ProxyMode::Pac, false), "pac");
        assert_eq!(dns_path(ProxyMode::Pac, true), "pac");
        assert_eq!(dns_path(ProxyMode::System, false), "system");
        assert_eq!(dns_path(ProxyMode::Direct, false), "local");
    }

    #[test]
    fn a_site_to_switch_is_named_as_the_address_bar_has_it() {
        for host in [
            "www.rust-lang.org",
            "xn--e1afmkfd.xn--p1ai",
            "192.168.0.1",
            "localhost",
        ] {
            assert!(valid_host(host), "{host}");
        }
        // An IPv6 address in brackets, as `host_of` gives it.
        for host in ["[::1]", "[2001:db8::7]", "[fe80::1ff:fe23:4567:890a]"] {
            assert!(valid_host(host), "{host}");
        }
        for host in [
            "",
            "[]",
            "[::1",
            "::1]",
            "[::1]:8080",
            "[example.com]",
            "a/b",
            "a b",
            "[::1]]",
            "[:::]",
            "[1:2:3:4:5:6:7:8:9]",
        ] {
            assert!(!valid_host(host), "{host}");
        }
        assert!(!valid_host(&"a".repeat(254)));
    }

    #[test]
    fn switching_a_site_answers_what_holds_now() {
        let filter = FilterShared::default();
        // Off, and on again.
        assert!(!switch_site_protection(&filter, "news.example", false));
        assert!(switch_site_protection(&filter, "news.example", true));
        // A subdomain of a site switched off as a whole stays off.
        assert!(!switch_site_protection(&filter, "example.com", false));
        assert!(!switch_site_protection(&filter, "shop.example.com", true));
        assert!(!filter.protects("shop.example.com"));
        // An IPv6 address, under the name the filter looks its pages up by.
        assert!(!switch_site_protection(&filter, "[::1]", false));
        assert!(!filter.protects("[::1]"));
        assert!(switch_site_protection(&filter, "[::1]", true));
        // With blocking off everywhere, nothing is protected.
        filter.set_enabled(false);
        assert!(!switch_site_protection(&filter, "news.example", true));
    }

    #[test]
    fn valid_host_accepts_253_byte_domain_and_rejects_control_chars() {
        let label = "a".repeat(60);
        let exact = format!("{label}.{label}.{label}.{label}.abcd");
        assert_eq!(exact.len(), 248);
        assert!(valid_host(&exact));
        let max = format!("{}{}", exact, "z".repeat(253 - exact.len()));
        assert_eq!(max.len(), 253);
        assert!(valid_host(&max));
        assert!(!valid_host("example.com\n"));
        assert!(!valid_host("example.com\0"));
        assert!(!valid_host("example.com\t"));
    }
}
