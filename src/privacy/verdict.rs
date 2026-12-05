//! The browser's answer to a web request a page makes, whatever the engine:
//! let it go, refuse it, or answer it with a harmless stand-in (see
//! [`super::surrogate`]). The engine's layer says what it knows of the
//! request; the decision is the same for every engine.

use super::filter::RequestKind;
use super::FilterShared;

/// What the request is for, as far as blocking cares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Purpose {
    /// The page of a tab (its top document).
    Page,
    /// A script the page loads: it may wait on it.
    Script,
    /// Anything else: frames, images, fetches, styles...
    Other,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    Allow,
    /// Refuse it: a network error for the page.
    Block,
    /// Answer with this script instead (`text/javascript`), not fetched.
    StandIn(&'static str),
}

/// The decision for a request to `url` from a tab showing `page_url` (the
/// page being loaded, before the first one is shown).
pub fn verdict(filter: &FilterShared, url: &str, page_url: &str, purpose: Purpose) -> Verdict {
    // Only web requests: the browser's own pages and an extension's files
    // are not the filter's.
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Verdict::Allow;
    }
    let kind = if purpose == Purpose::Page {
        RequestKind::MainFrame
    } else {
        RequestKind::Subresource
    };
    let host = crate::navigation::host_of(url);
    let page = crate::navigation::host_of(page_url);
    if !filter.blocks(&host, &page, kind) {
        return Verdict::Allow;
    }
    match (purpose, super::surrogate::for_url(url)) {
        (Purpose::Script, Some(script)) => Verdict::StandIn(script),
        _ => Verdict::Block,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NEWS: &str = "https://news.example/article";

    #[test]
    fn trackers_on_other_sites_are_refused_and_pages_never() {
        let filter = FilterShared::default();
        let tracker = "https://mc.yandex.ru/metrika/tag.js";
        assert_eq!(
            verdict(&filter, tracker, NEWS, Purpose::Script),
            Verdict::Block
        );
        assert_eq!(
            verdict(&filter, tracker, NEWS, Purpose::Other),
            Verdict::Block
        );
        // A page the user opens is never refused.
        assert_eq!(verdict(&filter, tracker, "", Purpose::Page), Verdict::Allow);
        // First party, and sites that are not listed, go.
        assert_eq!(
            verdict(
                &filter,
                "https://mc.yandex.ru/x",
                "https://mc.yandex.ru/",
                Purpose::Other
            ),
            Verdict::Allow
        );
        assert_eq!(
            verdict(&filter, "https://cdn.example/app.js", NEWS, Purpose::Script),
            Verdict::Allow
        );
        // Not the filter's.
        assert_eq!(
            verdict(
                &filter,
                "chrome-extension://abc/x.js",
                NEWS,
                Purpose::Script
            ),
            Verdict::Allow
        );
    }

    #[test]
    fn a_script_the_page_waits_on_gets_its_stand_in() {
        let filter = FilterShared::default();
        let analytics = "https://www.google-analytics.com/analytics.js";
        assert!(matches!(
            verdict(&filter, analytics, NEWS, Purpose::Script),
            Verdict::StandIn(_)
        ));
        // The same address as an image is just refused.
        assert_eq!(
            verdict(&filter, analytics, NEWS, Purpose::Other),
            Verdict::Block
        );
    }

    #[test]
    fn switched_off_for_a_site_or_everywhere() {
        let filter = FilterShared::default();
        let tracker = "https://mc.yandex.ru/metrika/tag.js";
        filter.set_site_protection("news.example", false);
        assert_eq!(
            verdict(&filter, tracker, NEWS, Purpose::Script),
            Verdict::Allow
        );
        filter.set_site_protection("news.example", true);
        filter.set_enabled(false);
        assert_eq!(
            verdict(&filter, tracker, NEWS, Purpose::Script),
            Verdict::Allow
        );
    }
}
