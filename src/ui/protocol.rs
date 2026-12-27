//! Custom-protocol handler logic for the embedded UI.

use std::borrow::Cow;

use super::assets;
use crate::navigation::{internal::asset_path_of_request, INTERNAL_PROTOCOL, UI_PROTOCOL};

/// Which bundle a WebView is allowed to load documents from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bundle {
    /// Trusted browser UI: `chrome.html`, `overlay.html`.
    Ui,
    /// Internal pages: `pages/*.html`.
    Internal,
}

impl Bundle {
    pub const fn protocol(self) -> &'static str {
        match self {
            Bundle::Ui => UI_PROTOCOL,
            Bundle::Internal => INTERNAL_PROTOCOL,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AssetResponse {
    pub status: u16,
    pub content_type: &'static str,
    pub headers: Vec<(&'static str, String)>,
    pub body: Cow<'static, [u8]>,
}

/// Directories with code, styling and images shared by both bundles. Every
/// directory of `ui/` a document loads from must be here: anything else is
/// answered "not found" (the browser's logo, under `img/`, once was).
const SHARED_DIRS: &[&str] = &["css/", "js/", "i18n/", "icons/", "img/"];
/// Top-level documents of the UI bundle.
const UI_DOCUMENTS: &[&str] = &["chrome.html", "overlay.html"];

fn allowed(bundle: Bundle, path: &str) -> bool {
    if SHARED_DIRS.iter().any(|dir| path.starts_with(dir)) {
        return true;
    }
    match bundle {
        Bundle::Ui => UI_DOCUMENTS.contains(&path),
        Bundle::Internal => path.starts_with("pages/") && path.ends_with(".html"),
    }
}

/// Content-Security-Policy for a document of the given bundle.
///
/// The UI never loads remote code, never embeds frames, never submits forms
/// and (with Trusted Types) cannot turn strings into markup or script outside
/// the single reviewed policy in `js/lib/dom.js`. Page titles and URLs are
/// attacker-controlled strings that the UI displays; these rules are what
/// keeps a rendering mistake from becoming script execution in a privileged
/// document.
pub fn content_security_policy(bundle: Bundle, path: &str) -> String {
    // Only the privacy page talks to the network (IP / leak diagnostics, at
    // endpoints the user configures); every other document is offline.
    let connect = if bundle == Bundle::Internal && path == "pages/privacy.html" {
        "https:"
    } else {
        "'none'"
    };
    CSP_TEMPLATE.trim().replace("{connect}", connect)
}

/// The policy text lives in `ui/csp.txt` so that the interface tests serve
/// the documents with exactly the policy the browser uses.
const CSP_TEMPLATE: &str = include_str!("../../ui/csp.txt");

fn response(
    status: u16,
    content_type: &'static str,
    cache_control: &'static str,
    extra_headers: usize,
    body: Cow<'static, [u8]>,
) -> AssetResponse {
    let mut headers = Vec::with_capacity(3 + extra_headers);
    headers.push(("X-Content-Type-Options", "nosniff".into()));
    headers.push(("Cache-Control", cache_control.into()));
    // Nothing of the browser's interface is a resource for other
    // origins: a web page that pulls in one of these files (as a
    // script, an image, a style sheet) to see whether it is running
    // in this browser, or to probe its version, gets nothing.
    headers.push(("Cross-Origin-Resource-Policy", "same-origin".into()));
    AssetResponse {
        status,
        content_type,
        headers,
        body,
    }
}

fn error(status: u16) -> AssetResponse {
    let text: &'static [u8] = match status {
        403 => b"Forbidden",
        405 => b"Method Not Allowed",
        _ => b"Not Found",
    };
    response(
        status,
        "text/plain; charset=utf-8",
        "no-store",
        0,
        Cow::Borrowed(text),
    )
}

/// Serves a custom-protocol request.
///
/// * `request_uri` - the URI as wry reports it (`<protocol>://localhost/path`).
/// * `method` - the request method; only `GET` is served.
/// * `fetch_dest` - value of the `Sec-Fetch-Dest` request header, if present.
pub fn serve(
    bundle: Bundle,
    request_uri: &str,
    method: &str,
    fetch_dest: Option<&str>,
) -> AssetResponse {
    if !method.eq_ignore_ascii_case("GET") {
        return error(405);
    }
    let Some(path) = asset_path_of_request(bundle.protocol(), request_uri) else {
        return error(404);
    };
    if !allowed(bundle, &path) {
        return error(404);
    }
    let is_document = path.ends_with(".html");
    // The browser's documents are never embeddable: a web page must not be
    // able to frame a privileged page (clickjacking, and on some platforms
    // messages from frames are attributed to the top document).
    if is_document
        && fetch_dest.is_some_and(|dest| {
            ["iframe", "frame", "embed", "object", "fencedframe"]
                .iter()
                .any(|blocked| dest.eq_ignore_ascii_case(blocked))
        })
    {
        return error(403);
    }
    let Some(body) = assets::load(&path) else {
        return error(404);
    };
    let cache_control = if is_document {
        "no-store"
    } else {
        "private, max-age=3600"
    };
    let mut out = response(
        200,
        assets::content_type(&path),
        cache_control,
        if is_document { 4 } else { 0 },
        body,
    );
    if is_document {
        out.headers.push((
            "Content-Security-Policy",
            content_security_policy(bundle, &path),
        ));
        out.headers.push(("X-Frame-Options", "DENY".into()));
        out.headers.push(("Referrer-Policy", "no-referrer".into()));
        out.headers
            .push(("Cross-Origin-Opener-Policy", "same-origin".into()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn get(bundle: Bundle, uri: &str) -> AssetResponse {
        serve(bundle, uri, "GET", None)
    }

    fn header<'a>(response: &'a AssetResponse, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    #[test]
    fn every_file_of_the_ui_is_served_to_the_documents_that_load_it() {
        // What a document loads by its path - a script, a style, the logo -
        // has to be served in both bundles; only documents are kept apart.
        for path in assets::paths() {
            if path.ends_with(".html") || path.ends_with(".txt") {
                continue;
            }
            for bundle in [Bundle::Ui, Bundle::Internal] {
                let uri = format!("{}://localhost/{path}", bundle.protocol());
                assert_eq!(get(bundle, &uri).status, 200, "{path} in {bundle:?}");
            }
        }
        let logo = get(
            Bundle::Internal,
            &format!("{}://localhost/img/logo.png", Bundle::Internal.protocol()),
        );
        assert_eq!(logo.content_type, "image/png");
        assert!(logo.body.starts_with(b"\x89PNG"));
    }

    #[test]
    fn serves_ui_documents_with_strict_csp() {
        let r = get(Bundle::Ui, "velocity-ui://localhost/chrome.html?theme=dark");
        assert_eq!(r.status, 200);
        assert_eq!(r.content_type, "text/html; charset=utf-8");
        let csp = header(&r, "Content-Security-Policy").unwrap();
        for directive in [
            "default-src 'none'",
            "script-src 'self'",
            "connect-src 'none'",
            "frame-ancestors 'none'",
            "object-src 'none'",
            "base-uri 'none'",
            "require-trusted-types-for 'script'",
        ] {
            assert!(csp.contains(directive), "missing {directive}");
        }
        assert!(!csp.contains("unsafe-inline"));
        assert!(!csp.contains("unsafe-eval"));
        assert_eq!(header(&r, "X-Frame-Options"), Some("DENY"));
        assert_eq!(header(&r, "X-Content-Type-Options"), Some("nosniff"));
        assert_eq!(
            header(&r, "Cross-Origin-Resource-Policy"),
            Some("same-origin")
        );
    }

    #[test]
    fn bundles_are_separated() {
        // A tab can never load the toolbar UI...
        assert_eq!(
            get(
                Bundle::Internal,
                "velocity-internal://localhost/chrome.html"
            )
            .status,
            404
        );
        assert_eq!(
            get(
                Bundle::Internal,
                "velocity-internal://localhost/overlay.html"
            )
            .status,
            404
        );
        // ...and the UI WebViews never load pages.
        assert_eq!(
            get(Bundle::Ui, "velocity-ui://localhost/pages/settings.html").status,
            404
        );
        // Each serves its own documents and the shared code.
        assert_eq!(
            get(
                Bundle::Internal,
                "velocity-internal://localhost/pages/newtab.html"
            )
            .status,
            200
        );
        assert_eq!(
            get(
                Bundle::Internal,
                "velocity-internal://localhost/js/lib/bridge.js"
            )
            .status,
            200
        );
        assert_eq!(
            get(Bundle::Ui, "velocity-ui://localhost/js/lib/bridge.js").status,
            200
        );
        // Protocol names are not interchangeable.
        assert_eq!(
            get(Bundle::Ui, "velocity-internal://localhost/chrome.html").status,
            404
        );
    }

    #[test]
    fn only_localhost_host_is_served() {
        // wry intercepts https://velocity-internal.<anything> on Windows;
        // other hosts must get nothing from the bundle.
        assert_eq!(
            get(
                Bundle::Internal,
                "velocity-internal://evil.example/pages/newtab.html"
            )
            .status,
            404
        );
        assert_eq!(get(Bundle::Ui, "velocity-ui://com/chrome.html").status, 404);
    }

    #[test]
    fn traversal_and_unknown_paths() {
        for uri in [
            "velocity-ui://localhost/../Cargo.toml",
            "velocity-ui://localhost/js/../../Cargo.toml",
            "velocity-ui://localhost/js/%2e%2e/x",
            "velocity-ui://localhost/",
            "velocity-ui://localhost/nope.html",
            "velocity-ui://localhost/js/nope.js",
            "velocity-ui://localhost/C:/Windows/win.ini",
        ] {
            assert_eq!(get(Bundle::Ui, uri).status, 404, "{uri}");
        }
    }

    #[test]
    fn documents_cannot_be_framed_or_posted_to() {
        for dest in [
            "iframe",
            "IFRAME",
            "frame",
            "embed",
            "object",
            "fencedframe",
        ] {
            let r = serve(
                Bundle::Internal,
                "velocity-internal://localhost/pages/settings.html",
                "GET",
                Some(dest),
            );
            assert_eq!(r.status, 403, "{dest}");
        }
        let r = serve(
            Bundle::Internal,
            "velocity-internal://localhost/pages/settings.html",
            "GET",
            Some("document"),
        );
        assert_eq!(r.status, 200);
        let r = serve(
            Bundle::Internal,
            "velocity-internal://localhost/pages/settings.html",
            "POST",
            None,
        );
        assert_eq!(r.status, 405);
    }

    #[test]
    fn only_privacy_page_may_connect() {
        assert!(
            content_security_policy(Bundle::Internal, "pages/privacy.html")
                .contains("connect-src https:")
        );
        for path in [
            "pages/settings.html",
            "pages/proxy.html",
            "pages/newtab.html",
            "pages/error.html",
        ] {
            assert!(
                content_security_policy(Bundle::Internal, path).contains("connect-src 'none'"),
                "{path}"
            );
        }
        assert!(content_security_policy(Bundle::Ui, "pages/privacy.html")
            .contains("connect-src 'none'"));
    }

    #[test]
    fn scripts_and_styles_are_served_without_document_headers() {
        let r = get(Bundle::Ui, "velocity-ui://localhost/js/lib/bridge.js");
        assert_eq!(r.content_type, "text/javascript; charset=utf-8");
        assert!(header(&r, "Content-Security-Policy").is_none());
        assert_eq!(header(&r, "Cache-Control"), Some("private, max-age=3600"));
        let doc = get(Bundle::Ui, "velocity-ui://localhost/chrome.html");
        assert_eq!(header(&doc, "Cache-Control"), Some("no-store"));
        assert_eq!(doc.headers.len(), 7);
        assert_eq!(r.headers.len(), 3);
        for method in ["HEAD", "PUT", "DELETE"] {
            assert_eq!(
                serve(
                    Bundle::Ui,
                    "velocity-ui://localhost/chrome.html",
                    method,
                    None
                )
                .status,
                405,
                "{method}"
            );
        }
    }
}
