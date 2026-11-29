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
    UnsupportedScheme(String),
    UnknownInternalPage,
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

/// `edge://` pages that are useful for diagnostics and safe to open by hand.
const EDGE_PAGES: &[&str] = &["gpu", "version", "webrtc-internals", "media-internals"];

/// Removes characters browsers strip from URLs (tab, CR, LF) and trims.
fn sanitize(input: &str) -> String {
    input
        .chars()
        .filter(|c| !matches!(c, '\t' | '\r' | '\n' | '\0'))
        .collect::<String>()
        .trim()
        .to_string()
}

/// Splits `scheme:rest` if the text really starts with a URL scheme (and is
/// not `host:port`).
fn split_scheme(text: &str) -> Option<(String, &str)> {
    let colon = text.find(':')?;
    let (scheme, rest) = (&text[..colon], &text[colon + 1..]);
    let mut chars = scheme.chars();
    let first = chars.next()?;
    if !first.is_ascii_alphabetic()
        || !chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-'))
    {
        return None;
    }
    let scheme = scheme.to_ascii_lowercase();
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
        .contains(&scheme.as_str())
        .then_some((scheme, rest))
}

fn is_ipv4(host: &str) -> bool {
    let parts: Vec<&str> = host.split('.').collect();
    parts.len() == 4
        && parts.iter().all(|p| {
            !p.is_empty()
                && p.len() <= 3
                && p.chars().all(|c| c.is_ascii_digit())
                && p.parse::<u16>().map(|n| n <= 255).unwrap_or(false)
        })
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
                .map(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
                .unwrap_or(false);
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
    let labels: Vec<&str> = host.split('.').collect();
    if !labels.iter().all(|l| valid_label(l)) {
        return None;
    }
    if labels.len() == 1 {
        // A single word is a search unless it is clearly meant as a host
        // (`intranet/`, `nas:5000`).
        return (has_path || port.is_some()).then_some(HostKind::PlainHttp);
    }
    // Purely numeric dotted input that is not an IPv4 address ("3.14", "1.2.3").
    if labels.iter().all(|l| l.chars().all(|c| c.is_ascii_digit())) {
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

fn search(engine: &SearchEngine, query: &str) -> NavTarget {
    NavTarget::Search {
        url: engine.search_url(query),
        query: query.to_string(),
    }
}

/// Interprets address-bar input.
pub fn resolve_input(input: &str, engine: &SearchEngine, options: &ResolveOptions) -> NavTarget {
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

    if let Some((scheme, rest)) = split_scheme(&text) {
        return match scheme.as_str() {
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
                        Some(url) => NavTarget::Url {
                            url,
                            https_upgraded: false,
                        },
                        None => NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme)),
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
                _ => NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme)),
            },
            "view-source" => match resolve_input(rest, engine, options) {
                NavTarget::Url { url, .. } if url.starts_with("http") => NavTarget::Url {
                    url: format!("view-source:{url}"),
                    https_upgraded: false,
                },
                _ => NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme)),
            },
            "javascript" | "vbscript" => NavTarget::Blocked(BlockReason::JavascriptUrl),
            "data" => NavTarget::Blocked(BlockReason::DataUrl),
            "edge" | "chrome" => {
                let page = rest.trim_start_matches('/').trim_end_matches('/');
                if EDGE_PAGES.contains(&page.to_ascii_lowercase().as_str()) {
                    NavTarget::Url {
                        url: format!("edge://{}", page.to_ascii_lowercase()),
                        https_upgraded: false,
                    }
                } else {
                    NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme))
                }
            }
            _ => NavTarget::Blocked(BlockReason::UnsupportedScheme(scheme)),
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
        assert_eq!(resolve("edge://gpu"), url("edge://gpu", false));
        assert_eq!(resolve("chrome://version/"), url("edge://version", false));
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
}
