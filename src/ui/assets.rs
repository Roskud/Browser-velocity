//! Embedded UI assets.

use std::borrow::Cow;

include!(concat!(env!("OUT_DIR"), "/ui_assets.rs"));

/// Looks up an embedded asset by its path relative to `ui/`.
///
/// The lookup is an exact match against a table built at compile time; there
/// is no file-system access, so no request can ever read outside the bundle.
pub fn embedded(path: &str) -> Option<&'static [u8]> {
    UI_ASSETS
        .binary_search_by(|(name, _)| (*name).cmp(path))
        .ok()
        .map(|index| UI_ASSETS[index].1)
}

/// Asset bytes. Debug builds can read from a directory named by
/// `VELOCITY_UI_DIR` to iterate on the UI without recompiling; release builds
/// always use the embedded copy.
pub fn load(path: &str) -> Option<Cow<'static, [u8]>> {
    #[cfg(debug_assertions)]
    if let Some(dir) = std::env::var_os("VELOCITY_UI_DIR") {
        // `path` has already been validated as a plain relative path by the
        // protocol layer; the embedded table still decides what exists.
        if embedded(path).is_some() {
            if let Ok(bytes) = std::fs::read(std::path::Path::new(&dir).join(path)) {
                return Some(Cow::Owned(bytes));
            }
        }
    }
    embedded(path).map(Cow::Borrowed)
}

/// All embedded asset paths.
pub fn paths() -> impl Iterator<Item = &'static str> {
    UI_ASSETS.iter().map(|(name, _)| *name)
}

/// MIME type by file extension.
pub fn content_type(path: &str) -> &'static str {
    let ext = path
        .rsplit('/')
        .next()
        .and_then(|name| name.rsplit_once('.'))
        .map(|(_, ext)| ext)
        .unwrap_or("");
    match ext {
        "html" => "text/html; charset=utf-8",
        "css" => "text/css; charset=utf-8",
        "js" | "mjs" => "text/javascript; charset=utf-8",
        "json" => "application/json; charset=utf-8",
        "svg" => "image/svg+xml",
        "png" => "image/png",
        "webp" => "image/webp",
        "ico" => "image/x-icon",
        "woff2" => "font/woff2",
        "txt" => "text/plain; charset=utf-8",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn table_is_sorted_for_binary_search() {
        for pair in UI_ASSETS.windows(2) {
            assert!(pair[0].0 < pair[1].0, "{} !< {}", pair[0].0, pair[1].0);
        }
    }

    #[test]
    fn lookups() {
        assert!(embedded("chrome.html").is_some());
        assert!(embedded("overlay.html").is_some());
        assert!(embedded("pages/newtab.html").is_some());
        assert!(embedded("../Cargo.toml").is_none());
        assert!(embedded("").is_none());
        assert!(embedded("chrome.html/").is_none());
    }

    #[test]
    fn every_internal_page_has_a_document() {
        for page in crate::navigation::InternalPage::ALL {
            assert!(
                embedded(&page.asset_path()).is_some(),
                "missing ui/{}",
                page.asset_path()
            );
        }
    }

    #[test]
    fn content_types() {
        assert_eq!(content_type("chrome.html"), "text/html; charset=utf-8");
        assert_eq!(
            content_type("js/lib/bridge.js"),
            "text/javascript; charset=utf-8"
        );
        assert_eq!(content_type("css/tokens.css"), "text/css; charset=utf-8");
        assert_eq!(content_type("js/mod.mjs"), "text/javascript; charset=utf-8");
        assert_eq!(content_type("fonts/ui.woff2"), "font/woff2");
        assert_eq!(content_type("icons/app.svg"), "image/svg+xml");
        assert_eq!(content_type("img/fjord.webp"), "image/webp");
        assert_eq!(content_type("pages/html"), "application/octet-stream");
        assert_eq!(content_type("html"), "application/octet-stream");
        assert_eq!(content_type("unknown.bin"), "application/octet-stream");
    }
}
