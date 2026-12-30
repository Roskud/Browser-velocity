//! What a tab is allowed to navigate to, and which external applications a
//! page may ask the system to launch.

use crate::navigation::{
    internal::{classify_origin, targets_reserved_origin, OriginKind, UrlFlavor},
    is_local_file_url,
};

/// Outcome of checking a top-level navigation in a tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDecision {
    Allow,
    Deny(DenyReason),
    /// Not a web navigation: the URL names an external application protocol
    /// (`mailto:`, `zoommtg:` ...). Subject to [`decide_external`].
    External,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DenyReason {
    /// A web page tried to open one of the browser's own pages.
    InternalFromWeb,
    /// The trusted UI bundle is never shown in a tab.
    UiOrigin,
    ScriptUrl,
    /// `file:` navigation that the user did not initiate, or file access is
    /// turned off.
    LocalFile,
    /// Top-level `data:` documents opened by a page (phishing vector).
    DataUrl,
    /// Privileged engine pages (`edge://`) opened by a page.
    EnginePage,
}

#[derive(Clone, Copy, Debug)]
pub struct NavContext<'a> {
    /// Platform URL of the document currently shown in the tab.
    pub current_url: &'a str,
    /// The browser itself started this navigation (typed address, bookmark,
    /// session restore, error page) rather than the page's content - or the
    /// server's: a redirect is never browser-initiated, whatever started the
    /// request that was redirected.
    pub browser_initiated: bool,
    pub file_urls_enabled: bool,
    pub flavor: UrlFlavor,
}

fn trim_whatwg(url: &str) -> &str {
    url.trim_matches(|c: char| c <= ' ')
}

fn scheme_of(url: &str) -> Option<std::borrow::Cow<'_, str>> {
    let url = trim_whatwg(url);
    let colon = url.find(':')?;
    let raw = &url[..colon];
    if raw.is_empty() {
        return None;
    }
    let bytes = raw.as_bytes();
    if bytes[0].is_ascii_lowercase()
        && bytes[1..].iter().all(|b| {
            b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'+' | b'.' | b'-')
        })
    {
        return Some(std::borrow::Cow::Borrowed(raw));
    }
    let mut scheme = String::with_capacity(colon.min(64));
    for c in raw.chars() {
        // WHATWG URL parsing ignores ASCII tab/LF/CR anywhere in the scheme.
        if matches!(c, '\t' | '\n' | '\r') {
            continue;
        }
        if scheme.is_empty() {
            if !c.is_ascii_alphabetic() {
                return None;
            }
        } else if !(c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')) {
            return None;
        }
        scheme.push(c.to_ascii_lowercase());
    }
    (!scheme.is_empty()).then_some(std::borrow::Cow::Owned(scheme))
}

/// Decides whether a tab may navigate its top-level document to `target`.
pub fn decide_navigation(target: &str, ctx: &NavContext<'_>) -> NavDecision {
    let target = trim_whatwg(target);
    // Internal origins first: on Windows they are ordinary https:// URLs.
    match classify_origin(ctx.flavor, target) {
        OriginKind::Ui => return NavDecision::Deny(DenyReason::UiOrigin),
        OriginKind::Internal(_) => {
            // Only the browser opens its own pages. What the tab currently
            // shows does not matter: while an internal page is still on
            // screen, the navigation in flight may already be a server's
            // redirect, and its target - query string included - is the
            // server's choice. Internal pages themselves never navigate;
            // they ask the browser to.
            return if ctx.browser_initiated {
                NavDecision::Allow
            } else {
                NavDecision::Deny(DenyReason::InternalFromWeb)
            };
        }
        OriginKind::Web => {}
    }
    // Any other spelling of the browser's own origins (a dot after the host,
    // a port, credentials, another scheme) is not a web address either, and
    // nobody is sent there - not even the browser.
    if targets_reserved_origin(target) {
        return NavDecision::Deny(DenyReason::InternalFromWeb);
    }
    let Some(scheme) = scheme_of(target) else {
        // Not an absolute URL; the engine will not navigate anywhere useful.
        return NavDecision::Allow;
    };
    match scheme.as_ref() {
        "http" | "https" | "blob" => NavDecision::Allow,
        "about" => NavDecision::Allow,
        "javascript" | "vbscript" => NavDecision::Deny(DenyReason::ScriptUrl),
        "data" => {
            if ctx.browser_initiated {
                NavDecision::Allow
            } else {
                NavDecision::Deny(DenyReason::DataUrl)
            }
        }
        "file" => {
            // A local page may link to other local files. Network shares are
            // refused for everyone: see `is_local_file_url`.
            let from_file = scheme_of(ctx.current_url).as_deref() == Some("file");
            if ctx.file_urls_enabled
                && (ctx.browser_initiated || from_file)
                && is_local_file_url(target)
            {
                NavDecision::Allow
            } else {
                NavDecision::Deny(DenyReason::LocalFile)
            }
        }
        "view-source" => {
            if ctx.browser_initiated {
                NavDecision::Allow
            } else {
                NavDecision::Deny(DenyReason::EnginePage)
            }
        }
        // A page of an extension is opened by the browser, or by another
        // page of the same extension - never by a website, which could
        // hand it an address of its own making.
        "chrome-extension" => {
            let same_extension =
                crate::extensions::id::extension_of_url(target).is_some_and(|extension| {
                    crate::extensions::id::extension_of_url(ctx.current_url) == Some(extension)
                });
            if ctx.browser_initiated || same_extension {
                NavDecision::Allow
            } else {
                NavDecision::Deny(DenyReason::EnginePage)
            }
        }
        "edge" | "chrome" | "devtools" | "chrome-untrusted" => {
            if ctx.browser_initiated {
                NavDecision::Allow
            } else {
                NavDecision::Deny(DenyReason::EnginePage)
            }
        }
        // Custom-protocol names on non-Windows flavors that did not classify
        // as internal above (wrong host) are refused outright.
        s if s == crate::navigation::INTERNAL_PROTOCOL || s == crate::navigation::UI_PROTOCOL => {
            NavDecision::Deny(DenyReason::InternalFromWeb)
        }
        "velocity" => NavDecision::Deny(DenyReason::InternalFromWeb),
        _ => NavDecision::External,
    }
}

/// What to do with a request to launch an external application.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExternalDecision {
    /// Never launch.
    Block,
    /// Let the engine ask the user (its standard "open this application?"
    /// confirmation). The browser never launches anything silently.
    Prompt,
}

/// Protocol handlers with a history of abuse for code execution or for
/// driving privileged system components from a web page.
const BLOCKED_EXTERNAL_SCHEMES: &[&str] = &[
    "ms-msdt",
    "search-ms",
    "search",
    "ms-search",
    "ms-officecmd",
    "ms-appinstaller",
    "ms-cxh",
    "ms-cxh-full",
    "ms-availablenetworks",
    "ms-phone",
    "shell",
    "file",
    "res",
    "mk",
    "its",
    "ms-its",
    "mhtml",
    "jar",
    "vbscript",
    "javascript",
    "data",
    "ldap",
    "hcp",
    "ms-help",
    "help",
    "windowsdefender",
    "wscript",
    "cscript",
    "powershell",
    "cmd",
    "explorer.assocprotocol.search-ms",
];

/// Decides whether an external protocol launch may proceed to the user
/// confirmation.
///
/// Non-user-initiated launches (such as OAuth redirects or VPN deep-link
/// callbacks) are still sent to the browser's confirmation prompt rather than
/// silently blocked, because nothing is ever launched without user consent or
/// an explicit per-site "always allow" choice.
pub fn decide_external(url: &str, _user_initiated: bool) -> ExternalDecision {
    // Reject ambiguous shell input before normalizing the scheme.
    if url.len() > 16384
        || url != url.trim()
        || url.chars().any(char::is_control)
        || url.contains('"')
        || url.split_once(':').is_none_or(|(scheme, body)| {
            scheme.len() <= 1 || scheme.len() > 128 || body.trim().is_empty()
        })
    {
        return ExternalDecision::Block;
    }
    let Some(scheme) = scheme_of(url) else {
        return ExternalDecision::Block;
    };
    if BLOCKED_EXTERNAL_SCHEMES.contains(&scheme.as_ref()) {
        return ExternalDecision::Block;
    }
    ExternalDecision::Prompt
}

/// Per-origin sliding-window limiter for external protocol confirmation prompts.
///
/// Prevents a hostile page from flooding the user with repeated prompts, with
/// a stricter cap for non-user-initiated launches.
pub struct ExternalPromptLimiter {
    max_prompts: usize,
    window: std::time::Duration,
    history: std::collections::HashMap<String, Vec<std::time::Instant>>,
}

impl ExternalPromptLimiter {
    pub const DEFAULT_MAX_PROMPTS: usize = 3;
    pub const DEFAULT_WINDOW: std::time::Duration = std::time::Duration::from_secs(10);
    const MAX_TRACKED_ORIGINS: usize = 128;
    const MAX_ORIGIN_LEN: usize = 512;

    pub fn new(max_prompts: usize, window: std::time::Duration) -> Self {
        Self {
            max_prompts,
            window,
            history: std::collections::HashMap::new(),
        }
    }

    pub fn allow(&mut self, origin: &str, user_initiated: bool) -> bool {
        self.allow_at(origin, user_initiated, std::time::Instant::now())
    }

    pub fn allow_at(
        &mut self,
        origin: &str,
        user_initiated: bool,
        now: std::time::Instant,
    ) -> bool {
        let cap = if user_initiated {
            self.max_prompts
        } else {
            self.max_prompts.min(1)
        };
        if cap == 0 || origin.len() > Self::MAX_ORIGIN_LEN {
            return false;
        }
        let window = self.window;
        if self.history.len() >= Self::MAX_TRACKED_ORIGINS && !self.history.contains_key(origin) {
            self.history.retain(|_, times| {
                times.retain(|&t| now.saturating_duration_since(t) < window);
                !times.is_empty()
            });
            if self.history.len() >= Self::MAX_TRACKED_ORIGINS {
                return false;
            }
        }
        let entries = self.history.entry(origin.to_string()).or_default();
        entries.retain(|&t| now.saturating_duration_since(t) < window);
        if entries.len() >= cap {
            return false;
        }
        entries.push(now);
        true
    }
}

impl Default for ExternalPromptLimiter {
    fn default() -> Self {
        Self::new(Self::DEFAULT_MAX_PROMPTS, Self::DEFAULT_WINDOW)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: UrlFlavor = UrlFlavor::HttpsLocalhost;
    const KIT: UrlFlavor = UrlFlavor::CustomScheme;
    const WEB: &str = "https://example.com/page";
    const INTERNAL: &str = "https://velocity-internal.localhost/pages/settings.html";

    fn ctx(current: &str, browser_initiated: bool) -> NavContext<'_> {
        NavContext {
            current_url: current,
            browser_initiated,
            file_urls_enabled: true,
            flavor: WIN,
        }
    }

    #[test]
    fn ordinary_web_navigation() {
        for target in [
            "https://other.example/",
            "http://plain.example/",
            "about:blank",
            "blob:https://example.com/uuid",
        ] {
            assert_eq!(
                decide_navigation(target, &ctx(WEB, false)),
                NavDecision::Allow,
                "{target}"
            );
        }
    }

    #[test]
    fn web_pages_cannot_open_internal_pages() {
        let hostile = [
            "https://velocity-internal.localhost/pages/settings.html",
            "https://velocity-internal.localhost/pages/proxy.html?x=1#y",
            "HTTPS://VELOCITY-INTERNAL.LOCALHOST/pages/settings.html",
        ];
        for target in hostile {
            assert_eq!(
                decide_navigation(target, &ctx(WEB, false)),
                NavDecision::Deny(DenyReason::InternalFromWeb),
                "{target}"
            );
            // ...but the browser itself can.
            assert_eq!(
                decide_navigation(target, &ctx(WEB, true)),
                NavDecision::Allow
            );
        }
        assert_eq!(
            decide_navigation("velocity://settings", &ctx(WEB, false)),
            NavDecision::Deny(DenyReason::InternalFromWeb)
        );
    }

    #[test]
    fn showing_an_internal_page_gives_the_next_navigation_no_rights() {
        // The user is on the new tab page and goes to a site. The site's
        // server answers with a redirect to the error page, with a "failed
        // address" of its own choosing. At that moment the tab still shows
        // the internal page.
        for target in [
            "https://velocity-internal.localhost/pages/error.html?url=data%3Atext%2Fhtml%2Cx&code=dns",
            "https://velocity-internal.localhost/pages/settings.html#proxy",
            "https://velocity-internal.localhost/pages/proxy.html?import=1",
        ] {
            assert_eq!(
                decide_navigation(target, &ctx(INTERNAL, false)),
                NavDecision::Deny(DenyReason::InternalFromWeb),
                "{target}"
            );
        }
    }

    #[test]
    fn other_spellings_of_the_browsers_origins_are_refused_for_everyone() {
        for target in [
            "https://velocity-internal.localhost./pages/settings.html",
            "https://velocity-internal.localhost:443/pages/settings.html",
            "https://velocity-internal.localhost:8443/pages/settings.html",
            "https://user@velocity-internal.localhost/pages/error.html?url=x",
            "http://velocity-internal.localhost/pages/settings.html",
            "https://velocity-ui.localhost./chrome.html",
            "https://velocity%2Dinternal.localhost/pages/settings.html",
        ] {
            for (current, initiated) in [
                (WEB, false),
                (WEB, true),
                (INTERNAL, false),
                (INTERNAL, true),
            ] {
                let decision = decide_navigation(target, &ctx(current, initiated));
                assert!(
                    matches!(decision, NavDecision::Deny(_)),
                    "{target} from {current} (browser: {initiated}): {decision:?}"
                );
            }
        }
        // The canonical form with the default port spelled out is the same
        // origin to the engine; the browser never produces it, so it is
        // refused rather than trusted.
        assert_eq!(
            decide_navigation(
                "https://velocity-internal.localhost:443/pages/settings.html",
                &ctx(WEB, true)
            ),
            NavDecision::Deny(DenyReason::InternalFromWeb)
        );
    }

    #[test]
    fn ui_bundle_never_loads_in_a_tab() {
        for initiated in [false, true] {
            assert_eq!(
                decide_navigation(
                    "https://velocity-ui.localhost/chrome.html",
                    &ctx(INTERNAL, initiated)
                ),
                NavDecision::Deny(DenyReason::UiOrigin)
            );
        }
        let kit = NavContext {
            current_url: "https://example.com/",
            browser_initiated: false,
            file_urls_enabled: true,
            flavor: KIT,
        };
        assert_eq!(
            decide_navigation("velocity-ui://localhost/chrome.html", &kit),
            NavDecision::Deny(DenyReason::UiOrigin)
        );
        assert_eq!(
            decide_navigation("velocity-internal://localhost/pages/settings.html", &kit),
            NavDecision::Deny(DenyReason::InternalFromWeb)
        );
        // Wrong host on the custom scheme is refused too.
        assert_eq!(
            decide_navigation("velocity-internal://evil/pages/settings.html", &kit),
            NavDecision::Deny(DenyReason::InternalFromWeb)
        );
    }

    #[test]
    fn script_and_data_urls() {
        assert_eq!(
            decide_navigation("javascript:alert(1)", &ctx(WEB, true)),
            NavDecision::Deny(DenyReason::ScriptUrl)
        );
        assert_eq!(
            decide_navigation("data:text/html,<h1>x</h1>", &ctx(WEB, false)),
            NavDecision::Deny(DenyReason::DataUrl)
        );
        assert_eq!(
            decide_navigation("data:text/html,x", &ctx(WEB, true)),
            NavDecision::Allow
        );
    }

    #[test]
    fn local_files() {
        let target = "file:///C:/Users/me/secret.txt";
        assert_eq!(
            decide_navigation(target, &ctx(WEB, false)),
            NavDecision::Deny(DenyReason::LocalFile)
        );
        assert_eq!(
            decide_navigation(target, &ctx(WEB, true)),
            NavDecision::Allow
        );
        assert_eq!(
            decide_navigation(target, &ctx("file:///C:/index.html", false)),
            NavDecision::Allow
        );
        let disabled = NavContext {
            file_urls_enabled: false,
            ..ctx(WEB, true)
        };
        assert_eq!(
            decide_navigation(target, &disabled),
            NavDecision::Deny(DenyReason::LocalFile)
        );
    }

    #[test]
    fn network_shares_are_never_opened() {
        // Not typed by the user, not linked from a local page.
        for target in [
            "file://server/share/page.html",
            "file://10.0.0.5/c$/secret.txt",
            "file:////server/share/page.html",
            "file:///%5C%5Cserver%5Cshare%5Cpage.html",
        ] {
            for (current, initiated) in [
                (WEB, true),
                (WEB, false),
                ("file:///C:/index.html", false),
                ("file:///C:/index.html", true),
            ] {
                assert_eq!(
                    decide_navigation(target, &ctx(current, initiated)),
                    NavDecision::Deny(DenyReason::LocalFile),
                    "{target} from {current}"
                );
            }
        }
    }

    #[test]
    fn pages_of_an_extension_are_opened_by_the_browser_or_by_that_extension() {
        let own = format!("chrome-extension://{}/options.html", "a".repeat(32));
        let own_other = format!("chrome-extension://{}/more.html?x=1", "a".repeat(32));
        let foreign = format!("chrome-extension://{}/options.html", "b".repeat(32));
        // The browser itself.
        assert_eq!(decide_navigation(&own, &ctx(WEB, true)), NavDecision::Allow);
        // A page of the same extension.
        assert_eq!(
            decide_navigation(&own_other, &ctx(&own, false)),
            NavDecision::Allow
        );
        // A website, an internal page's content, a page of another
        // extension: none of them.
        for current in [WEB, INTERNAL, foreign.as_str(), "about:blank"] {
            assert_eq!(
                decide_navigation(&own, &ctx(current, false)),
                NavDecision::Deny(DenyReason::EnginePage),
                "{current}"
            );
        }
        // An address that only resembles one.
        let odd = "chrome-extension://not-an-identifier/x.html";
        assert_eq!(
            decide_navigation(odd, &ctx(odd, false)),
            NavDecision::Deny(DenyReason::EnginePage)
        );
        // A page of an extension can go to the web like any page.
        assert_eq!(
            decide_navigation(WEB, &ctx(&own, false)),
            NavDecision::Allow
        );
        assert_eq!(
            decide_navigation(INTERNAL, &ctx(&own, false)),
            NavDecision::Deny(DenyReason::InternalFromWeb)
        );
    }

    #[test]
    fn engine_pages_only_by_hand() {
        for target in [
            "edge://gpu",
            "chrome://version",
            "view-source:https://example.com/",
            "devtools://x",
        ] {
            assert_eq!(
                decide_navigation(target, &ctx(WEB, false)),
                NavDecision::Deny(DenyReason::EnginePage),
                "{target}"
            );
            assert_eq!(
                decide_navigation(target, &ctx(WEB, true)),
                NavDecision::Allow
            );
        }
    }

    #[test]
    fn shell_rejects_ambiguous_protocol_arguments() {
        for target in [
            "x:\\file",
            "tel:",
            " mailto:a@b",
            "zoommtg://x\r\n",
            "tg:abc\"def",
            "tg:ab\0cd",
        ] {
            assert_eq!(decide_external(target, true), ExternalDecision::Block);
        }
    }

    #[test]
    fn external_protocols() {
        for target in [
            "mailto:someone@example.com",
            "tel:+1234567",
            "zoommtg://zoom.us/join?x=1",
            "ms-msdt:/id x",
        ] {
            assert_eq!(
                decide_navigation(target, &ctx(WEB, false)),
                NavDecision::External,
                "{target}"
            );
        }
        assert_eq!(
            decide_external("mailto:someone@example.com", true),
            ExternalDecision::Prompt
        );
        assert_eq!(
            decide_external("zoommtg://zoom.us/join", true),
            ExternalDecision::Prompt
        );
        // Redirects / non-gesture launches (e.g. OAuth callbacks) still prompt
        // instead of failing the page; dangerous schemes stay blocked.
        assert_eq!(
            decide_external("mailto:someone@example.com", false),
            ExternalDecision::Prompt
        );
        assert_eq!(
            decide_external("ms-msdt:/id x", false),
            ExternalDecision::Block
        );
        // Known-dangerous handlers: never, in any case.
        for target in [
            "ms-msdt:/id PCWDiagnostic /skip force /param \"IT_RebrowseForFile=x\"",
            "MS-MSDT:/id x",
            "search-ms:query=x&crumb=location:\\\\evil\\share",
            "ms-officecmd:{\"id\":3}",
            "ms-appinstaller:?source=https://evil.example/app.msix",
            "shell:::{x}",
            "file:///C:/Windows/System32/calc.exe",
            "javascript:alert(1)",
        ] {
            assert_eq!(
                decide_external(target, true),
                ExternalDecision::Block,
                "{target}"
            );
        }
        assert_eq!(
            decide_external("no scheme here", true),
            ExternalDecision::Block
        );
        assert_eq!(
            decide_external(&format!("tel:{}", "1".repeat(20000)), true),
            ExternalDecision::Block
        );
    }

    #[test]
    fn external_prompt_limiter_caps_bursts_and_non_gesture_prompts() {
        use std::time::{Duration, Instant};

        let mut limiter = ExternalPromptLimiter::new(3, Duration::from_secs(10));
        let start = Instant::now();
        // Non-user-initiated launches allow at most 1 prompt per window per origin.
        assert!(limiter.allow_at("https://a.example", false, start));
        assert!(!limiter.allow_at("https://a.example", false, start + Duration::from_secs(1)));
        // User-initiated launches share the same history up to max_prompts (3).
        assert!(limiter.allow_at("https://a.example", true, start + Duration::from_secs(2)));
        assert!(limiter.allow_at("https://a.example", true, start + Duration::from_secs(3)));
        assert!(!limiter.allow_at("https://a.example", true, start + Duration::from_secs(4)));
        // Another origin has its own budget.
        assert!(limiter.allow_at("https://b.example", false, start + Duration::from_secs(4)));
        // After the window expires for all three timestamps (t=0, 2, 3), prompts are allowed again.
        assert!(limiter.allow_at("https://a.example", false, start + Duration::from_secs(14)));
    }

    #[test]
    fn scheme_of_and_policies_handle_leading_controls_and_embedded_tabs() {
        for tricky in [
            " javascript:alert(1)",
            "\x01javascript:alert(1)",
            "java\tscript:alert(1)",
            "java\r\nscript:alert(1)",
            "\t\nvbscript:msgbox(1)",
        ] {
            assert_eq!(
                decide_navigation(tricky, &ctx(WEB, false)),
                NavDecision::Deny(DenyReason::ScriptUrl),
                "{tricky:?}"
            );
            assert_eq!(
                decide_external(tricky, true),
                ExternalDecision::Block,
                "{tricky:?}"
            );
        }
        for tricky_internal in [
            "  https://velocity-internal.localhost/pages/settings.html",
            "\x09https://velocity-ui.localhost/chrome.html",
        ] {
            assert!(
                matches!(
                    decide_navigation(tricky_internal, &ctx(WEB, false)),
                    NavDecision::Deny(_)
                ),
                "{tricky_internal:?}"
            );
        }
        for tricky_ext in ["  ms-msdt:/id x", "m\ts-msdt:/id x", "\nsearch-ms:query=x"] {
            assert_eq!(
                decide_external(tricky_ext, true),
                ExternalDecision::Block,
                "{tricky_ext:?}"
            );
        }
        assert_eq!(
            decide_navigation("  data:text/html,hi", &ctx(WEB, false)),
            NavDecision::Deny(DenyReason::DataUrl)
        );
        assert_eq!(
            decide_navigation("\tfile:///C:/secret.txt", &ctx(WEB, false)),
            NavDecision::Deny(DenyReason::LocalFile)
        );
    }

    #[test]
    fn external_prompt_limiter_bounds_tracked_origins_and_evicts_expired() {
        use std::time::{Duration, Instant};

        let mut limiter = ExternalPromptLimiter::new(2, Duration::from_secs(5));
        let start = Instant::now();
        for i in 0..ExternalPromptLimiter::MAX_TRACKED_ORIGINS {
            let origin = format!("https://o{i}.example");
            assert!(limiter.allow_at(&origin, false, start));
        }
        // Full map rejects new origin while all entries are still active.
        assert!(!limiter.allow_at(
            "https://overflow.example",
            false,
            start + Duration::from_secs(1)
        ));
        // Once the window expires, eviction frees space for the new origin.
        assert!(limiter.allow_at(
            "https://overflow.example",
            false,
            start + Duration::from_secs(6)
        ));
        // Overlong origin keys are rejected without allocating map entries.
        let huge_origin = format!("https://{}.example", "a".repeat(600));
        assert!(!limiter.allow_at(&huge_origin, true, start + Duration::from_secs(6)));
    }

    #[test]
    fn external_policy_blocks_script_hosts_and_zero_budget_limiter() {
        use std::time::{Duration, Instant};

        for scheme in [
            "powershell:Get-Date",
            "cmd:/c calc",
            "wscript:evil.vbs",
            "cscript:evil.js",
            "ldap://evil.example/dc=a",
            "ms-help://topic",
            "windowsdefender://scan",
        ] {
            assert_eq!(
                decide_external(scheme, true),
                ExternalDecision::Block,
                "{scheme}"
            );
        }
        let mut zero = ExternalPromptLimiter::new(0, Duration::from_secs(10));
        let now = Instant::now();
        assert!(!zero.allow_at("https://a.example", true, now));
        let mut empty_origin = ExternalPromptLimiter::new(2, Duration::from_secs(10));
        assert!(empty_origin.allow_at("", false, now));
        assert!(!empty_origin.allow_at("", false, now));
    }

    #[test]
    fn decide_external_rejects_long_schemes_whitespace_quotes_and_oversized_urls() {
        let long_scheme = format!("{}:payload", "a".repeat(129));
        let exact_scheme = format!("{}:payload", "a".repeat(128));
        let over_limit = format!("tg:{}", "a".repeat(16_384));
        let nbsp = "\u{00a0}mailto:a@b.example";
        for bad in [
            "c:/Windows/System32/cmd.exe",
            "C:\\Windows\\notepad.exe",
            "://missing-scheme",
            "mailto:   ",
            "tg:resolve?domain=foo ",
            " tg:resolve?domain=foo",
            "tg:\"quoted\"",
            "tg:line1\nline2",
            "tg:tab\there",
            long_scheme.as_str(),
            over_limit.as_str(),
            nbsp,
        ] {
            assert_eq!(
                decide_external(bad, true),
                ExternalDecision::Block,
                "{bad:?}"
            );
        }
        assert_eq!(
            decide_external(&exact_scheme, true),
            ExternalDecision::Prompt
        );
        assert_eq!(
            decide_external("tg://resolve?domain=velocity", true),
            ExternalDecision::Prompt
        );
        // `scheme_of` handles >64-byte schemes cleanly without truncation issues.
        assert_eq!(
            scheme_of(&format!("{}:x", "s".repeat(100))).as_deref(),
            Some("s".repeat(100).as_str())
        );
    }
}
