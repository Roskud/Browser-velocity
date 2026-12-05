//! A tab's cookies on Servo, for the browser's privacy commands (a site's
//! cookies cleared), its import from another browser (cookies put in, and
//! read back) and the self-test. Servo keeps cookies in its network layer;
//! these go through its site data manager.
//!
//! A cookie of a domain and its subdomains comes with its domain, one of a
//! single host without (engines/patches/servo-net, item 7): its host is the
//! one of the address it was read for. Only the ordinary (not private)
//! store is read or written here.

use cookie::time::OffsetDateTime;
use cookie::{Cookie, SameSite};
use servo::{CookieSource, Servo, StorageType};
use url::Url;
use velocity_browser::migration::SameSite as Same;
use velocity_browser::webview::host::StoredCookie;

/// The address a cookie belongs to: its domain (without the dot that makes
/// it every subdomain's), its path, https if it is sent only over it.
pub fn address_of(domain: &str, path: &str, secure: bool) -> Option<Url> {
    let host = domain.trim_start_matches('.');
    if host.is_empty() {
        return None;
    }
    let path = if path.starts_with('/') { path } else { "/" };
    let scheme = if secure { "https" } else { "http" };
    Url::parse(&format!("{scheme}://{host}{path}")).ok()
}

/// A cookie, and the host of the address it was read for (the host of a
/// cookie that has no domain).
pub type Read = (Cookie<'static>, String);

/// The cookies Servo would send to `url` (those for scripts as well).
pub fn for_address(servo: &Servo, url: Url) -> Vec<Read> {
    let host = url.host_str().unwrap_or_default().to_string();
    servo
        .site_data_manager()
        .cookies_for_url(url, CookieSource::HTTP)
        .into_iter()
        .map(|cookie| (cookie, host.clone()))
        .collect()
}

/// A cookie with its domain written in: its host's for a cookie of one
/// host (as the browser's privacy commands read a cookie).
pub fn with_domain((mut cookie, host): Read) -> Cookie<'static> {
    if cookie.domain().is_none() {
        cookie.set_domain(host);
    }
    cookie
}

/// Every cookie of the ordinary store (engines/patches/servo, item 2).
pub fn all(servo: &Servo) -> Vec<Read> {
    servo
        .site_data_manager()
        .velocity_all_cookies()
        .into_iter()
        .map(|(mut cookie, host_only)| {
            let host = cookie.domain().unwrap_or_default().to_string();
            // As a cookie read for an address comes: one of a single host
            // without a domain, its host beside it.
            if host_only {
                cookie.unset_domain();
            }
            (cookie, host)
        })
        .collect()
}

/// Removes `cookie` (its domain written in) from the ordinary store: it is
/// set again, expired - Servo keeps one cookie of a name, domain and path,
/// whether it is its host's alone or not.
pub fn delete(servo: &Servo, cookie: &Cookie<'_>) {
    let Some(url) = address_of(
        cookie.domain().unwrap_or_default(),
        cookie.path().unwrap_or("/"),
        cookie.secure().unwrap_or(false),
    ) else {
        return;
    };
    let mut gone = cookie.clone().into_owned();
    gone.make_removal();
    servo
        .site_data_manager()
        .set_cookie_for_url(url, gone, None);
}

/// Puts cookies another browser had into the ordinary store: how many were
/// taken, how many refused (no address to put them at).
pub fn add(servo: &Servo, cookies: &[velocity_browser::migration::Cookie]) -> (usize, usize) {
    let (mut added, mut refused) = (0, 0);
    for imported in cookies {
        let Some(url) = address_of(&imported.host, &imported.path, imported.secure) else {
            refused += 1;
            continue;
        };
        let mut cookie = Cookie::build((imported.name.clone(), imported.value.clone()))
            .path(if imported.path.starts_with('/') {
                imported.path.clone()
            } else {
                "/".into()
            })
            .secure(imported.secure)
            .http_only(imported.http_only)
            .same_site(match imported.same_site {
                Same::Strict => SameSite::Strict,
                // "None" only on a cookie sent over https, as browsers take it.
                Same::None if imported.secure => SameSite::None,
                _ => SameSite::Lax,
            })
            .build();
        // A cookie of every subdomain keeps its domain; one of a single
        // host has none, as it was set.
        if imported.host.starts_with('.') {
            cookie.set_domain(imported.host.trim_start_matches('.').to_string());
        }
        if let Some(expires) = imported
            .expires_unix_s
            .and_then(|seconds| OffsetDateTime::from_unix_timestamp(seconds).ok())
        {
            cookie.set_expires(expires);
        }
        servo
            .site_data_manager()
            .set_cookie_for_url(url, cookie, None);
        added += 1;
    }
    (added, refused)
}

/// A cookie as the browser keeps the record of one.
pub fn stored((cookie, host): &Read) -> StoredCookie {
    let expires = cookie
        .expires_datetime()
        .map(OffsetDateTime::unix_timestamp);
    StoredCookie {
        name: cookie.name().to_string(),
        value: cookie.value().to_string(),
        // As WebView2 gives it: a leading dot for a cookie of the domain and
        // its subdomains, the bare host for one of that host alone.
        domain: match cookie.domain() {
            Some(domain) => format!(".{domain}"),
            None => host.clone(),
        },
        path: cookie.path().unwrap_or("/").to_string(),
        expires_unix_s: expires,
        is_session: expires.is_none(),
        secure: cookie.secure().unwrap_or(false),
        http_only: cookie.http_only().unwrap_or(false),
        same_site: match cookie.same_site() {
            Some(SameSite::Strict) => Same::Strict,
            Some(SameSite::None) => Same::None,
            _ => Same::Lax,
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cookie_is_at_its_domain_s_address() {
        assert_eq!(
            address_of(".example.com", "/a", true).unwrap().as_str(),
            "https://example.com/a"
        );
        assert_eq!(
            address_of("www.example.com", "", false).unwrap().as_str(),
            "http://www.example.com/"
        );
        assert!(address_of(".", "/", false).is_none());
    }

    #[test]
    fn a_stored_cookie_is_written_as_webview2_gives_it() {
        let cookie = Cookie::build(("id", "1"))
            .domain("example.com")
            .path("/")
            .secure(true)
            .http_only(true)
            .same_site(SameSite::Strict)
            .build();
        let domain = stored(&(cookie.clone(), "www.example.com".into()));
        assert_eq!(domain.domain, ".example.com");
        assert!(domain.is_session && domain.secure && domain.http_only);
        assert_eq!(domain.same_site, Same::Strict);
        // One of a single host has no domain: the host it was read for.
        let mut one_host = cookie;
        one_host.unset_domain();
        let read = (one_host, "www.example.com".to_string());
        assert_eq!(stored(&read).domain, "www.example.com");
        assert_eq!(with_domain(read).domain(), Some("www.example.com"));
    }
}
