//! Navigation logic that does not depend on a WebView: interpreting what the
//! user typed, search engines, internal (`velocity://`) pages, URL display
//! rules and navigation error classification.

pub mod errors;
pub mod internal;
pub mod omnibox;
pub mod search;
mod tld_data;

pub use errors::{classify_web_error, NavError, NavErrorKind};
pub use internal::{InternalPage, OriginKind, UrlFlavor, INTERNAL_PROTOCOL, UI_PROTOCOL};
pub use omnibox::{resolve_input, BlockReason, NavTarget, ResolveOptions};
pub use search::{SearchEngine, BUILTIN_ENGINES};

use serde::Serialize;

/// Is `tld` (ASCII, any case) a delegated top-level domain?
pub fn is_known_tld(tld: &str) -> bool {
    let lower = tld.to_ascii_lowercase();
    tld_data::TLDS.binary_search(&lower.as_str()).is_ok()
}

/// What the address bar should say about the connection to the current page.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Security {
    /// HTTPS with a certificate WebView2 accepted.
    Secure,
    /// Plain HTTP.
    Insecure,
    /// HTTPS, but the user chose to proceed past a certificate error.
    CertificateError,
    /// One of the browser's own pages.
    Internal,
    /// A local file.
    Local,
    /// Nothing meaningful to say (blank page, view-source, ...).
    Neutral,
}

/// A URL prepared for display in the address bar.
#[derive(Serialize, Clone, Debug, PartialEq, Eq)]
pub struct DisplayUrl {
    /// The complete URL, shown while editing.
    pub full: String,
    /// The elided form shown while the address bar is not focused.
    pub short: String,
    /// Byte range of the host inside `short` (for emphasis).
    pub host_start: usize,
    pub host_end: usize,
    pub security: Security,
}

/// Builds the display form of `url` (a *display* URL: internal pages are
/// already in `velocity://` form).
pub fn display_url(url: &str) -> DisplayUrl {
    let neutral = |text: &str, security: Security| DisplayUrl {
        full: text.to_string(),
        short: text.to_string(),
        host_start: 0,
        host_end: 0,
        security,
    };
    if url.is_empty() || url == "about:blank" {
        return neutral("", Security::Neutral);
    }
    if url.starts_with("velocity://") {
        if url == "velocity://newtab" {
            // The new tab page shows an empty, ready-to-type address bar.
            return neutral("", Security::Internal);
        }
        let mut display = neutral(url, Security::Internal);
        let prefix = "velocity://".len();
        display.host_end = url[prefix..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |i| i + prefix);
        return display;
    }
    let Ok(parsed) = url::Url::parse(url) else {
        return neutral(url, Security::Neutral);
    };
    let security = match parsed.scheme() {
        "https" => Security::Secure,
        "http" => Security::Insecure,
        "file" => Security::Local,
        _ => Security::Neutral,
    };
    let Some(host) = parsed.host_str() else {
        return neutral(url, security);
    };
    if !matches!(parsed.scheme(), "http" | "https") {
        return neutral(url, security);
    }
    let shown_host = display_host(host);
    let mut short = String::with_capacity(url.len());
    let host_start = 0;
    short.push_str(&shown_host);
    if let Some(port) = parsed.port() {
        short.push(':');
        short.push_str(&port.to_string());
    }
    let host_end = short.len();
    let path = parsed.path();
    if path != "/" || parsed.query().is_some() || parsed.fragment().is_some() {
        short.push_str(path);
    }
    if let Some(query) = parsed.query() {
        short.push('?');
        short.push_str(query);
    }
    if let Some(fragment) = parsed.fragment() {
        short.push('#');
        short.push_str(fragment);
    }
    DisplayUrl {
        full: url.to_string(),
        short,
        host_start,
        host_end,
        security,
    }
}

/// Unicode script classes that matter for the IDN display decision.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Script {
    Latin,
    Cyrillic,
    Greek,
    Han,
    Kana,
    Hangul,
    Arabic,
    Hebrew,
    Thai,
    Devanagari,
    Other,
}

fn script_of(c: char) -> Option<Script> {
    // Digits and hyphen are script-neutral.
    if c.is_ascii_digit() || c == '-' {
        return None;
    }
    Some(match c as u32 {
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F => Script::Latin,
        0x370..=0x3FF | 0x1F00..=0x1FFF => Script::Greek,
        0x400..=0x52F => Script::Cyrillic,
        0x590..=0x5FF => Script::Hebrew,
        0x600..=0x6FF | 0x750..=0x77F => Script::Arabic,
        0x900..=0x97F => Script::Devanagari,
        0xE00..=0xE7F => Script::Thai,
        0x3040..=0x30FF => Script::Kana,
        0x4E00..=0x9FFF | 0x3400..=0x4DBF => Script::Han,
        0xAC00..=0xD7AF | 0x1100..=0x11FF => Script::Hangul,
        _ => Script::Other,
    })
}

/// Decides how a (punycode/ASCII) host is shown to the user.
///
/// Internationalized names are only shown in Unicode when doing so cannot be
/// used to imitate another site:
/// * every label uses a single script (Han + Kana may mix, as in Japanese),
/// * no characters outside the scripts we can classify, and
/// * a label made of Latin-lookalike scripts (Cyrillic, Greek) is only shown
///   in Unicode when the top-level domain itself is in that script
///   (`пример.рф` yes, `аррӏе.com` no).
///
/// Everything else stays in its unambiguous punycode form.
pub fn display_host(ascii_host: &str) -> String {
    if !ascii_host.contains("xn--") {
        return ascii_host.to_string();
    }
    let (unicode, result) = idna::domain_to_unicode(ascii_host);
    if result.is_err() {
        return ascii_host.to_string();
    }
    let labels: Vec<&str> = unicode.trim_end_matches('.').split('.').collect();
    let Some(tld) = labels.last() else {
        return ascii_host.to_string();
    };
    let tld_script = tld.chars().find_map(script_of);
    for label in &labels {
        let mut seen: Option<Script> = None;
        for c in label.chars() {
            let Some(script) = script_of(c) else { continue };
            if script == Script::Other {
                return ascii_host.to_string();
            }
            match seen {
                None => seen = Some(script),
                Some(prev) if prev == script => {}
                Some(Script::Han) if script == Script::Kana => {}
                Some(Script::Kana) if script == Script::Han => {}
                Some(_) => return ascii_host.to_string(),
            }
        }
        if matches!(seen, Some(Script::Cyrillic) | Some(Script::Greek)) && seen != tld_script {
            return ascii_host.to_string();
        }
    }
    unicode
}

/// Host of an http(s) URL, lower-cased, without port. Empty if none.
pub fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default()
}

/// Scheme + host + port of an http(s) URL (`https://example.com:8443`).
pub fn origin_of(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return None;
    }
    let host = parsed.host_str()?;
    Some(match parsed.port() {
        Some(port) => format!("{}://{}:{}", parsed.scheme(), host, port),
        None => format!("{}://{}", parsed.scheme(), host),
    })
}

/// Title to show for a tab that has not reported one yet.
pub fn fallback_title(url: &str) -> String {
    if url.is_empty() || url == "about:blank" {
        return String::new();
    }
    if let Some(page) = internal::parse_display(url).map(|(page, _)| page) {
        return page.default_title().to_string();
    }
    let short = display_url(url).short;
    if short.is_empty() {
        url.to_string()
    } else {
        short
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tld_lookup() {
        assert!(is_known_tld("com"));
        assert!(is_known_tld("RU"));
        assert!(is_known_tld("xn--p1ai")); // .рф
        assert!(is_known_tld("dev"));
        assert!(!is_known_tld("txt"));
        assert!(!is_known_tld("js"));
        assert!(!is_known_tld("local"));
        assert!(!is_known_tld(""));
    }

    #[test]
    fn tld_table_is_sorted_and_lowercase() {
        for pair in tld_data::TLDS.windows(2) {
            assert!(pair[0] < pair[1], "{} !< {}", pair[0], pair[1]);
        }
        assert!(tld_data::TLDS.iter().all(|t| t
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-')));
    }

    #[test]
    fn display_of_https_url() {
        let d = display_url("https://www.example.com/path?q=1#frag");
        assert_eq!(d.short, "www.example.com/path?q=1#frag");
        assert_eq!(&d.short[d.host_start..d.host_end], "www.example.com");
        assert_eq!(d.security, Security::Secure);
        assert_eq!(d.full, "https://www.example.com/path?q=1#frag");
    }

    #[test]
    fn display_of_root_and_port() {
        assert_eq!(display_url("https://example.com/").short, "example.com");
        let d = display_url("http://localhost:8080/");
        assert_eq!(d.short, "localhost:8080");
        assert_eq!(d.security, Security::Insecure);
        assert_eq!(&d.short[d.host_start..d.host_end], "localhost:8080");
    }

    #[test]
    fn display_of_internal_and_blank() {
        assert_eq!(display_url("velocity://newtab").short, "");
        let d = display_url("velocity://settings/privacy");
        assert_eq!(d.short, "velocity://settings/privacy");
        assert_eq!(d.security, Security::Internal);
        assert_eq!(&d.short[d.host_start..d.host_end], "velocity://settings");
        assert_eq!(display_url("about:blank").short, "");
        assert_eq!(display_url("file:///C:/a.txt").security, Security::Local);
    }

    #[test]
    fn idn_policy() {
        // Cyrillic name under a Cyrillic TLD: readable.
        assert_eq!(display_host("xn--e1afmkfd.xn--p1ai"), "пример.рф");
        // All-Cyrillic lookalike of a Latin brand under .com stays punycode.
        assert_eq!(display_host("xn--80ak6aa92e.com"), "xn--80ak6aa92e.com");
        // Mixed Latin + Cyrillic in one label stays punycode.
        let mixed = idna::domain_to_ascii("exаmple.com").unwrap(); // Cyrillic 'а'
        assert!(mixed.starts_with("xn--"));
        assert_eq!(display_host(&mixed), mixed);
        // Latin with diacritics is fine.
        let german = idna::domain_to_ascii("münchen.de").unwrap();
        assert_eq!(display_host(&german), "münchen.de");
        // CJK is fine.
        let cjk = idna::domain_to_ascii("例え.jp").unwrap();
        assert_eq!(display_host(&cjk), "例え.jp");
        // Plain ASCII is untouched.
        assert_eq!(display_host("example.com"), "example.com");
    }

    #[test]
    fn display_url_applies_idn_policy() {
        let d = display_url("https://xn--80ak6aa92e.com/login");
        assert_eq!(d.short, "xn--80ak6aa92e.com/login");
        let d = display_url("https://xn--e1afmkfd.xn--p1ai/");
        assert_eq!(d.short, "пример.рф");
    }

    #[test]
    fn origin_and_host() {
        assert_eq!(host_of("https://Example.COM:8443/x"), "example.com");
        assert_eq!(host_of("about:blank"), "");
        assert_eq!(
            origin_of("https://example.com:8443/x").as_deref(),
            Some("https://example.com:8443")
        );
        assert_eq!(
            origin_of("https://example.com/").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(origin_of("file:///x"), None);
    }

    #[test]
    fn fallback_titles() {
        assert_eq!(fallback_title("https://example.com/a"), "example.com/a");
        assert_eq!(fallback_title("velocity://settings"), "Settings");
        assert_eq!(fallback_title(""), "");
    }
}
