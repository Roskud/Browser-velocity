//! Interpreting address-bar input: URL, search query or internal page.

use super::{internal, is_known_tld, InternalPage, SearchEngine};

/// Why input typed by the user is not navigated to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BlockReason {
    Empty,
    /// `javascript:` URLs run script in the current page; pasting one into
    /// the address bar is a classic self-XSS vector.
    JavascriptUrl,
    /// Top-level `data:` documents are a phishing vector.
    DataUrl,
    FileUrlsDisabled,
    /// A `file:` URL that names a network share rather than a local file.
    RemoteFile,
    UnsupportedScheme(String),
    UnknownInternalPage,
    /// An address on a host reserved for the browser's own documents. Those
    /// are reached as `velocity://` pages, never by their engine address.
    ReservedAddress,
}

/// The result of interpreting address-bar input.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NavTarget {
    /// Navigate to `url`. `https_upgraded` is true when the user did not type
    /// a scheme and `https://` was assumed; the caller may retry over HTTP if
    /// the HTTPS connection cannot be established.
    Url {
        url: String,
        https_upgraded: bool,
    },
    /// Run a web search.
    Search {
        url: String,
        query: String,
    },
    /// Open an internal page (display URL).
    Internal {
        display: String,
    },
    Blocked(BlockReason),
}

#[derive(Clone, Copy, Debug)]
pub struct ResolveOptions {
    pub allow_file_urls: bool,
}

impl Default for ResolveOptions {
    fn default() -> Self {
        Self {
            allow_file_urls: true,
        }
    }
}

/// Engine diagnostic pages (`chrome://...`) that are safe to open by hand.
pub(crate) const ENGINE_PAGES: &[&str] = &[
    "gpu",
    "version",
    "webrtc-internals",
    "media-internals",
    "components",
];

/// Removes characters browsers strip from URLs (tab, CR, LF, NUL) and trims.
fn sanitize(input: &str) -> std::borrow::Cow<'_, str> {
    if !input
        .bytes()
        .any(|b| matches!(b, b'\t' | b'\r' | b'\n' | 0))
    {
        return std::borrow::Cow::Borrowed(input.trim());
    }
    let cleaned: String = input
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n' | '\0'))
        .collect();
    std::borrow::Cow::Owned(cleaned.trim().to_string())
}

/// Splits `scheme:rest` if the text really starts with a URL scheme (and is
/// not `host:port`).
fn split_scheme(text: &str) -> Option<(std::borrow::Cow<'_, str>, &str)> {
    let colon = text.find(':')?;
    let (scheme, rest) = (&text[..colon], &text[colon + 1..]);
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    {
        return None;
    }
    let scheme = if scheme.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(scheme.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(scheme)
    };
    if rest.starts_with("//") {
        return Some((scheme, rest));
    }
    // `localhost:8080`, `example.com:443/path` -> host:port, not a scheme.
    let port_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let port = &rest[..port_end];
    if !port.is_empty() && port.len() <= 5 && port.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    const OPAQUE_SCHEMES: &[&str] = &[
        "about",
        "javascript",
        "data",
        "view-source",
        "mailto",
        "tel",
        "blob",
        "vbscript",
        "file",
    ];
    OPAQUE_SCHEMES
        .contains(&scheme.as_ref())
        .then_some((scheme, rest))
}

fn is_ipv4(host: &str) -> bool {
    let mut count = 0usize;
    for part in host.split('.') {
        count += 1;
        if count > 4
            || part.is_empty()
            || part.len() > 3
            || !part.bytes().all(|b| b.is_ascii_digit())
            || part.parse::<u8>().is_err()
        {
            return false;
        }
    }
    count == 4
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.chars().count() <= 63
        && !label.starts_with('-')
        && !label.ends_with('-')
        && label.chars().all(|c| {
            c.is_ascii_alphanumeric() || c == '-' || (!c.is_ascii() && c.is_alphanumeric())
        })
}

/// How schemeless input that looks like a host should be opened.
enum HostKind {
    /// A public domain name: try HTTPS first.
    Domain,
    /// localhost, IP literals, intranet names, explicit non-443 ports.
    PlainHttp,
}

fn classify_host_input(text: &str) -> Option<HostKind> {
    let authority_end = text.find(['/', '?', '#']).unwrap_or(text.len());
    let authority = &text[..authority_end];
    let has_path = authority_end < text.len();
    if authority.is_empty() || authority.contains('@') {
        // `name@example.com` is an e-mail address far more often than a URL
        // with credentials; treat it as a search.
        return None;
    }
    // Bracketed IPv6 literal with optional port.
    if let Some(rest) = authority.strip_prefix('[') {
        let (addr, after) = rest.split_once(']')?;
        let port_ok = after.is_empty()
            || after
                .strip_prefix(':')
                .and_then(|p| {
                    (!p.is_empty() && p.len() <= 5 && p.chars().all(|c| c.is_ascii_digit()))
                        .then(|| p.parse::<u32>().ok())
                        .flatten()
                })
                .is_some_and(|port| (1..=65535).contains(&port));
        return (addr.parse::<std::net::Ipv6Addr>().is_ok() && port_ok)
            .then_some(HostKind::PlainHttp);
    }
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) => {
            if port.is_empty() || port.len() > 5 || !port.chars().all(|c| c.is_ascii_digit()) {
                return None;
            }
            let port: u32 = port.parse().ok()?;
            if port == 0 || port > 65535 {
                return None;
            }
            (host, Some(port))
        }
        None => (authority, None),
    };
    let host = host.strip_suffix('.').unwrap_or(host);
    if host.is_empty() {
        return None;
    }
    if host.eq_ignore_ascii_case("localhost") {
        return Some(HostKind::PlainHttp);
    }
    if is_ipv4(host) {
        return Some(HostKind::PlainHttp);
    }
    let mut label_count = 0usize;
    let mut all_numeric_labels = true;
    for label in host.split('.') {
        if !valid_label(label) {
            return None;
        }
        label_count += 1;
        if all_numeric_labels && !label.bytes().all(|b| b.is_ascii_digit()) {
            all_numeric_labels = false;
        }
    }
    if label_count == 1 {
        // A bare number is not a host name, whatever follows it: "10:30" is
        // a time and "3/4" a fraction, not the addresses 0.0.0.10 and
        // 0.0.0.3 that a URL parser would make of them.
        if all_numeric_labels {
            return None;
        }
        // A single word is a search unless it is clearly meant as a host
        // (`intranet/`, `nas:5000`).
        return (has_path || port.is_some()).then_some(HostKind::PlainHttp);
    }
    // Purely numeric dotted input that is not an IPv4 address ("3.14", "1.2.3").
    if all_numeric_labels {
        return None;
    }
    let ascii = idna::domain_to_ascii(host).ok()?;
    let tld = ascii.rsplit('.').next()?;
    if !is_known_tld(tld) {
        return None;
    }
    Some(match port {
        Some(port) if port != 443 => HostKind::PlainHttp,
        _ => HostKind::Domain,
    })
}

fn normalized(url: &str) -> Option<String> {
    let parsed = url::Url::parse(url).ok()?;
    if matches!(parsed.scheme(), "http" | "https") && parsed.host_str().is_none() {
        return None;
    }
    Some(parsed.to_string())
}

/// `file:///C:/...` for a path that starts with a drive letter and a
/// separator (`C:\` or `C:/`); `None` for anything else.
fn drive_path_url(text: &str) -> Option<String> {
    let mut chars = text.chars();
    let drive = chars.next()?;
    if !drive.is_ascii_alphabetic() || chars.next()? != ':' || !matches!(chars.next()?, '\\' | '/')
    {
        return None;
    }
    // `#` and `?` are part of a file name, not a fragment or a query.
    let mut url = String::with_capacity(8 + text.len());
    url.push_str("file:///");
    for ch in text.chars() {
        match ch {
            '\\' => url.push('/'),
            '%' => url.push_str("%25"),
            '#' => url.push_str("%23"),
            '?' => url.push_str("%3F"),
            other => url.push(other),
        }
    }
    Some(url)
}

fn search(engine: &SearchEngine, query: &str) -> NavTarget {
    NavTarget::Search {
        url: engine.search_url(query),
        query: query.to_string(),
    }
}

/// Interprets address-bar input.
pub fn resolve_input(input: &str, engine: &SearchEngine, options: &ResolveOptions) -> NavTarget {
    match interpret(input, engine, options) {
        // Whatever the input looked like, the result must not be an address
        // of the browser's own documents: those carry rights, and what they
        // are given in the query string would be chosen by whoever supplied
        // the input (a link, a command line, another program).
        NavTarget::Url { url, .. } | NavTarget::Search { url, .. }
            if internal::targets_reserved_origin(&url) =>
        {
            NavTarget::Blocked(BlockReason::ReservedAddress)
        }
        target => target,
    }
}

fn interpret(input: &str, engine: &SearchEngine, options: &ResolveOptions) -> NavTarget {
    let text = sanitize(input);
    if text.is_empty() {
        return NavTarget::Blocked(BlockReason::Empty);
    }

    if text
        .get(..9)
        .is_some_and(|head| head.eq_ignore_ascii_case("velocity:"))
    {
        return match internal::parse_display(&text) {
            Some((page, section)) if page.user_navigable() => NavTarget::Internal {
                display: if section.is_empty() {
                    page.display_url()
                } else {
                    format!("{}/{}", page.display_url(), section)
                },
            },
            _ => NavTarget::Blocked(BlockReason::UnknownInternalPage),
        };
    }

    // A path on a drive of this computer, as Explorer shows it
    // (`C:\Users\me\page.html`): the file, as other browsers open it -
    // through the same rules as a typed `file:` address.
    if let Some(url) = drive_path_url(&text) {
        if !options.allow_file_urls {
            return NavTarget::Blocked(BlockReason::FileUrlsDisabled);
        }
        return match normalized(&url) {
            Some(url) if super::is_local_file_url(&url) => NavTarget::Url {
                url,
                https_upgraded: false,
            },
            _ => search(engine, &text),
        };
    }

    if let Some((scheme, rest)) = split_scheme(&text) {
        return match scheme.as_ref() {
            "http" | "https" => match normalized(&text) {
                Some(url) => NavTarget::Url {
                    url,
                    https_upgraded: false,
                },
                None => search(engine, &text),
            },
            "file" => {
                if !options.allow_file_urls {
                    NavTarget::Blocked(BlockReason::FileUrlsDisabled)
                } else {
                    match normalized(&text) {
                        Some(url) if super::is_local_file_url(&url) => NavTarget::Url {
                            url,
                            https_upgraded: false,
                        },
                        Some(_) => NavTarget::Blocked(BlockReason::RemoteFile),
                        None => {
                            NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme.into_owned()))
                        }
                    }
                }
            }
            "about" => match rest.to_ascii_lowercase().as_str() {
                "blank" => NavTarget::Url {
                    url: "about:blank".into(),
                    https_upgraded: false,
                },
                "version" | "about" => NavTarget::Internal {
                    display: InternalPage::About.display_url(),
                },
                _ => NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme.into_owned())),
            },
            "view-source" => match resolve_input(rest, engine, options) {
                NavTarget::Url { url, .. }
                    if url.starts_with("http://") || url.starts_with("https://") =>
                {
                    NavTarget::Url {
                        url: format!("view-source:{url}"),
                        https_upgraded: false,
                    }
                }
                _ => NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme.into_owned())),
            },
            "javascript" | "vbscript" => NavTarget::Blocked(BlockReason::JavascriptUrl),
            "data" => NavTarget::Blocked(BlockReason::DataUrl),
            "edge" | "chrome" => {
                let page = rest
                    .trim_start_matches('/')
                    .trim_end_matches('/')
                    .to_ascii_lowercase();
                if ENGINE_PAGES.contains(&page.as_str()) {
                    NavTarget::Url {
                        url: format!("chrome://{page}"),
                        https_upgraded: false,
                    }
                } else {
                    NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme.into_owned()))
                }
            }
            _ => NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme.into_owned())),
        };
    }

    if text.chars().any(char::is_whitespace) {
        return search(engine, &text);
    }

    match classify_host_input(&text) {
        Some(kind) => {
            let (scheme, upgraded) = match kind {
                HostKind::Domain => ("https", true),
                HostKind::PlainHttp => ("http", false),
            };
            match normalized(&format!("{scheme}://{text}")) {
                Some(url) => NavTarget::Url {
                    url,
                    https_upgraded: upgraded,
                },
                None => search(engine, &text),
            }
        }
        None => search(engine, &text),
    }
}

/// What was typed with the Russian keyboard layout on when the Latin one was
/// meant - "нщгегиу" for "youtube", "пщщпду" for "google" - read back as
/// the keys pressed. `None` unless the text is in Cyrillic letters (and the
/// characters typed along with them on that layout) with no Latin letter.
pub fn latin_from_russian_layout(text: &str) -> Option<String> {
    const KEYS: &[(char, char)] = &[
        ('й', 'q'),
        ('ц', 'w'),
        ('у', 'e'),
        ('к', 'r'),
        ('е', 't'),
        ('н', 'y'),
        ('г', 'u'),
        ('ш', 'i'),
        ('щ', 'o'),
        ('з', 'p'),
        ('х', '['),
        ('ъ', ']'),
        ('ф', 'a'),
        ('ы', 's'),
        ('в', 'd'),
        ('а', 'f'),
        ('п', 'g'),
        ('р', 'h'),
        ('о', 'j'),
        ('л', 'k'),
        ('д', 'l'),
        ('ж', ';'),
        ('э', '\''),
        ('я', 'z'),
        ('ч', 'x'),
        ('с', 'c'),
        ('м', 'v'),
        ('и', 'b'),
        ('т', 'n'),
        ('ь', 'm'),
        ('б', ','),
        ('ю', '.'),
        ('ё', '`'),
    ];
    if text.chars().any(|c| c.is_ascii_alphabetic()) {
        return None;
    }
    let mut cyrillic = false;
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        let lower = c.to_lowercase().next().unwrap_or(c);
        match KEYS.iter().find(|(key, _)| *key == lower) {
            Some((_, latin)) => {
                cyrillic = true;
                out.push(*latin);
            }
            // The full stop of the Russian layout is the key of "/".
            None if c == '.' => out.push('/'),
            None if c.is_alphabetic() => return None,
            None => out.push(c),
        }
    }
    cyrillic.then_some(out)
}

/// HTTPS first: the `https://` address to try before an `http://` one the
/// user asked for. Only for a name of the public DNS on HTTP's own port -
/// not an IP address, `localhost`, a name of one label (a machine of the
/// local network) or one under a domain that is not public (`.local`,
/// `.lan`, `.internal`...): those rarely have HTTPS, and trying it would
/// only hold them up. Should the attempt fail, the browser goes on over
/// HTTP ([`https_attempt_falls_back`]).
pub fn https_first(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "http" || parsed.port().is_some() {
        return None;
    }
    let host = match parsed.host()? {
        url::Host::Domain(host) => host.trim_end_matches('.').to_ascii_lowercase(),
        url::Host::Ipv4(_) | url::Host::Ipv6(_) => return None,
    };
    if host == "localhost" || host.ends_with(".localhost") {
        return None;
    }
    let (_, tld) = host.rsplit_once('.')?;
    if !super::is_known_tld(tld) {
        return None;
    }
    parsed.set_scheme("https").ok()?;
    Some(parsed.to_string())
}

/// Does the failure of an address tried over HTTPS first send the browser
/// on over HTTP? When the site cannot be reached that way, yes. A
/// certificate the engine rejects as well - but only when the user asked
/// for `http://` itself (`http_asked`): a typed name without a scheme
/// keeps the certificate's warning, as before.
pub fn https_attempt_falls_back(kind: super::NavErrorKind, http_asked: bool) -> bool {
    kind.allows_http_fallback() || (http_asked && kind == super::NavErrorKind::Certificate)
}

/// The plain-HTTP variant of an `https://` URL, used for the one-time
/// fallback after a failed upgraded navigation.
pub fn http_fallback(url: &str) -> Option<String> {
    let mut parsed = url::Url::parse(url).ok()?;
    if parsed.scheme() != "https" {
        return None;
    }
    parsed.set_scheme("http").ok()?;
    Some(parsed.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve(input: &str) -> NavTarget {
        let engine = SearchEngine::builtin("duckduckgo").unwrap();
        resolve_input(input, &engine, &ResolveOptions::default())
    }

    fn url(u: &str, upgraded: bool) -> NavTarget {
        NavTarget::Url {
            url: u.into(),
            https_upgraded: upgraded,
        }
    }

    fn is_search(target: &NavTarget) -> bool {
        matches!(target, NavTarget::Search { .. })
    }

    #[test]
    fn https_is_tried_first_for_public_names_on_http_s_own_port() {
        assert_eq!(
            https_first("http://example.com/a?b=1#c").as_deref(),
            Some("https://example.com/a?b=1#c")
        );
        assert_eq!(
            https_first("http://Example.COM:80/").as_deref(),
            Some("https://example.com/")
        );
        assert_eq!(
            https_first("http://xn--e1afmkfd.xn--p1ai/").as_deref(),
            Some("https://xn--e1afmkfd.xn--p1ai/")
        );
        for local in [
            "http://example.com:8080/",
            "http://127.0.0.1/",
            "http://[::1]/",
            "http://localhost/",
            "http://app.localhost/",
            "http://router/",
            "http://nas.local/",
            "http://printer.lan/",
            "http://service.internal/",
            "https://example.com/",
            "ftp://example.com/",
            "not a url",
        ] {
            assert_eq!(https_first(local), None, "{local}");
        }
    }

    #[test]
    fn a_failed_https_attempt_goes_on_over_http_when_the_site_is_out_of_reach() {
        use super::super::NavErrorKind as Kind;
        for kind in [
            Kind::Unreachable,
            Kind::ConnectionLost,
            Kind::Timeout,
            Kind::BadResponse,
        ] {
            assert!(https_attempt_falls_back(kind, false));
            assert!(https_attempt_falls_back(kind, true));
        }
        // A rejected certificate: over HTTP only if HTTP is what was asked.
        assert!(https_attempt_falls_back(Kind::Certificate, true));
        assert!(!https_attempt_falls_back(Kind::Certificate, false));
        for kind in [
            Kind::Dns,
            Kind::Offline,
            Kind::ProxyBlocked,
            Kind::ProxyAuth,
            Kind::Cancelled,
        ] {
            assert!(!https_attempt_falls_back(kind, true), "{kind:?}");
        }
    }

    #[test]
    fn explicit_http_urls() {
        assert_eq!(
            resolve("https://example.com"),
            url("https://example.com/", false)
        );
        assert_eq!(
            resolve("  HTTP://Example.COM/Path?q=1#f  "),
            url("http://example.com/Path?q=1#f", false)
        );
        assert_eq!(
            resolve("https://example.com:8443/a b"),
            url("https://example.com:8443/a%20b", false)
        );
    }

    #[test]
    fn schemeless_domains_upgrade_to_https() {
        assert_eq!(resolve("example.com"), url("https://example.com/", true));
        assert_eq!(
            resolve("example.com/path?x=1"),
            url("https://example.com/path?x=1", true)
        );
        assert_eq!(
            resolve("sub.example.co.uk"),
            url("https://sub.example.co.uk/", true)
        );
        assert_eq!(resolve("example.com."), url("https://example.com./", true));
        assert_eq!(
            resolve("example.com:443"),
            url("https://example.com/", true)
        );
    }

    #[test]
    fn a_bare_number_with_a_port_or_a_path_is_searched_for() {
        for input in ["10:30", "23:59", "3/4", "2026/11", "42?", "7#"] {
            assert!(is_search(&resolve(input)), "{input}: {:?}", resolve(input));
        }
        // Names and full addresses still open.
        assert_eq!(resolve("nas:5000"), url("http://nas:5000/", false));
        assert_eq!(
            resolve("192.168.1.1:8080"),
            url("http://192.168.1.1:8080/", false)
        );
    }

    #[test]
    fn a_path_on_a_drive_opens_the_file() {
        let engine = SearchEngine::builtin("duckduckgo").unwrap();
        let files = ResolveOptions {
            allow_file_urls: true,
        };
        let open = |input: &str| resolve_input(input, &engine, &files);
        assert_eq!(
            open(r"C:\Users\me\page.html"),
            url("file:///C:/Users/me/page.html", false)
        );
        assert_eq!(
            open("d:/Мои документы/отчёт #1?.html"),
            url(
                "file:///d:/%D0%9C%D0%BE%D0%B8%20%D0%B4%D0%BE%D0%BA%D1%83%D0%BC%D0%B5%D0%BD%D1%82%D1%8B/%D0%BE%D1%82%D1%87%D1%91%D1%82%20%231%3F.html",
                false
            )
        );
        // Not without the setting, and only drive paths: a network path is
        // not one, nor is text that merely begins with a letter and a colon.
        let no_files = ResolveOptions {
            allow_file_urls: false,
        };
        assert_eq!(
            resolve_input(r"C:\a.html", &engine, &no_files),
            NavTarget::Blocked(BlockReason::FileUrlsDisabled)
        );
        assert!(!matches!(
            open(r"\\server\share\a.html"),
            NavTarget::Url { .. }
        ));
        assert!(is_search(&open("a: b")));
        assert!(is_search(&open("C:")));
    }

    #[test]
    fn text_typed_in_the_wrong_layout_is_read_back_as_the_keys_pressed() {
        assert_eq!(
            latin_from_russian_layout("нщгегиу").as_deref(),
            Some("youtube")
        );
        assert_eq!(
            latin_from_russian_layout("ПЩЩПДУ").as_deref(),
            Some("google")
        );
        assert_eq!(latin_from_russian_layout("нф.кг").as_deref(), Some("ya/ru"));
        assert_eq!(latin_from_russian_layout("нфюкг").as_deref(), Some("ya.ru"));
        assert_eq!(
            latin_from_russian_layout("пшергию сщь").as_deref(),
            Some("github. com")
        );
        // Not Cyrillic, or already Latin, or another alphabet: nothing.
        for text in ["youtube", "ютуб youtube", "123", "", "ελλάδα", "日本"] {
            assert_eq!(latin_from_russian_layout(text), None, "{text}");
        }
    }

    #[test]
    fn local_targets_use_http() {
        assert_eq!(resolve("localhost"), url("http://localhost/", false));
        assert_eq!(
            resolve("localhost:3000/app"),
            url("http://localhost:3000/app", false)
        );
        assert_eq!(resolve("192.168.1.1"), url("http://192.168.1.1/", false));
        assert_eq!(
            resolve("10.0.0.5:8080"),
            url("http://10.0.0.5:8080/", false)
        );
        assert_eq!(resolve("[::1]:8080"), url("http://[::1]:8080/", false));
        assert_eq!(
            resolve("example.com:8080"),
            url("http://example.com:8080/", false)
        );
        assert_eq!(resolve("intranet/"), url("http://intranet/", false));
        assert_eq!(resolve("nas:5000"), url("http://nas:5000/", false));
    }

    #[test]
    fn idn_hosts() {
        assert_eq!(
            resolve("пример.рф"),
            url("https://xn--e1afmkfd.xn--p1ai/", true)
        );
        assert_eq!(
            resolve("münchen.de/x"),
            url("https://xn--mnchen-3ya.de/x", true)
        );
    }

    #[test]
    fn searches() {
        for query in [
            "rust webview2",
            "what is my ip",
            "hello",
            "file.txt",
            "node.js",
            "3.14",
            "1.2.3",
            "999.999.999.999",
            "name@example.com",
            "foo:bar",
            "c++ templates",
            "example .com",
            "-leading.com",
            "a..b.com",
            "?query",
        ] {
            let target = resolve(query);
            assert!(is_search(&target), "{query:?} -> {target:?}");
        }
        match resolve("rust & c++") {
            NavTarget::Search { url, query } => {
                assert_eq!(query, "rust & c++");
                assert_eq!(url, "https://duckduckgo.com/?q=rust+%26+c%2B%2B");
            }
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn internal_pages() {
        assert_eq!(
            resolve("velocity://settings"),
            NavTarget::Internal {
                display: "velocity://settings".into()
            }
        );
        assert_eq!(
            resolve("Velocity://Proxy/rules"),
            NavTarget::Internal {
                display: "velocity://proxy/rules".into()
            }
        );
        assert_eq!(
            resolve("velocity://nope"),
            NavTarget::Blocked(BlockReason::UnknownInternalPage)
        );
        // The error page cannot be opened by hand.
        assert_eq!(
            resolve("velocity://error?url=https://bank.example"),
            NavTarget::Blocked(BlockReason::UnknownInternalPage)
        );
        assert_eq!(
            resolve("about:version"),
            NavTarget::Internal {
                display: "velocity://about".into()
            }
        );
    }

    #[test]
    fn dangerous_schemes_are_blocked() {
        for input in [
            "javascript:alert(1)",
            "JavaScript:alert(1)",
            "  javascript:alert(1)",
            "java\tscript:alert(1)",
            "java\nscript:alert(1)",
            "vbscript:msgbox(1)",
        ] {
            assert_eq!(
                resolve(input),
                NavTarget::Blocked(BlockReason::JavascriptUrl),
                "{input:?}"
            );
        }
        assert_eq!(
            resolve("data:text/html,<script>alert(1)</script>"),
            NavTarget::Blocked(BlockReason::DataUrl)
        );
        assert!(matches!(
            resolve("ftp://example.com/file"),
            NavTarget::Blocked(BlockReason::UnsupportedScheme(_))
        ));
        assert!(matches!(
            resolve("ms-msdt://x"),
            NavTarget::Blocked(BlockReason::UnsupportedScheme(_))
        ));
        assert!(matches!(
            resolve("edge://settings"),
            NavTarget::Blocked(BlockReason::UnsupportedScheme(_))
        ));
        assert_eq!(resolve("edge://gpu"), url("chrome://gpu", false));
        assert_eq!(resolve("chrome://version/"), url("chrome://version", false));
        assert_eq!(
            resolve("chrome://components"),
            url("chrome://components", false)
        );
        assert_eq!(resolve(""), NavTarget::Blocked(BlockReason::Empty));
        assert_eq!(resolve(" \n\t "), NavTarget::Blocked(BlockReason::Empty));
    }

    #[test]
    fn file_urls_respect_setting() {
        assert_eq!(
            resolve("file:///C:/a.html"),
            url("file:///C:/a.html", false)
        );
        let engine = SearchEngine::builtin("duckduckgo").unwrap();
        let blocked = resolve_input(
            "file:///C:/a.html",
            &engine,
            &ResolveOptions {
                allow_file_urls: false,
            },
        );
        assert_eq!(blocked, NavTarget::Blocked(BlockReason::FileUrlsDisabled));
    }

    #[test]
    fn network_shares_are_not_local_files() {
        // Opening one makes Windows connect to the server by itself.
        for share in [
            "file://server/share/page.html",
            "file://10.0.0.5/c$/x.html",
            "file:///%5C%5Cserver/share/page.html",
            "file:///%2F%2Fserver/share/page.html",
            "FILE://server/share",
        ] {
            assert_eq!(
                resolve(share),
                NavTarget::Blocked(BlockReason::RemoteFile),
                "{share}"
            );
        }
        // Whatever else is typed, what is handed to the engine is a local
        // path in its normal form, or nothing.
        for typed in [
            "file:////server/share/page.html",
            "file://///server/share/page.html",
            "file:/server/share/page.html",
            "file:\\\\server\\share\\page.html",
        ] {
            match resolve(typed) {
                NavTarget::Url { url, .. } => {
                    assert!(crate::navigation::is_local_file_url(&url), "{typed}: {url}")
                }
                NavTarget::Blocked(_) => {}
                other => panic!("{typed}: {other:?}"),
            }
        }
        // "localhost" as the host is this computer.
        assert_eq!(
            resolve("file://localhost/C:/a.html"),
            url("file:///C:/a.html", false)
        );
    }

    #[test]
    fn addresses_of_the_browsers_own_documents_are_refused() {
        // Typed, pasted, passed on the command line or taken from a link:
        // none of these may open an internal document with a query string of
        // the sender's choosing.
        for input in [
            "https://velocity-internal.localhost/pages/error.html?url=data:text/html,x",
            "https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-ui.localhost/chrome.html",
            "HTTPS://Velocity-Internal.Localhost/pages/settings.html",
            "https://velocity-internal.localhost./pages/settings.html",
            "https://user@velocity-internal.localhost/pages/settings.html",
            "http://velocity-internal.localhost/pages/settings.html",
            "view-source:https://velocity-internal.localhost/pages/settings.html",
        ] {
            assert!(
                matches!(resolve(input), NavTarget::Blocked(_)),
                "{input}: {:?}",
                resolve(input)
            );
        }
        // Without a scheme the same text is completed to a URL or searched
        // for; either way it does not become an address of that host.
        for input in [
            "velocity-internal.localhost/pages/settings.html",
            "velocity-ui.localhost/chrome.html",
            "velocity-internal.localhost",
            "velocity-internal.localhost:443",
            "localhost.velocity-internal.localhost",
        ] {
            match resolve(input) {
                NavTarget::Url { url, .. } => panic!("{input} became {url}"),
                NavTarget::Search { url, .. } => {
                    assert!(url.starts_with("https://duckduckgo.com/"), "{input}")
                }
                NavTarget::Blocked(_) => {}
                other => panic!("{input}: {other:?}"),
            }
        }
        // The pages themselves stay reachable the proper way.
        assert_eq!(
            resolve("velocity://settings"),
            NavTarget::Internal {
                display: "velocity://settings".into()
            }
        );
        // A look-alike on the open web is just a site.
        assert_eq!(
            resolve("https://velocity-internal.localhost.example.com/"),
            url("https://velocity-internal.localhost.example.com/", false)
        );
    }

    #[test]
    fn view_source() {
        assert_eq!(
            resolve("view-source:https://example.com/"),
            url("view-source:https://example.com/", false)
        );
        assert_eq!(
            resolve("view-source:example.com"),
            url("view-source:https://example.com/", false)
        );
        assert!(matches!(
            resolve("view-source:javascript:alert(1)"),
            NavTarget::Blocked(_)
        ));
    }

    #[test]
    fn about_blank() {
        assert_eq!(resolve("about:blank"), url("about:blank", false));
        assert!(matches!(resolve("about:config"), NavTarget::Blocked(_)));
    }

    #[test]
    fn http_fallback_only_for_https() {
        assert_eq!(
            http_fallback("https://example.com/a?b").as_deref(),
            Some("http://example.com/a?b")
        );
        assert_eq!(http_fallback("http://example.com/"), None);
        assert_eq!(http_fallback("not a url"), None);
    }

    #[test]
    fn ipv6_literals_validate_port_bounds() {
        assert_eq!(resolve("[::1]:8080"), url("http://[::1]:8080/", false));
        assert!(matches!(resolve("[::1]:0"), NavTarget::Search { .. }));
        assert!(matches!(resolve("[::1]:99999"), NavTarget::Search { .. }));
        assert!(matches!(resolve("[::1]:65536"), NavTarget::Search { .. }));
        assert_eq!(resolve("[::1]:65535"), url("http://[::1]:65535/", false));
    }

    #[test]
    fn ipv4_boundaries_and_view_source_edge_cases() {
        assert!(is_ipv4("0.0.0.0"));
        assert!(is_ipv4("255.255.255.255"));
        assert!(!is_ipv4("256.0.0.1"));
        assert!(!is_ipv4("1.2.3"));
        assert!(!is_ipv4("1.2.3.4.5"));
        assert!(!is_ipv4("1.2..4"));
        assert!(!is_ipv4("1.2.3.+4"));
        assert!(!is_ipv4(""));
        assert!(matches!(
            resolve("view-source:view-source:https://example.com/"),
            NavTarget::Blocked(BlockReason::UnsupportedScheme(_))
        ));
        assert!(matches!(
            resolve("view-source:file:///C:/a.html"),
            NavTarget::Blocked(BlockReason::UnsupportedScheme(_))
        ));
        assert_eq!(resolve("edge://version/"), url("chrome://version", false));
        assert!(matches!(
            resolve("chrome://gpu?x=1"),
            NavTarget::Blocked(BlockReason::UnsupportedScheme(_))
        ));
    }

    #[test]
    fn sanitize_drive_path_escaping_and_label_length_boundaries() {
        assert!(matches!(
            sanitize("  example.com  "),
            std::borrow::Cow::Borrowed("example.com")
        ));
        assert_eq!(sanitize("  ex\tamp\r\nle\0.com "), "example.com");
        assert_eq!(
            drive_path_url(r"C:\dir\100%#a?b.html").as_deref(),
            Some("file:///C:/dir/100%25%23a%3Fb.html")
        );
        let max_label = format!("{}.com", "a".repeat(63));
        let too_long_label = format!("{}.com", "a".repeat(64));
        assert_eq!(
            resolve(&max_label),
            url(&format!("https://{max_label}/"), true)
        );
        assert!(is_search(&resolve(&too_long_label)));
    }
}
