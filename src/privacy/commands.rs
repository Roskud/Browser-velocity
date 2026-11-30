//! IPC commands of the privacy features.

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
        return !address.is_empty() && address.bytes().all(|b| b.is_ascii_hexdigit() || b == b':');
    }
    host.bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"-._:".contains(&b))
}

/// Switches blocking on or off for the pages of `host`, and says whether
/// they are protected now: a site switched on stays off while a domain it
/// belongs to is switched off, and nothing is protected with blocking off.
fn switch_site_protection(filter: &super::FilterShared, host: &str, protect: bool) -> bool {
    filter.set_site_protection(host, protect);
    filter.protects(host)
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
            let url = tab.map(|t| t.url.clone()).unwrap_or_default();
            let display = navigation::display_url(&url);
            // Only a web page has a site to protect or to clear. One of the
            // browser's own pages has none ("history" is not a host).
            let host = if navigation::is_web_url(&url) {
                navigation::host_of(&url)
            } else {
                String::new()
            };
            Some(Ok(json!({
                "host": host,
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
            let custom_rules = core.custom_rules.clone();
            let blocked = core.metrics.counters();
            let summary = json!({
                "adblock_enabled": core.settings.adblock_enabled,
                "tracking_prevention": core.settings.tracking_prevention,
                "webrtc_policy": core.settings.webrtc_policy,
                "block_notification_requests": core.settings.block_notification_requests,
                "clear_on_exit": core.settings.clear_on_exit,
                "filter": {
                    "builtin": super::filter::BUILTIN_BLOCKLIST.len(),
                    "total": filter.len(),
                    "custom_rules": custom_rules,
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
                    "kill_switch": core.settings.proxy_kill_switch
                        && core.settings.proxy_mode.is_proxied(),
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
            });
            core.db_reply(responder, move |conn| {
                let mut summary = summary;
                let sites: Vec<String> = conn
                    .prepare(
                        "SELECT host FROM site_settings WHERE key = ?1 AND value = 'off' ORDER BY host",
                    )?
                    .query_map([SITE_PROTECTION_KEY], |row| row.get(0))?
                    .collect::<rusqlite::Result<_>>()?;
                summary["sites_off"] = json!(sites);
                summary["permissions"] = json!(permissions::list(conn)?);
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
            // Open tabs only watch the hosts that were listed when they were
            // created; show them the new ones.
            let added: Vec<String> = core
                .filter
                .current()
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
                "total": core.filter.current().len(),
            })))
        }
        "privacy.permission_remove" => {
            #[derive(Deserialize)]
            struct Remove {
                origin: String,
                #[serde(default)]
                kind: Option<String>,
            }
            let remove = parse!(Remove);
            core.forget_permission(&remove.origin, remove.kind.as_deref());
            core.db_reply(responder, move |conn| {
                match &remove.kind {
                    Some(kind) => permissions::remove(conn, &remove.origin, kind)?,
                    None => {
                        permissions::remove_origin(conn, &remove.origin)?;
                    }
                }
                Ok(Value::Null)
            });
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
            if clear.history {
                core.metrics.clear_navigations();
                core.queue(crate::app::shell::state::AppAction::HistoryCleared);
            }
            let (history, downloads) = (clear.history, clear.downloads);
            if downloads {
                core.queue(crate::app::shell::state::AppAction::DownloadsChanged);
            }
            // The browser's own records first (off the UI thread), then the
            // data the engine holds.
            core.db.execute("clear browsing records", move |conn| {
                if history {
                    crate::history::clear(conn)?;
                }
                if downloads {
                    crate::downloads::clear_finished(conn)?;
                }
                Ok(())
            });
            if !clear.engine.any() && !clear.proxy_stores {
                return Some(Ok(json!({ "cleared": true })));
            }
            // The engine's data lives in several stores, possibly shown in
            // other windows: the application clears them all.
            let window = win.id();
            let (kinds, stores) = (clear.engine, clear.proxy_stores);
            core.post(move |app| app.clear_engine_data(window, kinds, stores, responder));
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
    use super::{dns_path, switch_site_protection, valid_host};
    use crate::{privacy::FilterShared, proxy::config::ProxyMode};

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
}
