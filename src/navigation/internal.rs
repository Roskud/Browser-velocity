//! Internal pages and the mapping between the three URL forms they have:
//!
//! * the **display URL** shown to the user: `velocity://settings/privacy`
//! * the **platform URL** actually loaded in the WebView:
//!   `velocity-internal://localhost/pages/settings.html#privacy`. The scheme
//!   is the browser's own on every platform (on Windows it is registered
//!   with WebView2 and served by `webview::win::attach_bundle`). Up to
//!   version 0.1.5 the Windows build used the form wry offers there,
//!   `https://velocity-internal.localhost/...`; that form is still
//!   recognised wherever an address is refused for leading to the browser's
//!   own documents, and is trusted nowhere
//! * the **asset path** inside the embedded UI bundle: `pages/settings.html`
//!
//! The origin check in [`classify_origin`] is the root of the IPC trust
//! decision, so it compares scheme, host and port exactly.

use serde::Serialize;

/// Scheme of the internal pages shown inside tabs.
pub const INTERNAL_PROTOCOL: &str = "velocity-internal";
/// Scheme of the trusted browser UI (toolbar, popups).
pub const UI_PROTOCOL: &str = "velocity-ui";

/// How the URLs of the browser's own documents look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UrlFlavor {
    /// `https://<protocol>.localhost/...`: how wry serves a custom protocol
    /// on WebView2. Not used by the browser any more - a document on an
    /// `https` origin is a website to everything that is given access to
    /// "all websites", an extension included.
    HttpsLocalhost,
    /// `<protocol>://localhost/...`.
    CustomScheme,
}

impl UrlFlavor {
    pub const fn current() -> UrlFlavor {
        UrlFlavor::CustomScheme
    }

    /// Origin (no trailing slash) of a custom protocol in this flavor.
    pub fn origin(self, protocol: &str) -> String {
        self.origin_str(protocol).into_owned()
    }

    fn origin_str(self, protocol: &str) -> std::borrow::Cow<'static, str> {
        match (self, protocol) {
            (UrlFlavor::HttpsLocalhost, INTERNAL_PROTOCOL) => {
                std::borrow::Cow::Borrowed("https://velocity-internal.localhost")
            }
            (UrlFlavor::HttpsLocalhost, UI_PROTOCOL) => {
                std::borrow::Cow::Borrowed("https://velocity-ui.localhost")
            }
            (UrlFlavor::CustomScheme, INTERNAL_PROTOCOL) => {
                std::borrow::Cow::Borrowed("velocity-internal://localhost")
            }
            (UrlFlavor::CustomScheme, UI_PROTOCOL) => {
                std::borrow::Cow::Borrowed("velocity-ui://localhost")
            }
            (UrlFlavor::HttpsLocalhost, _) => {
                std::borrow::Cow::Owned(format!("https://{protocol}.localhost"))
            }
            (UrlFlavor::CustomScheme, _) => {
                std::borrow::Cow::Owned(format!("{protocol}://localhost"))
            }
        }
    }
}

/// Pages served under `velocity://`.
#[derive(Serialize, Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[serde(rename_all = "snake_case")]
pub enum InternalPage {
    NewTab,
    Settings,
    History,
    Bookmarks,
    Downloads,
    Proxy,
    Privacy,
    Performance,
    Profiles,
    Extensions,
    About,
    Error,
}

impl InternalPage {
    pub const ALL: [InternalPage; 12] = [
        InternalPage::NewTab,
        InternalPage::Settings,
        InternalPage::History,
        InternalPage::Bookmarks,
        InternalPage::Downloads,
        InternalPage::Proxy,
        InternalPage::Privacy,
        InternalPage::Performance,
        InternalPage::Profiles,
        InternalPage::Extensions,
        InternalPage::About,
        InternalPage::Error,
    ];

    pub const fn slug(self) -> &'static str {
        match self {
            InternalPage::NewTab => "newtab",
            InternalPage::Settings => "settings",
            InternalPage::History => "history",
            InternalPage::Bookmarks => "bookmarks",
            InternalPage::Downloads => "downloads",
            InternalPage::Proxy => "proxy",
            InternalPage::Privacy => "privacy",
            InternalPage::Performance => "performance",
            InternalPage::Profiles => "profiles",
            InternalPage::Extensions => "extensions",
            InternalPage::About => "about",
            InternalPage::Error => "error",
        }
    }

    pub fn from_slug(slug: &str) -> Option<InternalPage> {
        InternalPage::ALL.into_iter().find(|p| p.slug() == slug)
    }

    /// English fallback title (the page sets its localized title itself).
    pub const fn default_title(self) -> &'static str {
        match self {
            InternalPage::NewTab => "New Tab",
            InternalPage::Settings => "Settings",
            InternalPage::History => "History",
            InternalPage::Bookmarks => "Bookmarks",
            InternalPage::Downloads => "Downloads",
            InternalPage::Proxy => "Proxy Manager",
            InternalPage::Privacy => "Privacy",
            InternalPage::Performance => "Performance",
            InternalPage::Profiles => "Profiles",
            InternalPage::Extensions => "Extensions",
            InternalPage::About => "About Velocity",
            InternalPage::Error => "Page unavailable",
        }
    }

    /// Path of the page inside the embedded UI bundle.
    pub fn asset_path(self) -> String {
        format!("pages/{}.html", self.slug())
    }

    /// May the user navigate here by typing the address? The error page is
    /// only ever shown by the browser itself.
    pub const fn user_navigable(self) -> bool {
        !matches!(self, InternalPage::Error)
    }

    /// Display URL of the page without a section.
    pub fn display_url(self) -> String {
        format!("velocity://{}", self.slug())
    }
}

fn valid_section(section: &str) -> bool {
    section.len() <= 64
        && section
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

/// The section of the settings that tells about the browser, where
/// `velocity://about` leads.
pub const ABOUT_SECTION: &str = "about";

/// Parses a display URL (`velocity://page[/section][?query]`).
/// Returns the page and its section (may be empty). The scheme is matched
/// case-insensitively; anything unexpected yields `None`.
pub fn parse_display(url: &str) -> Option<(InternalPage, String)> {
    let rest = strip_prefix_ci(url.trim(), "velocity://")?;
    let rest = rest.split(['?', '#']).next().unwrap_or("");
    let rest = rest.trim_end_matches('/');
    let (slug, section) = match rest.split_once('/') {
        Some((slug, section)) => (slug, section),
        None => (rest, ""),
    };
    let page = InternalPage::from_slug(&slug.to_ascii_lowercase())?;
    if !valid_section(section) {
        return None;
    }
    // "About Velocity" is a section of the settings, as in other browsers.
    if page == InternalPage::About {
        return Some((InternalPage::Settings, ABOUT_SECTION.to_string()));
    }
    Some((page, section.to_string()))
}

fn strip_prefix_ci<'a>(value: &'a str, prefix: &str) -> Option<&'a str> {
    let head = value.get(..prefix.len())?;
    head.eq_ignore_ascii_case(prefix)
        .then(|| &value[prefix.len()..])
}

/// Platform URL to load for a page, optionally with a section and a query
/// string (`query` without the leading `?`).
pub fn platform_url(flavor: UrlFlavor, page: InternalPage, section: &str, query: &str) -> String {
    let mut url = format!("{}/{}", flavor.origin(INTERNAL_PROTOCOL), page.asset_path());
    if !query.is_empty() {
        url.push('?');
        url.push_str(query);
    }
    if !section.is_empty() && valid_section(section) {
        url.push('#');
        url.push_str(section);
    }
    url
}

/// Converts a display URL to the platform URL, if it names an internal page.
pub fn display_to_platform(flavor: UrlFlavor, display: &str) -> Option<String> {
    let (page, section) = parse_display(display)?;
    Some(platform_url(flavor, page, &section, ""))
}

/// Who a URL belongs to, for trust decisions.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum OriginKind {
    /// The trusted browser UI bundle (toolbar, popups).
    Ui,
    /// An internal page (with the page, if the path names one).
    Internal(Option<InternalPage>),
    /// Anything else: the open web, files, blank pages.
    Web,
}

/// Splits a platform URL into (origin, path, query, fragment) when it belongs
/// to `protocol` in the given flavor. The comparison is exact: scheme, host
/// and (absent) port must match, so `https://velocity-internal.localhost.evil`
/// or `https://velocity-internal.localhost:8080` are not accepted.
fn split_protocol_url<'a>(
    flavor: UrlFlavor,
    protocol: &str,
    url: &'a str,
) -> Option<(&'a str, &'a str, &'a str)> {
    let origin = flavor.origin_str(protocol);
    let head = url.get(..origin.len())?;
    if !head.eq_ignore_ascii_case(&origin) {
        return None;
    }
    let rest = &url[origin.len()..];
    // The origin must end exactly here: next char starts the path (or nothing).
    if !(rest.is_empty() || rest.starts_with('/') || rest.starts_with('?') || rest.starts_with('#'))
    {
        return None;
    }
    let (before_fragment, fragment) = match rest.split_once('#') {
        Some((a, b)) => (a, b),
        None => (rest, ""),
    };
    let (path, query) = match before_fragment.split_once('?') {
        Some((a, b)) => (a, b),
        None => (before_fragment, ""),
    };
    Some((path, query, fragment))
}

/// Classifies the origin of a URL reported by the WebView.
pub fn classify_origin(flavor: UrlFlavor, url: &str) -> OriginKind {
    if split_protocol_url(flavor, UI_PROTOCOL, url).is_some() {
        return OriginKind::Ui;
    }
    if let Some((path, _, _)) = split_protocol_url(flavor, INTERNAL_PROTOCOL, url) {
        let page = path
            .strip_prefix("/pages/")
            .and_then(|p| p.strip_suffix(".html"))
            .and_then(InternalPage::from_slug);
        return OriginKind::Internal(page);
    }
    OriginKind::Web
}

/// True if `url` is on the internal-pages origin.
pub fn is_internal_platform_url(flavor: UrlFlavor, url: &str) -> bool {
    matches!(classify_origin(flavor, url), OriginKind::Internal(_))
}

/// Does `url` address the browser's own documents, in *any* spelling?
///
/// [`classify_origin`] answers "is this exactly one of our origins" and is
/// what trust is based on, so it accepts one canonical form only. This is the
/// opposite question, asked before a URL is treated as an ordinary web
/// address: a host followed by a dot, a port, credentials in front of the
/// host, percent-encoding or another scheme all still lead the engine to the
/// same reserved host (or close enough to it that nobody should be sent
/// there), so every one of them counts. Both flavors are covered whatever the
/// platform is; an address of the other flavor is nothing a tab should load.
pub fn targets_reserved_origin(url: &str) -> bool {
    match url::Url::parse(url.trim()) {
        Ok(parsed) => is_reserved_origin(&parsed),
        // Not something this parser accepts. The engine may be more lenient,
        // so a mention of a reserved name is enough to say yes.
        Err(_) => {
            let lower = url.to_ascii_lowercase();
            [INTERNAL_PROTOCOL, UI_PROTOCOL]
                .iter()
                .any(|protocol| lower.contains(protocol))
        }
    }
}

pub(super) fn is_reserved_origin(parsed: &url::Url) -> bool {
    let reserved_host = |host: &str| {
        let host = host.trim_end_matches('.');
        [INTERNAL_PROTOCOL, UI_PROTOCOL].iter().any(|protocol| {
            host.strip_suffix(".localhost")
                .is_some_and(|label| label.eq_ignore_ascii_case(protocol))
        })
    };
    let reserved_scheme = |scheme: &str| {
        [INTERNAL_PROTOCOL, UI_PROTOCOL]
            .iter()
            .any(|protocol| scheme.eq_ignore_ascii_case(protocol))
    };
    reserved_scheme(parsed.scheme()) || parsed.host_str().is_some_and(reserved_host)
}

/// Asset path (inside the UI bundle) requested by a custom-protocol URL, e.g.
/// `velocity-internal://localhost/pages/settings.html?x` -> `pages/settings.html`.
///
/// wry hands custom-protocol requests to the handler in `protocol://host/path`
/// form on every platform. Only the `localhost` host is served; see
/// [`INTERNAL_PROTOCOL`] for why other hosts can reach the handler at all.
pub fn asset_path_of_request(protocol: &str, request_uri: &str) -> Option<String> {
    let rest = request_uri.strip_prefix(protocol)?.strip_prefix("://")?;
    let (authority, path) = match rest.find(['/', '?', '#']) {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, ""),
    };
    if !authority.eq_ignore_ascii_case("localhost") {
        return None;
    }
    let path = path.split(['?', '#']).next().unwrap_or("");
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return None;
    }
    // Only plain relative paths: the bundle lookup is an exact table match,
    // this just rejects obviously hostile input early.
    let ok = path.split('/').all(|part| {
        !part.is_empty()
            && part != "."
            && part != ".."
            && part
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
    });
    ok.then(|| path.to_string())
}

/// A failed navigation encoded in the error page's query string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ErrorPageInfo {
    /// The URL that failed to load (what the address bar keeps showing).
    pub failed_url: String,
    /// Stable error kind identifier (see `NavErrorKind::code`).
    pub code: String,
}

/// Platform URL of the error page for a failed navigation.
pub fn error_page_url(flavor: UrlFlavor, failed_url: &str, code: &str, detail: &str) -> String {
    let query: String = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("url", failed_url)
        .append_pair("code", code)
        .append_pair("detail", detail)
        .finish();
    platform_url(flavor, InternalPage::Error, "", &query)
}

/// Extracts the failed navigation from an error-page platform URL.
pub fn parse_error_page_url(flavor: UrlFlavor, url: &str) -> Option<ErrorPageInfo> {
    let (path, query, _) = split_protocol_url(flavor, INTERNAL_PROTOCOL, url)?;
    if path != "/pages/error.html" {
        return None;
    }
    let mut failed_url = None;
    let mut code = String::new();
    for (key, value) in url::form_urlencoded::parse(query.as_bytes()) {
        match key.as_ref() {
            "url" => failed_url = Some(value.into_owned()),
            "code" => code = value.into_owned(),
            _ => {}
        }
    }
    Some(ErrorPageInfo {
        failed_url: failed_url?,
        code,
    })
}

/// May the error page present `failed_url` as the address of its tab?
///
/// The address is what the address bar shows and what the session remembers
/// and loads again later, so only addresses a tab can really be at qualify: a
/// web address or a local file. Whether a file may be *loaded* is decided when
/// that is attempted, not here.
fn presentable_failed_url(failed_url: &str) -> bool {
    if targets_reserved_origin(failed_url) {
        return false;
    }
    match url::Url::parse(failed_url) {
        Ok(parsed) => match parsed.scheme() {
            "http" | "https" => parsed.host_str().is_some_and(|host| !host.is_empty()),
            "file" => super::is_local_file_url(failed_url),
            _ => false,
        },
        Err(_) => false,
    }
}

/// Converts a platform URL back to what the user should see. Web URLs are
/// returned unchanged; the error page shows the URL that failed.
pub fn platform_to_display(flavor: UrlFlavor, url: &str) -> String {
    if let Some(info) = parse_error_page_url(flavor, url) {
        return if presentable_failed_url(&info.failed_url) {
            info.failed_url
        } else {
            InternalPage::Error.display_url()
        };
    }
    let Some((path, _query, fragment)) = split_protocol_url(flavor, INTERNAL_PROTOCOL, url) else {
        return url.to_string();
    };
    let page = path
        .strip_prefix("/pages/")
        .and_then(|p| p.strip_suffix(".html"))
        .and_then(InternalPage::from_slug);
    match page {
        Some(page) if !fragment.is_empty() && valid_section(fragment) => {
            format!("{}/{}", page.display_url(), fragment)
        }
        Some(page) => page.display_url(),
        None => "velocity://newtab".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: UrlFlavor = UrlFlavor::HttpsLocalhost;
    const KIT: UrlFlavor = UrlFlavor::CustomScheme;

    #[test]
    fn slugs_roundtrip() {
        for page in InternalPage::ALL {
            assert_eq!(InternalPage::from_slug(page.slug()), Some(page));
        }
        assert_eq!(InternalPage::from_slug("nope"), None);
    }

    #[test]
    fn parses_display_urls() {
        assert_eq!(
            parse_display("velocity://settings"),
            Some((InternalPage::Settings, String::new()))
        );
        assert_eq!(
            parse_display("VELOCITY://Settings/privacy"),
            Some((InternalPage::Settings, "privacy".into()))
        );
        assert_eq!(
            parse_display("velocity://proxy/?x=1"),
            Some((InternalPage::Proxy, String::new()))
        );
        // About Velocity is a section of the settings.
        for about in [
            "velocity://about",
            "velocity://About/",
            "velocity://about/x",
        ] {
            assert_eq!(
                parse_display(about),
                Some((InternalPage::Settings, "about".into())),
                "{about}"
            );
        }
        assert_eq!(
            display_to_platform(WIN, "velocity://about").unwrap(),
            "https://velocity-internal.localhost/pages/settings.html#about"
        );
        assert_eq!(parse_display("velocity://unknown"), None);
        assert_eq!(parse_display("velocity://settings/../x"), None);
        assert_eq!(parse_display("velocity://settings/a/b"), None);
        assert_eq!(parse_display("https://example.com"), None);
        assert_eq!(parse_display("velocity:"), None);
    }

    #[test]
    fn platform_urls_per_flavor() {
        assert_eq!(
            display_to_platform(WIN, "velocity://settings/privacy").unwrap(),
            "https://velocity-internal.localhost/pages/settings.html#privacy"
        );
        assert_eq!(
            display_to_platform(KIT, "velocity://newtab").unwrap(),
            "velocity-internal://localhost/pages/newtab.html"
        );
    }

    #[test]
    fn display_roundtrip() {
        for flavor in [WIN, KIT] {
            for page in InternalPage::ALL {
                if page == InternalPage::Error {
                    continue;
                }
                let platform = platform_url(flavor, page, "", "");
                assert_eq!(platform_to_display(flavor, &platform), page.display_url());
            }
            let platform = platform_url(flavor, InternalPage::Settings, "proxy", "");
            assert_eq!(
                platform_to_display(flavor, &platform),
                "velocity://settings/proxy"
            );
        }
        assert_eq!(
            platform_to_display(WIN, "https://example.com/a?b#c"),
            "https://example.com/a?b#c"
        );
    }

    /// The settings page writes its section into its own address (what
    /// follows "#", nothing for the first section). That address, with the
    /// query of the interface, is what the tab shows, what `page.init` reads
    /// the section from after a reload, and what the menu compares with
    /// before it opens a section.
    #[test]
    fn a_section_written_by_the_page_is_the_tabs_address() {
        let query =
            "theme=dark&accent=violet&lang=ru&density=comfortable&frame=custom&platform=windows";
        for flavor in [WIN, KIT] {
            let shown = platform_url(flavor, InternalPage::Settings, "", query);
            for section in ["privacy", "about", "import", "downloads"] {
                let written = format!("{shown}#{section}");
                let display = platform_to_display(flavor, &written);
                assert_eq!(display, format!("velocity://settings/{section}"));
                assert_eq!(
                    parse_display(&display),
                    Some((InternalPage::Settings, section.to_string()))
                );
                assert_eq!(
                    platform_url(flavor, InternalPage::Settings, section, query),
                    written
                );
            }
            // The first section has no name in the address.
            assert_eq!(platform_to_display(flavor, &shown), "velocity://settings");
            assert_eq!(
                parse_display("velocity://settings"),
                Some((InternalPage::Settings, String::new()))
            );
        }
    }

    #[test]
    fn origin_classification_is_exact() {
        assert_eq!(
            classify_origin(WIN, "https://velocity-ui.localhost/chrome.html"),
            OriginKind::Ui
        );
        assert_eq!(
            classify_origin(
                WIN,
                "https://velocity-internal.localhost/pages/history.html?x=1"
            ),
            OriginKind::Internal(Some(InternalPage::History))
        );
        assert_eq!(
            classify_origin(WIN, "https://velocity-internal.localhost/other.js"),
            OriginKind::Internal(None)
        );
        // Look-alike hosts, ports, schemes and userinfo tricks are the open web.
        for hostile in [
            "https://velocity-internal.localhost.evil.com/pages/settings.html",
            "https://velocity-internal.localhost:8443/pages/settings.html",
            "http://velocity-internal.localhost/pages/settings.html",
            "https://velocity-internal.evil.com/pages/settings.html",
            "https://velocity-internal.localhost@evil.com/pages/settings.html",
            "https://evil.com/https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-ui.localhost.evil.com/chrome.html",
            "https://xvelocity-ui.localhost/chrome.html",
            "velocity-internal://localhost/pages/settings.html",
            "about:blank",
            "",
        ] {
            assert_eq!(classify_origin(WIN, hostile), OriginKind::Web, "{hostile}");
        }
        assert_eq!(
            classify_origin(KIT, "velocity-internal://localhost/pages/settings.html"),
            OriginKind::Internal(Some(InternalPage::Settings))
        );
        assert_eq!(
            classify_origin(
                KIT,
                "velocity-internal://localhost.evil/pages/settings.html"
            ),
            OriginKind::Web
        );
        assert_eq!(
            classify_origin(
                KIT,
                "https://velocity-internal.localhost/pages/settings.html"
            ),
            OriginKind::Web
        );
    }

    #[test]
    fn request_asset_paths() {
        assert_eq!(
            asset_path_of_request(
                INTERNAL_PROTOCOL,
                "velocity-internal://localhost/pages/newtab.html?x#y"
            ),
            Some("pages/newtab.html".into())
        );
        assert_eq!(
            asset_path_of_request(UI_PROTOCOL, "velocity-ui://localhost/js/chrome.js"),
            Some("js/chrome.js".into())
        );
        // Hosts other than localhost (real sites whose first label collides
        // with the protocol name) are never served.
        assert_eq!(
            asset_path_of_request(
                INTERNAL_PROTOCOL,
                "velocity-internal://evil.com/pages/newtab.html"
            ),
            None
        );
        for hostile in [
            "velocity-internal://localhost/../secret",
            "velocity-internal://localhost/pages/../../x",
            "velocity-internal://localhost/pages//x",
            "velocity-internal://localhost/",
            "velocity-internal://localhost",
            "velocity-internal://localhost/a%2f..%2fb",
            "velocity-internal://localhost/C:\\windows",
            "other://localhost/pages/newtab.html",
        ] {
            assert_eq!(
                asset_path_of_request(INTERNAL_PROTOCOL, hostile),
                None,
                "{hostile}"
            );
        }
    }

    #[test]
    fn error_page_roundtrip() {
        let failed = "https://example.com/a?b=1&c=<script>#frag";
        let url = error_page_url(WIN, failed, "dns", "ERR_NAME_NOT_RESOLVED");
        assert!(url.starts_with("https://velocity-internal.localhost/pages/error.html?"));
        let info = parse_error_page_url(WIN, &url).unwrap();
        assert_eq!(info.failed_url, failed);
        assert_eq!(info.code, "dns");
        assert_eq!(platform_to_display(WIN, &url), failed);
        assert_eq!(
            parse_error_page_url(WIN, "https://example.com/pages/error.html?url=x"),
            None
        );
        assert!(!InternalPage::Error.user_navigable());
    }

    #[test]
    fn the_error_page_presents_only_real_addresses() {
        // A local file that failed to open is still the address of the tab.
        let url = error_page_url(WIN, "file:///C:/missing.html", "not_found", "");
        assert_eq!(platform_to_display(WIN, &url), "file:///C:/missing.html");
        // Remote SMB / network-share file URLs must not be presented either.
        for remote in [
            "file://server/share/page.html",
            "file:////server/share/page.html",
            "file:///%5C%5Cserver%5Cshare",
            "file://localhost/C:/page.html",
        ] {
            let url = error_page_url(WIN, remote, "not_found", "");
            assert_eq!(
                platform_to_display(WIN, &url),
                "velocity://error",
                "{remote}"
            );
        }
        // Anything else is not an address a tab can be at. It must not reach
        // the address bar or the saved session, from where it would be loaded
        // again on the browser's own authority.
        for hostile in [
            "data:text/html,<script>alert(1)</script>",
            "javascript:alert(1)",
            "edge://settings",
            "https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-ui.localhost/chrome.html",
            "velocity-internal://localhost/pages/settings.html",
            "velocity://settings",
            "about:blank",
            "not a url",
            "",
        ] {
            for flavor in [WIN, KIT] {
                let url = error_page_url(flavor, hostile, "dns", "");
                assert_eq!(
                    platform_to_display(flavor, &url),
                    "velocity://error",
                    "{hostile}"
                );
            }
        }
    }

    #[test]
    fn reserved_origins_are_recognized_in_every_spelling() {
        for reserved in [
            "https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-ui.localhost/chrome.html",
            "HTTPS://VELOCITY-INTERNAL.LOCALHOST/pages/settings.html",
            // Forms `classify_origin` rightly does not trust, and which must
            // not pass for ordinary sites either.
            "https://velocity-internal.localhost./pages/settings.html",
            "https://velocity-internal.localhost:8443/pages/settings.html",
            "https://user@velocity-internal.localhost/pages/error.html?url=x",
            "https://user:pass@velocity-ui.localhost/chrome.html",
            "http://velocity-internal.localhost/pages/settings.html",
            "ws://velocity-internal.localhost/socket",
            "https://velocity%2Dinternal.localhost/pages/settings.html",
            "https:velocity-internal.localhost/pages/settings.html",
            "https:\\\\velocity-internal.localhost\\pages\\settings.html",
            "  https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-inter\tnal.localhost/pages/settings.html",
            "velocity-internal://localhost/pages/settings.html",
            "velocity-internal://evil/pages/settings.html",
            "VELOCITY-UI://localhost/chrome.html",
            // Unparsable, but naming a reserved host.
            "https://velocity-internal.localhost:port/",
        ] {
            assert!(targets_reserved_origin(reserved), "{reserved}");
        }
        for ordinary in [
            "https://example.com/",
            "https://example.com/?next=https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-internal.localhost.evil.com/pages/settings.html",
            "https://velocity-internal.evil.com/",
            "https://xvelocity-internal.localhost/",
            "https://localhost/velocity-internal.localhost",
            "http://127.0.0.1:8080/",
            "file:///C:/velocity-internal.localhost/x.html",
            "about:blank",
            "mailto:someone@velocity-internal.localhost",
            "",
        ] {
            assert!(!targets_reserved_origin(ordinary), "{ordinary}");
        }
    }

    #[test]
    fn origin_str_matches_origin_and_section_length_bounds() {
        for flavor in [WIN, KIT] {
            for proto in [INTERNAL_PROTOCOL, UI_PROTOCOL, "custom-proto"] {
                assert_eq!(flavor.origin_str(proto).as_ref(), flavor.origin(proto));
            }
        }
        let max_section = "a".repeat(64);
        let too_long = "a".repeat(65);
        assert_eq!(
            parse_display(&format!("velocity://settings/{max_section}")),
            Some((InternalPage::Settings, max_section.clone()))
        );
        assert_eq!(
            parse_display(&format!("velocity://settings/{too_long}")),
            None
        );
        assert_eq!(
            platform_to_display(
                KIT,
                &format!("velocity-internal://localhost/pages/settings.html#{too_long}")
            ),
            "velocity://settings"
        );
        assert_eq!(
            platform_to_display(
                KIT,
                "velocity-internal://localhost/pages/settings.html#../x"
            ),
            "velocity://settings"
        );
        assert_eq!(
            asset_path_of_request(
                INTERNAL_PROTOCOL,
                "velocity-internal://localhost./pages/newtab.html"
            ),
            None
        );
    }
}
