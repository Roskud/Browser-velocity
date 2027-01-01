//! Navigation logic that does not depend on a WebView: interpreting what the
//! user typed, search engines, internal (`velocity://`) pages, URL display
//! rules and navigation error classification.

pub mod errors;
pub mod internal;
pub mod omnibox;
pub mod policy;
pub mod search;
mod tld_data;

pub use errors::{classify_web_error, NavError, NavErrorKind};
pub use internal::{InternalPage, OriginKind, UrlFlavor, INTERNAL_PROTOCOL, UI_PROTOCOL};
pub use omnibox::{
    https_attempt_falls_back, https_first, resolve_input, BlockReason, NavTarget, ResolveOptions,
};
pub use search::{SearchEngine, BUILTIN_ENGINES};

use serde::Serialize;

/// Is `tld` (ASCII, any case) a delegated top-level domain?
pub fn is_known_tld(tld: &str) -> bool {
    if tld.bytes().any(|b| b.is_ascii_uppercase()) {
        let lower = tld.to_ascii_lowercase();
        tld_data::TLDS.binary_search(&lower.as_str()).is_ok()
    } else {
        tld_data::TLDS.binary_search(&tld).is_ok()
    }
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
    /// Range of the host inside `short` (for emphasis), in UTF-16 code
    /// units: the toolbar's script indexes its strings by them, and a host
    /// shown in Unicode (`пример.рф`) is longer in UTF-8 bytes.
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
        let end = url[prefix..]
            .find(['/', '?', '#'])
            .map_or(url.len(), |i| i + prefix);
        display.host_end = utf16_len(&url[..end]);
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
    let shown_host = display_host_cow(host);
    let mut short = String::with_capacity(url.len());
    let host_start = 0;
    short.push_str(&shown_host);
    if let Some(port) = parsed.port() {
        use std::fmt::Write;
        let _ = write!(short, ":{port}");
    }
    let host_end = utf16_len(&short);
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

/// Length of `text` in UTF-16 code units, the unit of `DisplayUrl`'s range.
fn utf16_len(text: &str) -> usize {
    text.encode_utf16().count()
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
        // Latin-1 Supplement and Extended-A/B/Additional: every codepoint
        // here is a visibly-marked letter (Vietnamese's precomposed
        // vowel+tone-mark letters among them, U+1E00-U+1EFF), the same
        // kind the eye already catches for "münchen.de"/"bucurești.ro".
        0x41..=0x5A | 0x61..=0x7A | 0xC0..=0x24F | 0x1E00..=0x1EFF => Script::Latin,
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

/// Latin letters drawn like another, plain letter of the alphabet. A name in
/// which one stands for its ASCII twin (`faceƅook.com`, `ǀinkedin.com`,
/// `lınkedin.com`) is all in one script, so nothing but the letter itself
/// could give it away. Letters whose mark the eye sees (ü, é, ș) are not
/// among them. (The names have been lower-cased by now: only lower case.)
fn imitates_plain_letter(c: char) -> bool {
    matches!(
        c as u32,
        // ı (dotless i) and ĸ (kra); ħ, ŋ and ŧ, whose stroke or tail reads
        // as part of h, n and t.
        0x127 | 0x131 | 0x138 | 0x14B | 0x167
        // Latin Extended-B: letters with hooks, tails and bars (ƅ ƒ ƙ ƚ ƭ ȵ
        // ȷ ...) and the click letters ǀ ǁ ǂ ǃ. Only Romanian's letters with
        // a comma below (ș, ț) are kept.
        | 0x180..=0x217 | 0x21C..=0x24F
    )
}

/// Icelandic ð and þ, read as d and p (or b) anywhere but in Icelandic
/// names, as Edge decides too.
fn is_icelandic_letter(c: char) -> bool {
    matches!(c, 'ð' | 'þ')
}

/// Decides how a (punycode/ASCII) host is shown to the user.
///
/// Internationalized names are only shown in Unicode when doing so cannot be
/// used to imitate another site:
/// * every label uses a single script (Han + Kana may mix, as in Japanese),
/// * no characters outside the scripts we can classify,
/// * no Latin letter drawn like a plain one ([`imitates_plain_letter`]; ð
///   and þ only under `.is`), and
/// * a label made of Latin-lookalike scripts (Cyrillic, Greek) is only shown
///   in Unicode when the top-level domain itself is in that script
///   (`пример.рф` yes, `аррӏе.com` no).
///
/// Everything else stays in its unambiguous punycode form. Every place that
/// names a site to the user - the address bar, a permission or pop-up bar -
/// names it through here, so all of them say the same.
fn display_host_cow(ascii_host: &str) -> std::borrow::Cow<'_, str> {
    if !ascii_host.contains("xn--") {
        return std::borrow::Cow::Borrowed(ascii_host);
    }
    let (unicode, result) = idna::domain_to_unicode(ascii_host);
    if result.is_err() {
        return std::borrow::Cow::Borrowed(ascii_host);
    }
    let trimmed = unicode.trim_end_matches('.');
    let Some(tld) = trimmed.rsplit('.').next().filter(|t| !t.is_empty()) else {
        return std::borrow::Cow::Borrowed(ascii_host);
    };
    let tld_script = tld.chars().find_map(script_of);
    let icelandic = tld == "is";
    for label in trimmed.split('.') {
        let mut seen: Option<Script> = None;
        for c in label.chars() {
            if imitates_plain_letter(c) || (is_icelandic_letter(c) && !icelandic) {
                return std::borrow::Cow::Borrowed(ascii_host);
            }
            let Some(script) = script_of(c) else { continue };
            if script == Script::Other {
                return std::borrow::Cow::Borrowed(ascii_host);
            }
            match seen {
                None => seen = Some(script),
                Some(prev) if prev == script => {}
                Some(Script::Han) if script == Script::Kana => {}
                Some(Script::Kana) if script == Script::Han => {}
                Some(_) => return std::borrow::Cow::Borrowed(ascii_host),
            }
        }
        if matches!(seen, Some(Script::Cyrillic) | Some(Script::Greek)) && seen != tld_script {
            return std::borrow::Cow::Borrowed(ascii_host);
        }
    }
    std::borrow::Cow::Owned(unicode)
}

pub fn display_host(ascii_host: &str) -> String {
    display_host_cow(ascii_host).into_owned()
}

/// Host of an http(s) URL, lower-cased, without port. Empty if none.
pub fn host_of(url: &str) -> String {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.host_str().map(|h| h.to_ascii_lowercase()))
        .unwrap_or_default()
}

/// A site as the address bar names it, for the user to read: the host as
/// [`display_host`] shows it, and the port only when it is not the scheme's
/// own; no scheme. Empty for an address without a host.
pub fn display_site(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else {
        return String::new();
    };
    let Some(host) = parsed.host_str() else {
        return String::new();
    };
    let host = display_host_cow(host);
    match parsed.port() {
        Some(port) => format!("{host}:{port}"),
        None => host.into_owned(),
    }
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

/// Is `url` an ordinary web address: `http` or `https`, with a host, and not
/// one of the hosts reserved for the browser's own documents?
pub fn is_web_url(url: &str) -> bool {
    parse_web_url(url).is_some()
}

/// Return the same parsed address used for the reserved-origin check.
pub(crate) fn parse_web_url(url: &str) -> Option<url::Url> {
    let parsed = url::Url::parse(url).ok()?;
    (matches!(parsed.scheme(), "http" | "https")
        && parsed.host_str().is_some_and(|host| !host.is_empty())
        && !internal::is_reserved_origin(&parsed))
    .then_some(parsed)
}

/// Is `url` a `file:` URL naming a file on this computer?
///
/// A file URL can also name a network share (`\\server\share`). Opening one
/// makes Windows connect to that server by itself - past any proxy, and
/// offering the user's credentials to it - so such URLs are not local files.
///
/// Two readers have to agree that the URL is local: the URL standard (a host
/// means a share) and Chromium on Windows, which reads the same text its own
/// way: unless a drive letter follows, anything but exactly three slashes
/// after `file:` is a share, and a path that turns into `\\...` once its
/// percent-escapes are decoded is one too.
pub fn is_local_file_url(url: &str) -> bool {
    let Ok(parsed) = url::Url::parse(url) else {
        return false;
    };
    if parsed.scheme() != "file" || parsed.host_str().is_some_and(|host| !host.is_empty()) {
        return false;
    }
    let is_separator = |c: char| c == '/' || c == '\\';
    if starts_with_escaped_separator(parsed.path().trim_start_matches(is_separator)) {
        return false;
    }
    // The text exactly as the engine is going to receive it.
    let Some(rest) = url
        .get(..5)
        .filter(|scheme| scheme.eq_ignore_ascii_case("file:"))
        .map(|_| &url[5..])
    else {
        return false;
    };
    let after = rest.trim_start_matches(is_separator);
    let slashes = rest.len() - after.len();
    if starts_with_escaped_separator(after) {
        return false;
    }
    begins_drive_spec(after) || slashes == 3
}

/// `C:` or `C|`, followed by a separator or nothing.
fn begins_drive_spec(text: &str) -> bool {
    let bytes = text.as_bytes();
    matches!(bytes, [letter, b':' | b'|', ..] if letter.is_ascii_alphabetic())
        && matches!(bytes.get(2), None | Some(b'/' | b'\\'))
}

/// Does `text` begin with a percent-escape of `/` or `\`?
fn starts_with_escaped_separator(text: &str) -> bool {
    let hex = |byte: u8| (byte as char).to_digit(16);
    match text.as_bytes() {
        [b'%', high, low, ..] => match (hex(*high), hex(*low)) {
            (Some(high), Some(low)) => matches!((high * 16 + low) as u8, b'/' | b'\\'),
            _ => false,
        },
        _ => false,
    }
}

/// May the browser load `display_url` into a tab on its own authority?
///
/// Everything the browser navigates to by itself - a typed address, a
/// bookmark, a restored session, a reopened or duplicated tab, a link opened
/// from a menu - passes through here just before it is loaded. Text that came
/// from a page (a link, a failed address) or from a file on disk (the saved
/// session) is therefore never loaded with the browser's rights unless it is
/// one of these:
///
/// * a page of the browser (`velocity://...`),
/// * a web address,
/// * the blank page,
/// * the source view of a web address,
/// * one of the few engine pages that are offered,
/// * a local file, when the user has turned file access on.
pub fn browser_may_load(display_url: &str, allow_file_urls: bool) -> bool {
    if internal::parse_display(display_url).is_some() || display_url == "about:blank" {
        return true;
    }
    if is_web_url(display_url) {
        return true;
    }
    if let Some(inner) = display_url.strip_prefix("view-source:") {
        return is_web_url(inner);
    }
    if let Some(page) = display_url.strip_prefix("chrome://") {
        return omnibox::ENGINE_PAGES.contains(&page);
    }
    allow_file_urls && is_local_file_url(display_url)
}

/// Title and address-bar security to show for a tab that has not reported a
/// title yet. Computes both from a single URL parse.
pub fn fallback_title_and_security(url: &str) -> (String, Security) {
    if url.is_empty() || url == "about:blank" {
        return (String::new(), Security::Neutral);
    }
    if let Some(page) = internal::parse_display(url).map(|(page, _)| page) {
        return (page.default_title().to_string(), Security::Internal);
    }
    let display = display_url(url);
    let title = if display.short.is_empty() {
        url.to_string()
    } else {
        display.short
    };
    (title, display.security)
}

/// Title to show for a tab that has not reported one yet.
pub fn fallback_title(url: &str) -> String {
    fallback_title_and_security(url).0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn web_url_classification_matches_the_reserved_origin_policy() {
        for url in [
            "https://velocity-ui.localhost./",
            "https://user@velocity-internal.localhost:8000/path",
            "https://velocity%2Dinternal.localhost/",
            "https://velocity-ui.localhost.evil/",
            "https://пример.рф/",
            "https://[::1]:8000",
            "file:///test",
            "  HTTP://EXAMPLE.COM/",
            "invalid",
            "velocity://history",
        ] {
            let previous = !internal::targets_reserved_origin(url)
                && url::Url::parse(url).is_ok_and(|parsed| {
                    matches!(parsed.scheme(), "http" | "https")
                        && parsed.host_str().is_some_and(|host| !host.is_empty())
                });
            assert_eq!(is_web_url(url), previous, "{url}");
        }
    }

    #[test]
    fn web_addresses() {
        for web in [
            "https://example.com/",
            "http://example.com:8080/a?b#c",
            "https://user:pass@example.com/",
            "http://127.0.0.1:3000/",
            "http://localhost/",
            "https://пример.рф/",
        ] {
            assert!(is_web_url(web), "{web}");
        }
        for other in [
            "",
            "example.com",
            "about:blank",
            "file:///C:/a.html",
            "data:text/html,x",
            "javascript:alert(1)",
            "blob:https://example.com/uuid",
            "view-source:https://example.com/",
            "ftp://example.com/",
            "https://",
            "velocity://settings",
            "https://velocity-internal.localhost/pages/settings.html",
            "https://x@velocity-internal.localhost./pages/settings.html",
            "https://velocity-ui.localhost/chrome.html",
            "velocity-internal://localhost/pages/settings.html",
        ] {
            assert!(!is_web_url(other), "{other}");
        }
    }

    #[test]
    fn local_files_and_network_shares() {
        for local in [
            "file:///C:/Users/me/page.html",
            "file:///c|/Users/me/page.html",
            "file:///home/me/page.html",
            "file:///C:/with%20space/%2Fnot-first.html",
            "FILE:///C:/page.html",
        ] {
            assert!(is_local_file_url(local), "{local}");
        }
        for remote in [
            "file://server/share/page.html",
            "file://192.168.1.10/c$/page.html",
            "file:////server/share/page.html",
            "file://///server/share/page.html",
            "file:///%2F%2Fserver/share/page.html",
            "file:///%2fserver/share",
            "file:///%5C%5Cserver%5Cshare",
            "file:///\\\\server\\share\\page.html",
            // Chromium on Windows: no drive letter and not three slashes.
            "file:/server/share/page.html",
            "file:server/share/page.html",
            "file://localhost/C:/page.html",
            "file:///%5C%5C.%5Cpipe%5Cname",
            " file:///C:/page.html",
            "https://example.com/file.html",
            "not a url",
        ] {
            assert!(!is_local_file_url(remote), "{remote}");
        }
    }

    #[test]
    fn what_the_browser_loads_on_its_own_authority() {
        for display in [
            "velocity://newtab",
            "velocity://settings/privacy",
            "about:blank",
            "https://example.com/a?b#c",
            "http://127.0.0.1:8080/",
            "view-source:https://example.com/",
            "chrome://gpu",
            "chrome://version",
            "chrome://components",
        ] {
            assert!(browser_may_load(display, false), "{display}");
        }
        assert!(browser_may_load("file:///C:/a.html", true));
        assert!(!browser_may_load("file:///C:/a.html", false));
        assert!(!browser_may_load("file://server/share/a.html", true));
        // Text that reached storage or a menu from a page must not be loaded
        // with the browser's rights.
        for display in [
            "",
            "data:text/html,<script>alert(1)</script>",
            "javascript:alert(1)",
            "blob:https://example.com/uuid",
            "edge://settings",
            "chrome://settings",
            "chrome://gpu/../settings",
            "edge://gpu",
            "devtools://devtools/bundled/inspector.html",
            "view-source:file:///C:/a.html",
            "view-source:https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-internal.localhost/pages/error.html?url=x",
            "https://velocity-internal.localhost./pages/settings.html",
            "https://user@velocity-ui.localhost/chrome.html",
            "velocity-internal://localhost/pages/settings.html",
            "velocity://nonexistent",
            "ms-msdt:/id x",
            "mailto:someone@example.com",
        ] {
            assert!(!browser_may_load(display, true), "{display}");
        }
    }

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

    /// The part of `short` the toolbar emphasizes, read the way its script
    /// reads the range: in UTF-16 code units.
    fn emphasized(d: &DisplayUrl) -> String {
        let units: Vec<u16> = d.short.encode_utf16().collect();
        String::from_utf16(&units[d.host_start..d.host_end]).unwrap()
    }

    #[test]
    fn display_of_https_url() {
        let d = display_url("https://www.example.com/path?q=1#frag");
        assert_eq!(d.short, "www.example.com/path?q=1#frag");
        assert_eq!(emphasized(&d), "www.example.com");
        assert_eq!(d.security, Security::Secure);
        assert_eq!(d.full, "https://www.example.com/path?q=1#frag");
    }

    #[test]
    fn display_of_root_and_port() {
        assert_eq!(display_url("https://example.com/").short, "example.com");
        let d = display_url("http://localhost:8080/");
        assert_eq!(d.short, "localhost:8080");
        assert_eq!(d.security, Security::Insecure);
        assert_eq!(emphasized(&d), "localhost:8080");
    }

    /// A host shown in Cyrillic letters takes two bytes a letter in UTF-8
    /// but one unit in the script's strings: the emphasis must end where
    /// the host does, not somewhere in the path.
    #[test]
    fn host_range_of_a_unicode_host_is_in_utf16_units() {
        let d = display_url("https://xn--e1afmkfd.xn--p1ai/catalog/item");
        assert_eq!(d.short, "пример.рф/catalog/item");
        assert_eq!((d.host_start, d.host_end), (0, 9));
        assert_eq!(emphasized(&d), "пример.рф");
        let d = display_url("https://xn--e1afmkfd.xn--p1ai:8443/catalog");
        assert_eq!(emphasized(&d), "пример.рф:8443");
        let german = idna::domain_to_ascii("münchen.de").unwrap();
        let d = display_url(&format!("https://{german}/stadtplan"));
        assert_eq!(d.short, "münchen.de/stadtplan");
        assert_eq!(emphasized(&d), "münchen.de");
        let d = display_url(&format!(
            "https://{}/",
            idna::domain_to_ascii("例え.jp").unwrap()
        ));
        assert_eq!(emphasized(&d), "例え.jp");
    }

    #[test]
    fn display_of_internal_and_blank() {
        assert_eq!(display_url("velocity://newtab").short, "");
        let d = display_url("velocity://settings/privacy");
        assert_eq!(d.short, "velocity://settings/privacy");
        assert_eq!(d.security, Security::Internal);
        assert_eq!(emphasized(&d), "velocity://settings");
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

    /// Latin letters drawn like a plain letter of the alphabet. A name made of
    /// ASCII letters and one of them is all one script, so only the letter
    /// itself can give it away: such names stay in their punycode form.
    #[test]
    fn latin_letters_that_imitate_plain_ones_stay_in_punycode() {
        for (host, imitated) in [
            ("xn--faceook-1yb.com", "faceƅook.com"),   // U+0185 for b
            ("xn--inkedin-fdc.com", "ǀinkedin.com"),   // U+01C0 for l
            ("xn--lnkedin-rfb.com", "lınkedin.com"),   // U+0131 for i
            ("xn--paypa-9tb.com", "paypaǀ.com"),       // U+01C0 for l
            ("xn--aspersky-lmb.com", "ĸaspersky.com"), // U+0138 for k
            ("xn--ava-gpb.com", "ȷava.com"),           // U+0237 for j
            ("xn--acebook-w1b.com", "ƒacebook.com"),   // U+0192 for f
            ("xn--witter-hlb.com", "ŧwitter.com"),     // U+0167 for t
            ("xn--otmail-o7a.com", "ħotmail.com"),     // U+0127 for h
            ("xn--etflix-vfb.com", "ŋetflix.com"),     // U+014B for n
            ("xn--aypal-vva.com", "þaypal.com"),       // U+00FE for p
            ("xn--ropbox-owa.com", "ðropbox.com"),     // U+00F0 for d
        ] {
            assert_eq!(idna::domain_to_unicode(host).0, imitated, "{host}");
            assert_eq!(display_host(host), host, "{imitated}");
            assert_eq!(
                display_host(&format!("login.{host}")),
                format!("login.{host}")
            );
        }
        // Letters with a mark the eye sees are shown as they are written.
        let german = idna::domain_to_ascii("münchen.de").unwrap();
        assert_eq!(display_host(&german), "münchen.de");
        let romanian = idna::domain_to_ascii("bucurești.ro").unwrap();
        assert_eq!(display_host(&romanian), "bucurești.ro");
        // Vietnamese's precomposed vowel+tone-mark letters (Latin Extended
        // Additional, U+1E00-U+1EFF) are visibly marked the same way.
        let vietnamese = idna::domain_to_ascii("việtnam.vn").unwrap();
        assert_eq!(display_host(&vietnamese), "việtnam.vn");
        assert_eq!(display_host("xn--e1afmkfd.xn--p1ai"), "пример.рф");
        // Icelandic letters are at home under Iceland's own domain.
        let icelandic = idna::domain_to_ascii("þjóð.is").unwrap();
        assert_eq!(display_host(&icelandic), "þjóð.is");
    }

    #[test]
    fn display_url_applies_idn_policy() {
        let d = display_url("https://xn--80ak6aa92e.com/login");
        assert_eq!(d.short, "xn--80ak6aa92e.com/login");
        let d = display_url("https://xn--e1afmkfd.xn--p1ai/");
        assert_eq!(d.short, "пример.рф");
    }

    #[test]
    fn a_site_is_named_as_in_the_address_bar() {
        // The origin a permission is remembered for, as the user reads it.
        assert_eq!(display_site("https://xn--e1afmkfd.xn--p1ai"), "пример.рф");
        assert_eq!(display_site("https://maps.example"), "maps.example");
        assert_eq!(display_site("https://Maps.Example:443/x?y"), "maps.example");
        assert_eq!(display_site("http://127.0.0.1:8080/page"), "127.0.0.1:8080");
        assert_eq!(
            display_site("https://xn--80ak6aa92e.com"),
            "xn--80ak6aa92e.com"
        );
        assert_eq!(display_site("about:blank"), "");
        assert_eq!(display_site(""), "");
        // A name that imitates another site's is named as the address bar
        // shows it: in punycode, there and here alike.
        for origin in [
            "https://xn--faceook-1yb.com",
            "https://xn--inkedin-fdc.com",
            "https://xn--lnkedin-rfb.com",
            "https://xn--paypa-9tb.com",
            "https://xn--aspersky-lmb.com:8443",
            "https://xn--80ak6aa92e.com",
            "https://xn--e1afmkfd.xn--p1ai",
            "https://xn--mnchen-3ya.de",
        ] {
            let bar = display_url(&format!("{origin}/"));
            assert_eq!(display_site(origin), emphasized(&bar), "{origin}");
        }
        assert_eq!(
            display_site("https://xn--faceook-1yb.com/login"),
            "xn--faceook-1yb.com"
        );
        assert_eq!(display_site("https://xn--mnchen-3ya.de"), "münchen.de");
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

    #[test]
    fn idn_edge_cases_uppercase_trailing_dot_and_greek() {
        // Uppercase ASCII punycode stays punycode (never decoded into a lookalike).
        assert_eq!(display_host("XN--80AK6AA92E.COM"), "XN--80AK6AA92E.COM");
        // Trailing dot still checks the TLD script correctly.
        assert_eq!(display_host("xn--e1afmkfd.xn--p1ai."), "пример.рф.");
        // Greek lookalike under .com stays punycode; Greek under Greek TLD is allowed.
        let greek_com = idna::domain_to_ascii("αpple.com").unwrap();
        assert_eq!(display_host(&greek_com), greek_com);
        let greek_only_com = idna::domain_to_ascii("αβγ.com").unwrap();
        assert_eq!(display_host(&greek_only_com), greek_only_com);
        let greek_tld = idna::domain_to_ascii("παράδειγμα.ελ").unwrap();
        assert_eq!(display_host(&greek_tld), "παράδειγμα.ελ");
        // Icelandic letters outside `.is` stay punycode.
        let icelandic_com = idna::domain_to_ascii("þjóð.com").unwrap();
        assert_eq!(display_host(&icelandic_com), icelandic_com);
    }

    #[test]
    fn origin_and_host_handle_ipv6_and_default_ports() {
        assert_eq!(host_of("http://[::1]:8080/api"), "[::1]");
        assert_eq!(
            origin_of("https://EXAMPLE.COM:443/path").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            origin_of("http://EXAMPLE.COM:80/path").as_deref(),
            Some("http://example.com")
        );
        assert_eq!(
            origin_of("http://[::1]:8080/api").as_deref(),
            Some("http://[::1]:8080")
        );
        assert_eq!(origin_of("velocity://settings"), None);
        assert_eq!(origin_of("javascript:alert(1)"), None);
    }

    #[test]
    fn display_url_handles_ipv6_query_fragment_and_emoji_paths() {
        let ipv6 = display_url("https://[::1]:8443/api");
        assert_eq!(ipv6.short, "[::1]:8443/api");
        assert_eq!(emphasized(&ipv6), "[::1]:8443");
        assert_eq!(ipv6.security, Security::Secure);
        let query_only = display_url("https://example.com?a=1");
        assert_eq!(query_only.short, "example.com/?a=1");
        assert_eq!(emphasized(&query_only), "example.com");
        let frag_only = display_url("https://example.com#top");
        assert_eq!(frag_only.short, "example.com/#top");
        assert_eq!(emphasized(&frag_only), "example.com");
        let emoji = display_url("https://xn--e1afmkfd.xn--p1ai/🚀/ok");
        assert_eq!(emphasized(&emoji), "пример.рф");
        assert_eq!(display_site("https://[::1]:8443/api"), "[::1]:8443");
        assert!(is_local_file_url("file:///C|/dir/a.html"));
        assert!(!is_local_file_url(""));
        assert!(is_local_file_url("file:///%2e/a.html"));
    }
}
