//! What a tab is allowed to navigate to, and which external applications a
//! page may ask the system to launch.

use crate::navigation::internal::{classify_origin, OriginKind, UrlFlavor};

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
    /// session restore, error page) rather than the page's content.
    pub browser_initiated: bool,
    pub file_urls_enabled: bool,
    pub flavor: UrlFlavor,
}

fn scheme_of(url: &str) -> Option<String> {
    let colon = url.find(':')?;
    let scheme = &url[..colon];
    let mut chars = scheme.chars();
    let first = chars.next()?;
    (first.is_ascii_alphabetic()
        && chars.all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '.' | '-')))
    .then(|| scheme.to_ascii_lowercase())
}

/// Decides whether a tab may navigate its top-level document to `target`.
pub fn decide_navigation(target: &str, ctx: &NavContext<'_>) -> NavDecision {
    // Internal origins first: on Windows they are ordinary https:// URLs.
    match classify_origin(ctx.flavor, target) {
        OriginKind::Ui => return NavDecision::Deny(DenyReason::UiOrigin),
        OriginKind::Internal(_) => {
            let from_internal = matches!(
                classify_origin(ctx.flavor, ctx.current_url),
                OriginKind::Internal(_)
            );
            return if ctx.browser_initiated || from_internal {
                NavDecision::Allow
            } else {
                NavDecision::Deny(DenyReason::InternalFromWeb)
            };
        }
        OriginKind::Web => {}
    }
    let Some(scheme) = scheme_of(target) else {
        // Not an absolute URL; the engine will not navigate anywhere useful.
        return NavDecision::Allow;
    };
    match scheme.as_str() {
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
            let from_file = scheme_of(ctx.current_url).as_deref() == Some("file");
            if ctx.file_urls_enabled && (ctx.browser_initiated || from_file) {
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
        "edge" | "chrome" | "devtools" | "chrome-extension" | "chrome-untrusted" => {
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
pub fn decide_external(url: &str, user_initiated: bool) -> ExternalDecision {
    let Some(scheme) = scheme_of(url) else {
        return ExternalDecision::Block;
    };
    if !user_initiated {
        // A page must not pop application launchers without a user gesture.
        return ExternalDecision::Block;
    }
    if BLOCKED_EXTERNAL_SCHEMES.contains(&scheme.as_str()) || url.len() > 4096 {
        return ExternalDecision::Block;
    }
    ExternalDecision::Prompt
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
            // ...but the browser itself can, and internal pages can link to each other.
            assert_eq!(
                decide_navigation(target, &ctx(WEB, true)),
                NavDecision::Allow
            );
            assert_eq!(
                decide_navigation(target, &ctx(INTERNAL, false)),
                NavDecision::Allow
            );
        }
        assert_eq!(
            decide_navigation("velocity://settings", &ctx(WEB, false)),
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
        // No user gesture: never.
        assert_eq!(
            decide_external("mailto:someone@example.com", false),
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
            decide_external(&format!("tel:{}", "1".repeat(5000)), true),
            ExternalDecision::Block
        );
    }
}
