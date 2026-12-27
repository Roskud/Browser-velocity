//! Who is behind a navigation: the browser, or the page (or a server)?
//!
//! The engine announces every top-level navigation of a tab the same way,
//! with nothing but the target address. The navigation policy, however, gives
//! the browser's own navigations more than a page's: only the browser opens
//! `velocity://` pages, local files, engine pages. This module keeps the
//! little state needed to tell the two apart, and it is deliberately stingy:
//!
//! * A navigation is the browser's only if the browser announced that exact
//!   address just before ([`Attribution::expect`]). The announcement is spent
//!   by the first navigation that matches, so the server's redirect that
//!   follows is not the browser's any more.
//! * Internal pages the browser opened in a view can be returned to - by a
//!   step through the view's history or by a reload, and only so - with
//!   whatever the page itself has written after "#" since (the settings
//!   page keeps its section there). The same address reached any other way
//!   (a link, a script, a redirect) is a page's navigation like any other.
//!   Where the engine tells how a navigation came about, that is what
//!   decides ([`Attribution::confirm`]); where it does not, only a step the
//!   browser itself just asked for counts.
//!
//! What a tab currently shows gives no rights at all: while an internal page
//! is still on screen, the navigation in flight may already be a redirect.

use std::{
    cell::{Cell, RefCell},
    time::{Duration, Instant},
};

use crate::navigation::internal::{classify_origin, OriginKind, UrlFlavor};

/// How long the engine's announcement of a navigation the browser asked for
/// is waited for. One that never comes must not leave the address "expected"
/// for the rest of the view's life.
const EXPECTED_TTL: Duration = Duration::from_secs(60);
/// How long after the browser asked for a step through the history the
/// navigation that follows counts as that step.
const HISTORY_STEP_TTL: Duration = Duration::from_secs(5);
/// How many internal addresses are remembered per view.
const MAX_REMEMBERED: usize = 64;

/// How a navigation came about, as the engine tells it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavKind {
    NewDocument,
    Reload,
    BackOrForward,
    /// The engine does not say (an older runtime, or the development shell).
    Unknown,
}

/// What to do with a navigation that was just announced.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Verdict {
    /// Apply the navigation policy now.
    Decide { browser_initiated: bool },
    /// Let the navigation start: the engine's description of it arrives next
    /// and [`Attribution::confirm`] finishes the decision.
    AwaitKind,
}

struct Unconfirmed {
    target: String,
    /// The browser itself asked for a history step just before.
    stepped: bool,
}

/// Per-view record of what the browser asked the engine to do.
pub struct Attribution {
    flavor: UrlFlavor,
    expected: RefCell<Option<(String, Instant)>>,
    /// Internal pages the browser has opened in this view.
    remembered: RefCell<Vec<String>>,
    history_step: Cell<Option<Instant>>,
    unconfirmed: RefCell<Option<Unconfirmed>>,
    kind_reported: Cell<bool>,
}

fn normalized(url: &str) -> String {
    url::Url::parse(url)
        .map(|u| u.to_string())
        .unwrap_or_else(|_| url.to_string())
}

/// The document an address names: everything before "#".
fn without_fragment(url: &str) -> &str {
    url.split('#').next().unwrap_or(url)
}

impl Attribution {
    /// `initial` is the address the view is created with, if any.
    pub fn new(flavor: UrlFlavor, initial: Option<&str>) -> Attribution {
        let view = Attribution {
            flavor,
            expected: RefCell::new(None),
            remembered: RefCell::new(Vec::new()),
            history_step: Cell::new(None),
            unconfirmed: RefCell::new(None),
            kind_reported: Cell::new(false),
        };
        if let Some(url) = initial {
            view.expect(url);
        }
        view
    }

    /// The browser is about to navigate the view to `url`.
    pub fn expect(&self, url: &str) {
        self.expect_at(url, Instant::now());
    }

    fn expect_at(&self, url: &str, now: Instant) {
        *self.expected.borrow_mut() = Some((url.to_string(), now));
        if matches!(classify_origin(self.flavor, url), OriginKind::Internal(_)) {
            self.remember(normalized(url));
        }
    }

    fn remember(&self, url: String) {
        let mut remembered = self.remembered.borrow_mut();
        if !remembered.contains(&url) {
            if remembered.len() >= MAX_REMEMBERED {
                remembered.remove(0);
            }
            remembered.push(url);
        }
    }

    /// Did the browser itself open the internal document at `url` in this
    /// view? This is asked before a document is given the message bridge:
    /// being on the internal origin is necessary for that, not sufficient.
    /// Fragments are not compared (the bridge reports addresses without).
    pub fn opened_by_browser(&self, url: &str) -> bool {
        self.remembers_document(&normalized(url))
    }

    /// Is the document at `normalized_url` (fragment aside) one the browser
    /// opened in this view? What follows "#" is the document's own business:
    /// the settings page writes its section there (`history.replaceState`),
    /// and the entry Back returns to carries what it wrote.
    fn remembers_document(&self, normalized_url: &str) -> bool {
        let wanted = without_fragment(normalized_url);
        self.remembered
            .borrow()
            .iter()
            .any(|known| without_fragment(known) == wanted)
    }

    /// The browser is about to ask the engine for a step back or forward.
    pub fn expect_history_step(&self) {
        self.history_step.set(Some(Instant::now()));
    }

    /// The engine's description of each navigation reaches [`Self::confirm`].
    pub fn set_kind_reported(&self) {
        self.kind_reported.set(true);
    }

    /// The engine announced a navigation to `target`.
    pub fn begin(&self, target: &str) -> Verdict {
        self.begin_at(target, Instant::now())
    }

    fn begin_at(&self, target: &str, now: Instant) -> Verdict {
        // A step the browser asked for is spent on the first navigation that
        // follows, whichever it is.
        let stepped = self
            .history_step
            .take()
            .is_some_and(|asked| now.saturating_duration_since(asked) <= HISTORY_STEP_TTL);
        *self.unconfirmed.borrow_mut() = None;

        let target_normalized = normalized(target);
        let is_internal = matches!(
            classify_origin(self.flavor, target),
            OriginKind::Internal(_)
        );
        let mut expected = self.expected.borrow_mut();
        if expected
            .as_ref()
            .is_some_and(|(_, asked)| now.saturating_duration_since(*asked) > EXPECTED_TTL)
        {
            *expected = None;
        }
        let announced = expected
            .as_ref()
            .is_some_and(|(url, _)| url == target || normalized(url) == target_normalized);
        if announced {
            *expected = None;
            drop(expected);
            if is_internal {
                self.remember(target_normalized);
            }
            return Verdict::Decide {
                browser_initiated: true,
            };
        }
        drop(expected);
        // Only a document the browser opened here can be returned to; its
        // fragment may be one the page wrote since. How the navigation came
        // about still decides below, so a link, a script or a redirect to
        // the same address stays the page's.
        if !(is_internal && self.remembers_document(&target_normalized)) {
            return Verdict::Decide {
                browser_initiated: false,
            };
        }
        // An internal page this view has shown before. A return to it, or
        // somebody's attempt to get there?
        if self.kind_reported.get() {
            *self.unconfirmed.borrow_mut() = Some(Unconfirmed {
                target: target.to_string(),
                stepped,
            });
            Verdict::AwaitKind
        } else {
            Verdict::Decide {
                browser_initiated: stepped,
            }
        }
    }

    /// The engine told how the navigation to `target` came about. Returns the
    /// navigation left open by [`Self::begin`], if there was one, with the
    /// answer to "may it be treated as the browser's own".
    pub fn confirm(&self, target: &str, kind: NavKind, redirected: bool) -> Option<(String, bool)> {
        let pending = self.unconfirmed.borrow_mut().take()?;
        // A redirect leads where a server says, whatever was asked for. And
        // a description of some other navigation answers nothing.
        let returning = !redirected
            && pending.target == target
            && match kind {
                NavKind::BackOrForward | NavKind::Reload => true,
                NavKind::NewDocument => false,
                NavKind::Unknown => pending.stepped,
            };
        Some((pending.target, returning))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: UrlFlavor = UrlFlavor::HttpsLocalhost;
    const SETTINGS: &str = "https://velocity-internal.localhost/pages/settings.html?lang=en";
    const NEWTAB: &str = "https://velocity-internal.localhost/pages/newtab.html?lang=en";
    const SITE: &str = "https://example.com/";

    const BROWSER: Verdict = Verdict::Decide {
        browser_initiated: true,
    };
    const PAGE: Verdict = Verdict::Decide {
        browser_initiated: false,
    };

    #[test]
    fn only_an_announced_navigation_is_the_browsers() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        assert_eq!(view.begin(NEWTAB), BROWSER);
        // Spent: the same address again is somebody else's.
        assert_ne!(view.begin(NEWTAB), BROWSER);

        view.expect(SITE);
        assert_eq!(view.begin(SITE), BROWSER);
        assert_eq!(view.begin(SITE), PAGE);
        // Never announced.
        assert_eq!(view.begin("https://other.example/"), PAGE);
        assert_eq!(view.begin(SETTINGS), PAGE);
    }

    #[test]
    fn the_engines_spelling_of_the_address_still_matches() {
        let view = Attribution::new(WIN, None);
        view.expect("https://example.com");
        assert_eq!(view.begin("https://example.com/"), BROWSER);
        view.expect("HTTPS://Example.COM/a b");
        assert_eq!(view.begin("https://example.com/a%20b"), BROWSER);
    }

    #[test]
    fn a_redirect_after_the_browsers_navigation_is_not_the_browsers() {
        // The user types a site while the new tab page is shown; the server
        // redirects to an internal page with a query of its choosing.
        let view = Attribution::new(WIN, Some(NEWTAB));
        assert_eq!(view.begin(NEWTAB), BROWSER);
        view.expect(SITE);
        assert_eq!(view.begin(SITE), BROWSER);
        assert_eq!(
            view.begin("https://velocity-internal.localhost/pages/error.html?url=data:x"),
            PAGE
        );
        // Nor is a redirect to a page this view really has shown.
        assert_eq!(view.begin(NEWTAB), PAGE);
    }

    #[test]
    fn an_announcement_that_never_came_expires() {
        let view = Attribution::new(WIN, None);
        let asked = Instant::now();
        view.expect_at(SETTINGS, asked);
        assert_eq!(
            view.begin_at(SETTINGS, asked + EXPECTED_TTL + Duration::from_secs(1)),
            PAGE
        );
        // Within the time it is honoured.
        view.expect_at(SETTINGS, asked);
        assert_eq!(
            view.begin_at(SETTINGS, asked + Duration::from_secs(30)),
            BROWSER
        );
    }

    #[test]
    fn without_the_engines_word_only_the_browsers_own_step_returns() {
        // (The development shell, or a runtime too old to tell.)
        let view = Attribution::new(WIN, Some(NEWTAB));
        assert_eq!(view.begin(NEWTAB), BROWSER);
        view.expect(SITE);
        assert_eq!(view.begin(SITE), BROWSER);

        // A page navigating "back" to the new tab page by address.
        assert_eq!(view.begin(NEWTAB), PAGE);

        // The Back button.
        view.expect_history_step();
        assert_eq!(view.begin(NEWTAB), BROWSER);
        // One step, one navigation.
        assert_eq!(view.begin(NEWTAB), PAGE);

        // A step that led elsewhere is spent as well.
        view.expect_history_step();
        assert_eq!(view.begin(SITE), PAGE);
        assert_eq!(view.begin(NEWTAB), PAGE);
    }

    #[test]
    fn a_stale_step_does_not_count() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        assert_eq!(view.begin(NEWTAB), BROWSER);
        let asked = Instant::now();
        view.history_step.set(Some(asked));
        assert_eq!(
            view.begin_at(NEWTAB, asked + HISTORY_STEP_TTL + Duration::from_secs(1)),
            PAGE
        );
    }

    #[test]
    fn with_the_engines_word_history_steps_and_reloads_return() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        view.set_kind_reported();
        assert_eq!(view.begin(NEWTAB), BROWSER);
        view.expect(SITE);
        assert_eq!(view.begin(SITE), BROWSER);

        // Back, by whatever means: a mouse button, a gesture, the engine's
        // own shortcut, the page's history.back().
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::BackOrForward, false),
            Some((NEWTAB.to_string(), true))
        );
        // Answered once.
        assert_eq!(view.confirm(NEWTAB, NavKind::BackOrForward, false), None);

        // Reload from the engine's menu.
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::Reload, false),
            Some((NEWTAB.to_string(), true))
        );

        // A link or a script on a site leading to the same address.
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::NewDocument, false),
            Some((NEWTAB.to_string(), false))
        );

        // A history step whose request a server redirected here.
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::BackOrForward, true),
            Some((NEWTAB.to_string(), false))
        );
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::Reload, true),
            Some((NEWTAB.to_string(), false))
        );
    }

    #[test]
    fn an_engine_that_cannot_tell_falls_back_to_the_browsers_own_step() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        view.set_kind_reported();
        assert_eq!(view.begin(NEWTAB), BROWSER);

        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::Unknown, false),
            Some((NEWTAB.to_string(), false))
        );

        view.expect_history_step();
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::Unknown, false),
            Some((NEWTAB.to_string(), true))
        );
    }

    #[test]
    fn a_description_of_another_navigation_confirms_nothing() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        view.set_kind_reported();
        assert_eq!(view.begin(NEWTAB), BROWSER);
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(SITE, NavKind::BackOrForward, false),
            Some((NEWTAB.to_string(), false))
        );
    }

    #[test]
    fn an_open_question_does_not_outlive_its_navigation() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        view.set_kind_reported();
        assert_eq!(view.begin(NEWTAB), BROWSER);
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        // Another navigation is announced before the answer came.
        assert_eq!(view.begin(SITE), PAGE);
        assert_eq!(view.confirm(NEWTAB, NavKind::BackOrForward, false), None);
    }

    #[test]
    fn only_addresses_the_browser_opened_can_be_returned_to() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        view.set_kind_reported();
        assert_eq!(view.begin(NEWTAB), BROWSER);
        // Same page, another query: never opened by the browser here.
        let forged = "https://velocity-internal.localhost/pages/newtab.html?lang=en&x=1";
        assert_eq!(view.begin(forged), PAGE);
        view.expect_history_step();
        assert_eq!(view.begin(forged), PAGE);
        // Web addresses are never "returned to" with rights.
        view.expect(SITE);
        assert_eq!(view.begin(SITE), BROWSER);
        view.expect_history_step();
        assert_eq!(view.begin(SITE), PAGE);
    }

    /// The settings page writes its section into its own address with
    /// `history.replaceState` (what follows "#"): the entry the view keeps
    /// is then the opened address with a fragment the browser never asked
    /// for. Back and Forward to it are still returns.
    #[test]
    fn a_section_the_page_wrote_into_its_address_can_be_returned_to() {
        use crate::security::url_policy::{decide_navigation, DenyReason, NavContext, NavDecision};
        // What the tab's navigation policy makes of the answer, as the view
        // asks it (`ContentShared::decide`).
        let policy = |answer: Option<(String, bool)>| {
            let (target, browser_initiated) = answer.expect("a navigation left open");
            let context = NavContext {
                current_url: SITE,
                browser_initiated,
                file_urls_enabled: false,
                flavor: WIN,
            };
            decide_navigation(&target, &context)
        };
        let privacy = format!("{SETTINGS}#privacy");
        let view = Attribution::new(WIN, Some(SETTINGS));
        view.set_kind_reported();
        assert_eq!(view.begin(SETTINGS), BROWSER);
        // A row of the section opens the proxy manager in the same tab.
        view.expect(SITE);
        assert_eq!(view.begin(SITE), BROWSER);
        // Back, by the toolbar, a mouse button or a gesture.
        assert_eq!(view.begin(&privacy), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(&privacy, NavKind::BackOrForward, false),
            Some((privacy.clone(), true))
        );
        assert_eq!(view.begin(&privacy), Verdict::AwaitKind);
        assert_eq!(
            policy(view.confirm(&privacy, NavKind::BackOrForward, false)),
            NavDecision::Allow
        );
        assert_eq!(view.begin(&privacy), Verdict::AwaitKind);
        assert_eq!(
            policy(view.confirm(&privacy, NavKind::NewDocument, false)),
            NavDecision::Deny(DenyReason::InternalFromWeb)
        );
        // The engine's own reload of the section.
        assert_eq!(view.begin(&privacy), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(&privacy, NavKind::Reload, false),
            Some((privacy.clone(), true))
        );
        // The same address in a link, a script or a redirect is not a return.
        assert_eq!(view.begin(&privacy), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(&privacy, NavKind::NewDocument, false),
            Some((privacy.clone(), false))
        );
        assert_eq!(view.begin(&privacy), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(&privacy, NavKind::BackOrForward, true),
            Some((privacy.clone(), false))
        );
        // Only the fragment may differ: another query is still a forgery.
        let forged = format!("{SETTINGS}&x=1#privacy");
        assert_eq!(view.begin(&forged), PAGE);

        // Without the engine's word, the browser's own step returns there.
        let view = Attribution::new(WIN, Some(SETTINGS));
        assert_eq!(view.begin(SETTINGS), BROWSER);
        view.expect(SITE);
        assert_eq!(view.begin(SITE), BROWSER);
        assert_eq!(view.begin(&privacy), PAGE);
        view.expect_history_step();
        assert_eq!(view.begin(&privacy), BROWSER);
        // Opened at a section, returned to the first one (no fragment).
        let view = Attribution::new(WIN, Some(&format!("{SETTINGS}#about")));
        assert_eq!(view.begin(&format!("{SETTINGS}#about")), BROWSER);
        view.expect_history_step();
        assert_eq!(view.begin(SETTINGS), BROWSER);
    }

    #[test]
    fn the_bridge_is_for_documents_the_browser_opened() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        // Already while the engine is still starting the navigation.
        assert!(view.opened_by_browser(NEWTAB));
        assert!(!view.opened_by_browser(SETTINGS));
        // A forged query on a real page: on the internal origin, but not
        // something the browser put there.
        for forged in [
            "https://velocity-internal.localhost/pages/error.html?url=https%3A%2F%2Fbank.example%2F&code=dns",
            "https://velocity-internal.localhost/pages/newtab.html",
            "https://velocity-internal.localhost/pages/newtab.html?lang=en&x=1",
            "https://velocity-internal.localhost/pages/settings.html?lang=en",
            "https://example.com/",
            "",
        ] {
            assert!(!view.opened_by_browser(forged), "{forged}");
        }
        // The fragment is the section the browser asked for; the bridge
        // reports the document's address without it.
        view.expect("https://velocity-internal.localhost/pages/settings.html?lang=en#privacy");
        assert!(view.opened_by_browser(SETTINGS));
        assert!(view.opened_by_browser(
            "https://velocity-internal.localhost/pages/settings.html?lang=en#proxy"
        ));
        // Web addresses are never remembered.
        view.expect(SITE);
        assert!(!view.opened_by_browser(SITE));
    }

    #[test]
    fn the_memory_of_a_view_is_bounded() {
        let view = Attribution::new(WIN, None);
        for n in 0..(MAX_REMEMBERED + 10) {
            let url = format!("https://velocity-internal.localhost/pages/history.html?n={n}");
            view.expect(&url);
            assert_eq!(view.begin(&url), BROWSER);
        }
        assert_eq!(view.remembered.borrow().len(), MAX_REMEMBERED);
        // The oldest are forgotten: returning to them is refused, not allowed.
        view.expect_history_step();
        assert_eq!(
            view.begin("https://velocity-internal.localhost/pages/history.html?n=0"),
            PAGE
        );
        view.expect_history_step();
        let recent = format!(
            "https://velocity-internal.localhost/pages/history.html?n={}",
            MAX_REMEMBERED + 9
        );
        assert_eq!(view.begin(&recent), BROWSER);
    }

    #[test]
    fn history_step_and_confirm_reject_mismatched_origins_and_double_confirm() {
        let view = Attribution::new(WIN, Some(NEWTAB));
        view.set_kind_reported();
        assert_eq!(view.begin(NEWTAB), BROWSER);
        view.expect_history_step();
        assert_eq!(view.begin("https://other.example/"), PAGE);
        // A consumed history step cannot be reused for a later internal navigation.
        assert_eq!(view.begin(NEWTAB), Verdict::AwaitKind);
        assert_eq!(
            view.confirm(NEWTAB, NavKind::Unknown, false),
            Some((NEWTAB.to_string(), false))
        );
        // Confirming again does nothing.
        assert_eq!(view.confirm(NEWTAB, NavKind::BackOrForward, false), None);
    }

    #[test]
    fn backwards_clock_does_not_panic_or_keep_unannounced_page_privileged() {
        let view = Attribution::new(WIN, None);
        let later = Instant::now() + Duration::from_secs(10);
        let earlier = later.checked_sub(Duration::from_secs(5)).unwrap();
        view.expect_at(SETTINGS, later);
        assert_eq!(view.begin_at(SETTINGS, earlier), BROWSER);
        // Unannounced navigation stays Page even with backwards clock.
        assert_eq!(view.begin_at(SETTINGS, earlier), PAGE);
    }

    #[test]
    fn history_step_ttl_boundary_is_inclusive_and_query_is_distinct() {
        let view = Attribution::new(WIN, Some(SETTINGS));
        assert_eq!(view.begin(SETTINGS), BROWSER);
        let asked = Instant::now();
        view.history_step.set(Some(asked));
        // Exact boundary (asked + HISTORY_STEP_TTL) is still honored.
        assert_eq!(view.begin_at(SETTINGS, asked + HISTORY_STEP_TTL), BROWSER);
        // Different query string on same internal page is never treated as remembered.
        view.history_step.set(Some(asked));
        assert_eq!(
            view.begin_at(&format!("{SETTINGS}&tampered=1"), asked),
            PAGE
        );
        // Normalized uppercase host matches previously opened internal page on reload.
        view.history_step.set(Some(asked));
        assert_eq!(
            view.begin_at(
                "HTTPS://VELOCITY-INTERNAL.LOCALHOST/pages/settings.html?lang=en",
                asked
            ),
            BROWSER
        );
    }
}
