//! Engine-independent address publication and navigation attribution.
use crate::security::attribution::NavKind;

pub fn navigation_kind(back_forward: bool, reload: bool) -> NavKind {
    if back_forward {
        NavKind::BackOrForward
    } else if reload {
        NavKind::Reload
    } else {
        NavKind::NewDocument
    }
}

/// Never turn a blocked pre-commit navigation into a replacement error page.
pub fn failure_status(refused: bool, code: i32) -> i32 {
    if refused && matches!(code, -20 | -3) {
        super::errors::web_error_status::OPERATION_CANCELED
    } else {
        super::errors::web_error_status_of_net_error(code)
    }
}

/// Allow address-bar updates when idle, or for same-origin SPA history
/// changes (`pushState`/`replaceState`) while subresources/beacons keep
/// `loading == true`. Cross-origin pre-commit navigations still wait for
/// `Committed`.
pub fn should_emit_address_change(loading: bool, current: &str, next: &str) -> bool {
    if current == next {
        return false;
    }
    if !loading {
        return true;
    }
    let cur_origin = crate::navigation::origin_of(current);
    cur_origin.is_some() && cur_origin == crate::navigation::origin_of(next)
}

/// The lowercase host of an address, borrowing directly from `url` for the
/// common canonical HTTP(S)/WS(S)/FTP domain case and falling back to full
/// WHATWG URL parsing for IP literals, credentials, non-ASCII/IDN, or unusual
/// syntax.
pub fn resource_host(url: &str) -> Option<std::borrow::Cow<'_, str>> {
    let rest = ["https://", "http://", "wss://", "ws://", "ftp://"]
        .iter()
        .find_map(|prefix| {
            let head = url.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| &url[prefix.len()..])
        });
    if let Some(rest) = rest {
        let end = rest
            .bytes()
            .position(|b| matches!(b, b'/' | b'?' | b'#'))
            .unwrap_or(rest.len());
        let authority = &rest[..end];
        if !authority.is_empty()
            && authority
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
        {
            let host = match authority.split_once(':') {
                Some((h, port)) => (!port.is_empty()
                    && port.bytes().all(|b| b.is_ascii_digit())
                    && port.parse::<u16>().is_ok())
                .then_some(h),
                None => Some(authority),
            };
            if let Some(host) = host.filter(|h| !h.is_empty()) {
                let last_label = host.trim_end_matches('.').rsplit('.').next().unwrap_or("");
                let domain_like = !last_label.is_empty()
                    && last_label.as_bytes()[0].is_ascii_alphabetic()
                    && !host.contains("..")
                    && !host
                        .as_bytes()
                        .windows(4)
                        .any(|w| w.eq_ignore_ascii_case(b"xn--"));
                if domain_like {
                    return if host.bytes().any(|b| b.is_ascii_uppercase()) {
                        Some(std::borrow::Cow::Owned(host.to_ascii_lowercase()))
                    } else {
                        Some(std::borrow::Cow::Borrowed(host))
                    };
                }
            }
        }
    }
    url::Url::parse(url).ok().and_then(|url| {
        url.host_str()
            .map(|host| std::borrow::Cow::Owned(host.to_ascii_lowercase()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn address_publication_waits_for_cross_origin_commits() {
        let current = "https://example.org/a";
        assert!(should_emit_address_change(
            true,
            current,
            "https://example.org/b"
        ));
        assert!(!should_emit_address_change(
            true,
            current,
            "https://other.org/"
        ));
        assert!(!should_emit_address_change(false, current, current));
        assert!(matches!(
            navigation_kind(true, true),
            NavKind::BackOrForward
        ));
        assert!(matches!(navigation_kind(false, true), NavKind::Reload));
        assert_eq!(
            failure_status(true, -20),
            crate::navigation::errors::web_error_status::OPERATION_CANCELED
        );
        assert_eq!(failure_status(true, -105), failure_status(false, -105));
    }

    #[test]
    fn resources_borrow_canonical_domains_and_parse_credentials() {
        assert!(matches!(
            resource_host("https://cdn.example.org:443/a"),
            Some(std::borrow::Cow::Borrowed("cdn.example.org"))
        ));
        assert_eq!(
            resource_host("https://cdn.example.org@OTHER.org/a").as_deref(),
            Some("other.org")
        );
        assert!(resource_host("https://example.org:+443").is_none());
    }
}
