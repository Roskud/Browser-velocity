//! IPC trust model.
//!
//! Every WebView can post messages to the host process (wry injects
//! `window.ipc` everywhere), so the host must decide *who is speaking* and
//! *what they may ask for* before acting on anything.
//!
//! * The speaker ([`Principal`]) is derived from two facts the web content
//!   cannot forge: which WebView the message arrived on (fixed when the
//!   WebView was created) and the URL of the document that sent it (reported
//!   by the browser engine, not by the page).
//! * What a speaker may do is decided by [`is_allowed`], a default-deny table
//!   keyed by command name. A page on the open web is never allowed anything.

use crate::navigation::{
    internal::{classify_origin, OriginKind, UrlFlavor},
    InternalPage,
};

/// Which kind of WebView a message arrived on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewKind {
    /// The toolbar/tab-strip WebView.
    Chrome,
    /// The popup WebView (menus, address-bar palette, bubbles).
    Overlay,
    /// A tab.
    Content,
}

/// Who is speaking.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Principal {
    Chrome,
    Overlay,
    /// An internal page shown in a tab.
    Page(InternalPage),
    /// Anything else. Never trusted.
    Web,
}

/// Determines the speaker of a message.
///
/// A message is only attributed to a trusted principal when the WebView kind
/// and the sending document agree: the UI WebViews must be showing their own
/// UI document, and a tab must be showing an internal page. Everything else -
/// a web page in a tab, an unexpected document in a UI WebView - is `Web`.
pub fn principal_for(view: ViewKind, source_url: &str, flavor: UrlFlavor) -> Principal {
    let ui_document = |name: &str| {
        let origin = flavor.origin(crate::navigation::UI_PROTOCOL);
        source_url
            .strip_prefix(origin.as_str())
            .map(|rest| rest.split(['?', '#']).next() == Some(name))
            .unwrap_or(false)
    };
    match (view, classify_origin(flavor, source_url)) {
        (ViewKind::Chrome, OriginKind::Ui) if ui_document("/chrome.html") => Principal::Chrome,
        (ViewKind::Overlay, OriginKind::Ui) if ui_document("/overlay.html") => Principal::Overlay,
        (ViewKind::Content, OriginKind::Internal(Some(page))) => Principal::Page(page),
        _ => Principal::Web,
    }
}

/// A set of principals in the capability table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Who {
    Chrome,
    Overlay,
    /// Every internal page.
    AnyPage,
    Page(InternalPage),
}

use InternalPage as P;

/// Capability table: `(command or prefix ending in '.', who may call it)`.
///
/// Lookup picks the exact command if present, otherwise the longest matching
/// prefix. A command with no matching entry is denied.
const CAPABILITIES: &[(&str, &[Who])] = &[
    // --- common page plumbing ------------------------------------------------
    ("page.init", &[Who::AnyPage]),
    ("page.subscribe", &[Who::AnyPage]),
    (
        "app.info",
        &[
            Who::Chrome,
            Who::Overlay,
            Who::Page(P::About),
            Who::Page(P::Settings),
            Who::Page(P::Performance),
            Who::Page(P::Privacy),
        ],
    ),
    (
        "app.restart",
        &[
            Who::Chrome,
            Who::Overlay,
            Who::Page(P::Settings),
            Who::Page(P::Proxy),
            Who::Page(P::Privacy),
            Who::Page(P::Extensions),
        ],
    ),
    // --- browser UI ----------------------------------------------------------
    ("chrome.", &[Who::Chrome]),
    ("window.", &[Who::Chrome]),
    ("overlay.", &[Who::Chrome, Who::Overlay]),
    // The theme switch of the main menu: this one setting, nothing else.
    ("ui.set_theme", &[Who::Overlay]),
    // The link preview's header and a selection's bar, and the notes kept
    // from selections: popups of the popup document.
    ("peek.", &[Who::Overlay]),
    ("selection.", &[Who::Overlay]),
    ("notes.", &[Who::Overlay]),
    ("command.run", &[Who::Chrome, Who::Overlay]),
    ("find.", &[Who::Chrome]),
    ("infobar.", &[Who::Chrome]),
    ("contextmenu.", &[Who::Overlay]),
    ("permission.", &[Who::Chrome, Who::Overlay]),
    // --- tabs and navigation -------------------------------------------------
    ("tabs.open", &[Who::Chrome, Who::Overlay, Who::AnyPage]),
    (
        "tabs.list",
        &[Who::Chrome, Who::Overlay, Who::Page(P::Performance)],
    ),
    ("tabs.discard", &[Who::Chrome, Who::Page(P::Performance)]),
    // "Switch to tab" suggestions of the new tab page's search box.
    (
        "tabs.activate",
        &[Who::Chrome, Who::Overlay, Who::Page(P::NewTab)],
    ),
    ("tabs.", &[Who::Chrome, Who::Overlay]),
    ("nav.go", &[Who::Chrome, Who::Overlay, Who::Page(P::NewTab)]),
    ("nav.retry", &[Who::Page(P::Error)]),
    ("nav.", &[Who::Chrome, Who::Overlay]),
    ("omnibox.", &[Who::Overlay, Who::Page(P::NewTab)]),
    // --- settings ------------------------------------------------------------
    (
        "settings.get",
        &[
            Who::Chrome,
            Who::Overlay,
            Who::Page(P::Settings),
            Who::Page(P::Proxy),
            Who::Page(P::Privacy),
            Who::Page(P::NewTab),
            Who::Page(P::Performance),
        ],
    ),
    // Proxy and Privacy may call this for the few settings of their own
    // (proxy_* for Proxy; adblock_enabled/tracking_prevention/
    // webrtc_policy/block_notification_requests for Privacy) - handlers
    // ::data::may_set_setting enforces that narrower, per-key ownership,
    // this table alone does not.
    (
        "settings.set",
        &[
            Who::Page(P::Settings),
            Who::Page(P::Proxy),
            Who::Page(P::Privacy),
        ],
    ),
    (
        "settings.set_many",
        &[
            Who::Page(P::Settings),
            Who::Page(P::Proxy),
            Who::Page(P::Privacy),
        ],
    ),
    ("settings.search", &[Who::Page(P::Settings)]),
    ("settings.reset", &[Who::Page(P::Settings)]),
    ("settings.reset_section", &[Who::Page(P::Settings)]),
    ("settings.export", &[Who::Page(P::Settings)]),
    ("settings.import", &[Who::Page(P::Settings)]),
    // The system's folder picker for the download folder, which saves what
    // the user chose there: from the settings page only.
    ("settings.choose_download_dir", &[Who::Page(P::Settings)]),
    // Whether Velocity is the default browser, and the way to make it so
    // (it registers the browser and opens Windows Settings): from the
    // settings page only. The bar that offers the same in a window goes
    // through `infobar.action`.
    ("settings.default_browser", &[Who::Page(P::Settings)]),
    ("settings.make_default_browser", &[Who::Page(P::Settings)]),
    // --- updates -------------------------------------------------------------
    ("update.", &[Who::Page(P::Settings), Who::Page(P::About)]),
    (
        "search.engines",
        &[Who::Overlay, Who::Page(P::Settings), Who::Page(P::NewTab)],
    ),
    // --- newtab & onboarding -------------------------------------------------
    ("newtab.", &[Who::Page(P::NewTab)]),
    (
        "onboarding.",
        &[Who::Page(P::NewTab), Who::Page(P::Settings)],
    ),
    // --- history -------------------------------------------------------------
    ("history.query", &[Who::Overlay, Who::Page(P::History)]),
    ("history.", &[Who::Page(P::History)]),
    // --- bookmarks -----------------------------------------------------------
    ("bookmarks.bar", &[Who::Chrome, Who::Page(P::NewTab)]),
    (
        "bookmarks.folders",
        &[Who::Overlay, Who::Page(P::Bookmarks)],
    ),
    (
        "bookmarks.children",
        &[Who::Overlay, Who::Page(P::Bookmarks)],
    ),
    ("bookmarks.item", &[Who::Overlay, Who::Page(P::Bookmarks)]),
    ("bookmarks.update", &[Who::Overlay, Who::Page(P::Bookmarks)]),
    ("bookmarks.remove", &[Who::Overlay, Who::Page(P::Bookmarks)]),
    ("bookmarks.", &[Who::Page(P::Bookmarks)]),
    // --- downloads -----------------------------------------------------------
    // Opening the downloads folder is also offered in Settings.
    (
        "downloads.open_dir",
        &[
            Who::Chrome,
            Who::Overlay,
            Who::Page(P::Downloads),
            Who::Page(P::Settings),
        ],
    ),
    (
        "downloads.",
        &[Who::Chrome, Who::Overlay, Who::Page(P::Downloads)],
    ),
    // --- saved passwords -----------------------------------------------------
    // The Settings page alone: it lists, imports, reveals one at a time, and
    // deletes them. No other page, the browser's own UI and no web content
    // reach them.
    ("passwords.", &[Who::Page(P::Settings)]),
    // --- error reports -------------------------------------------------------
    // The Settings page alone shows a report and sends it, at the user's
    // word: what it reads of the log goes nowhere else.
    ("report.", &[Who::Page(P::Settings)]),
    // --- proxy ---------------------------------------------------------------
    (
        "proxy.state",
        &[
            Who::Chrome,
            Who::Overlay,
            Who::Page(P::Proxy),
            Who::Page(P::Privacy),
            Who::Page(P::Error),
            Who::Page(P::Performance),
        ],
    ),
    ("proxy.activate", &[Who::Overlay, Who::Page(P::Proxy)]),
    ("proxy.set_mode", &[Who::Overlay, Who::Page(P::Proxy)]),
    ("proxy.site_route", &[Who::Overlay, Who::Page(P::Proxy)]),
    ("proxy.rotate_now", &[Who::Overlay, Who::Page(P::Proxy)]),
    ("proxy.test", &[Who::Overlay, Who::Page(P::Proxy)]),
    ("proxy.", &[Who::Page(P::Proxy)]),
    // --- privacy -------------------------------------------------------------
    ("privacy.site_state", &[Who::Overlay, Who::Page(P::Privacy)]),
    (
        "privacy.permission_set",
        &[Who::Overlay, Who::Page(P::Privacy)],
    ),
    (
        "privacy.permission_remove",
        &[Who::Overlay, Who::Page(P::Privacy)],
    ),
    (
        "privacy.set_site_protection",
        &[Who::Overlay, Who::Page(P::Privacy)],
    ),
    ("privacy.clear_site", &[Who::Overlay, Who::Page(P::Privacy)]),
    (
        "privacy.lists",
        &[Who::Page(P::Privacy), Who::Page(P::Settings)],
    ),
    (
        "privacy.set_list",
        &[Who::Page(P::Privacy), Who::Page(P::Settings)],
    ),
    (
        "privacy.update_lists",
        &[Who::Page(P::Privacy), Who::Page(P::Settings)],
    ),
    ("privacy.", &[Who::Page(P::Privacy)]),
    // --- performance ---------------------------------------------------------
    ("perf.", &[Who::Page(P::Performance)]),
    // --- profiles ------------------------------------------------------------
    (
        "profiles.list",
        &[Who::Chrome, Who::Overlay, Who::Page(P::Profiles)],
    ),
    ("profiles.open", &[Who::Overlay, Who::Page(P::Profiles)]),
    ("profiles.", &[Who::Page(P::Profiles)]),
    // --- import from another browser --------------------------------------
    // Listing another browser's extensions and handing the chosen ones to
    // the page of extensions: settings installs nothing itself.
    ("migration.extensions", &[Who::Page(P::Settings)]),
    ("migration.extensions_take", &[Who::Page(P::Settings)]),
    ("migration.", &[Who::Page(P::Settings)]),
    // --- extensions -----------------------------------------------------------
    // Settings shows the recommended extensions and switches them.
    (
        "extensions.list",
        &[Who::Page(P::Extensions), Who::Page(P::Settings)],
    ),
    (
        "extensions.set_enabled",
        &[Who::Page(P::Extensions), Who::Page(P::Settings)],
    ),
    ("extensions.suggest", &[Who::Page(P::Settings)]),
    // The toolbar's buttons open an extension's window; its extensions menu
    // also opens an extension's settings page, pins and unpins, and removes
    // (after asking, as the extensions page does).
    ("extensions.popup", &[Who::Chrome, Who::Overlay]),
    ("extensions.open", &[Who::Overlay, Who::Page(P::Extensions)]),
    ("extensions.pin", &[Who::Overlay, Who::Page(P::Extensions)]),
    (
        "extensions.remove",
        &[Who::Overlay, Who::Page(P::Extensions)],
    ),
    // Several offers installed after one review (the extensions of another
    // browser): only where every other install is said yes to. That page
    // alone takes what settings handed over, and has an unpacked one of
    // them read from the folder the host kept.
    ("extensions.install_many", &[Who::Page(P::Extensions)]),
    ("extensions.take_import", &[Who::Page(P::Extensions)]),
    ("extensions.import_folder", &[Who::Page(P::Extensions)]),
    ("extensions.", &[Who::Page(P::Extensions)]),
    // --- error page ----------------------------------------------------------
    ("error.", &[Who::Page(P::Error)]),
];

fn lookup(command: &str) -> Option<&'static [Who]> {
    let mut best: Option<(&str, &'static [Who])> = None;
    for (pattern, who) in CAPABILITIES {
        let matches = if pattern.ends_with('.') {
            command.starts_with(pattern) && command.len() > pattern.len()
        } else {
            command == *pattern
        };
        if !matches {
            continue;
        }
        // Exact entries are longer than any prefix of the same command, so
        // "longest pattern wins" also makes exact entries win.
        if best.map(|(p, _)| pattern.len() > p.len()).unwrap_or(true) {
            best = Some((pattern, who));
        }
    }
    best.map(|(_, who)| who)
}

/// Is a command name well formed (`namespace.action`, lowercase)?
pub fn is_valid_command_name(command: &str) -> bool {
    command.len() <= 64
        && command.split('.').count() >= 2
        && command.split('.').all(|part| {
            !part.is_empty()
                && part
                    .chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
        })
}

/// May `principal` invoke `command`? Default deny.
pub fn is_allowed(principal: Principal, command: &str) -> bool {
    if principal == Principal::Web || !is_valid_command_name(command) {
        return false;
    }
    let Some(who) = lookup(command) else {
        return false;
    };
    who.iter().any(|entry| match (entry, principal) {
        (Who::Chrome, Principal::Chrome) => true,
        (Who::Overlay, Principal::Overlay) => true,
        (Who::AnyPage, Principal::Page(_)) => true,
        (Who::Page(page), Principal::Page(actual)) => *page == actual,
        _ => false,
    })
}

/// Limits accepted on any single IPC message.
pub const MAX_MESSAGE_BYTES: usize = 2 * 1024 * 1024;

#[cfg(test)]
mod tests {
    use super::*;

    const WIN: UrlFlavor = UrlFlavor::HttpsLocalhost;
    const KIT: UrlFlavor = UrlFlavor::CustomScheme;

    const SAMPLE_COMMANDS: &[&str] = &[
        "page.init",
        "app.info",
        "app.restart",
        "chrome.ready",
        "window.close",
        "overlay.open",
        "command.run",
        "tabs.new",
        "tabs.open",
        "tabs.close",
        "tabs.list",
        "nav.go",
        "nav.retry",
        "omnibox.query",
        "settings.get",
        "settings.set",
        "settings.reset",
        "history.query",
        "history.clear",
        "newtab.sites",
        "bookmarks.tree",
        "bookmarks.add",
        "bookmarks.import",
        "downloads.list",
        "downloads.open",
        "proxy.list",
        "proxy.add",
        "proxy.export",
        "proxy.state",
        "proxy.activate",
        "passwords.list",
        "passwords.import",
        "passwords.reveal",
        "report.preview",
        "report.send",
        "privacy.clear_data",
        "privacy.site_state",
        "perf.snapshot",
        "profiles.list",
        "profiles.delete",
        "migration.sources",
        "migration.run",
        "migration.extensions",
        "migration.extensions_take",
        "migration.close_browser",
        "extensions.list",
        "extensions.install",
        "extensions.install_many",
        "extensions.take_import",
        "extensions.import_folder",
        "extensions.fetch",
        "extensions.remove",
        "error.info",
        "find.start",
        "contextmenu.select",
    ];

    #[test]
    fn web_content_is_allowed_nothing() {
        for command in SAMPLE_COMMANDS {
            assert!(!is_allowed(Principal::Web, command), "{command}");
        }
    }

    #[test]
    fn unknown_and_malformed_commands_are_denied() {
        for principal in [
            Principal::Chrome,
            Principal::Overlay,
            Principal::Page(P::Settings),
        ] {
            for command in [
                "",
                "nope",
                "unknown.command",
                "Tabs.New",
                "tabs.",
                ".new",
                "tabs..new",
                "tabs.new; rm -rf",
                "tabs/new",
                "selftest.run",
                "proxy",
                &"a.".repeat(40),
            ] {
                assert!(!is_allowed(principal, command), "{principal:?} {command:?}");
            }
        }
    }

    #[test]
    fn chrome_controls_the_browser_but_not_page_data() {
        for command in [
            "chrome.ready",
            "window.close",
            "tabs.new",
            "tabs.close",
            "nav.go",
            "find.start",
        ] {
            assert!(is_allowed(Principal::Chrome, command), "{command}");
        }
        for command in [
            "history.query",
            "history.clear",
            "proxy.add",
            "proxy.export",
            "profiles.delete",
            "settings.set",
            "passwords.list",
            "passwords.reveal",
        ] {
            assert!(!is_allowed(Principal::Chrome, command), "{command}");
        }
    }

    /// The toolbar opens extensions' windows; its extensions menu manages
    /// what is installed as far as the extensions page lets the user, but
    /// neither installs anything nor lists more than the menu shows.
    #[test]
    fn the_toolbar_and_its_menu_reach_extensions_only_so_far() {
        assert!(is_allowed(Principal::Chrome, "extensions.popup"));
        for command in [
            "extensions.popup",
            "extensions.open",
            "extensions.pin",
            "extensions.remove",
        ] {
            assert!(is_allowed(Principal::Overlay, command), "{command}");
        }
        for command in [
            "extensions.pin",
            "extensions.remove",
            "extensions.open",
            "extensions.list",
            "extensions.install",
            "extensions.fetch",
            "extensions.upload_begin",
            "extensions.take_offer",
        ] {
            assert!(!is_allowed(Principal::Chrome, command), "{command}");
        }
        for command in [
            "extensions.list",
            "extensions.install",
            "extensions.fetch",
            "extensions.upload_begin",
            "extensions.upload_piece",
            "extensions.upload_end",
            "extensions.discard",
            "extensions.take_offer",
            "extensions.suggest",
            "extensions.set_enabled",
        ] {
            assert!(!is_allowed(Principal::Overlay, command), "{command}");
        }
        // The extensions page keeps everything it had, and pins too.
        for command in [
            "extensions.open",
            "extensions.remove",
            "extensions.pin",
            "extensions.install",
        ] {
            assert!(
                is_allowed(Principal::Page(InternalPage::Extensions), command),
                "{command}"
            );
        }
        // An extension's own page is anybody's: nothing.
        assert!(!is_allowed(Principal::Web, "extensions.popup"));
    }

    /// Several offers are installed after one review only where every
    /// install is said yes to: settings (which will hand over the
    /// extensions of another browser) cannot install them itself.
    #[test]
    fn installing_several_offers_is_the_extensions_pages_alone() {
        let others = InternalPage::ALL
            .into_iter()
            .filter(|page| *page != InternalPage::Extensions)
            .map(Principal::Page);
        for principal in [Principal::Chrome, Principal::Overlay, Principal::Web]
            .into_iter()
            .chain(others)
        {
            assert!(
                !is_allowed(principal, "extensions.install_many"),
                "{principal:?}"
            );
        }
        assert!(is_allowed(
            Principal::Page(InternalPage::Extensions),
            "extensions.install_many"
        ));
    }

    /// The extensions of another browser: settings lists them and hands the
    /// chosen ones over; only the page of extensions takes them, reads an
    /// unpacked one from its folder and installs. Nobody else reaches any
    /// of it - least of all a web page or an extension's page.
    #[test]
    fn the_extensions_of_another_browser_pass_from_settings_to_the_extensions_page_only() {
        let all = || {
            [Principal::Chrome, Principal::Overlay, Principal::Web]
                .into_iter()
                .chain(InternalPage::ALL.into_iter().map(Principal::Page))
        };
        for command in ["migration.extensions", "migration.extensions_take"] {
            for principal in all() {
                assert_eq!(
                    is_allowed(principal, command),
                    principal == Principal::Page(InternalPage::Settings),
                    "{principal:?} {command}"
                );
            }
        }
        for command in [
            "extensions.take_import",
            "extensions.import_folder",
            "extensions.install_many",
        ] {
            for principal in all() {
                assert_eq!(
                    is_allowed(principal, command),
                    principal == Principal::Page(InternalPage::Extensions),
                    "{principal:?} {command}"
                );
            }
        }
        // Settings hands over; it does not fetch, read or install.
        for command in [
            "extensions.fetch",
            "extensions.install",
            "extensions.upload_begin",
            "extensions.discard",
        ] {
            assert!(
                !is_allowed(Principal::Page(InternalPage::Settings), command),
                "{command}"
            );
        }
    }

    #[test]
    fn pages_are_confined_to_their_own_namespace() {
        // (page, allowed, denied)
        let cases: &[(P, &[&str], &[&str])] = &[
            (
                P::History,
                &["history.query", "history.clear", "tabs.open", "page.init"],
                &[
                    "proxy.list",
                    "settings.set",
                    "bookmarks.tree",
                    "tabs.close",
                    "profiles.delete",
                    "window.close",
                    "newtab.add_site",
                    "onboarding.apply",
                ],
            ),
            (
                P::NewTab,
                &[
                    "newtab.sites",
                    "newtab.move_site",
                    "nav.go",
                    "omnibox.query",
                    "settings.get",
                ],
                &[
                    "history.query",
                    "history.clear",
                    "settings.set",
                    "proxy.list",
                    "downloads.open",
                    "migration.run",
                ],
            ),
            (
                P::Proxy,
                &[
                    "proxy.list",
                    "proxy.add",
                    "proxy.export",
                    "proxy.test",
                    "settings.set",
                    "proxy.state",
                ],
                &[
                    "history.query",
                    "bookmarks.tree",
                    "profiles.delete",
                    "privacy.clear_data",
                    "tabs.close",
                    "migration.sources",
                    "migration.run",
                ],
            ),
            (
                P::Settings,
                &[
                    "settings.get",
                    "settings.set",
                    "settings.reset",
                    "app.restart",
                    "search.engines",
                    "migration.sources",
                    "migration.run",
                    // The recommended extension, found and switched here.
                    "extensions.list",
                    "extensions.set_enabled",
                    "extensions.suggest",
                    "settings.choose_download_dir",
                    "settings.default_browser",
                    "settings.make_default_browser",
                    "passwords.list",
                    "passwords.import",
                    "passwords.reveal",
                    "passwords.delete",
                    "passwords.clear",
                ],
                &[
                    "proxy.add",
                    "history.clear",
                    "profiles.delete",
                    "downloads.open",
                    "extensions.install",
                    "extensions.fetch",
                    "extensions.remove",
                    "extensions.upload_begin",
                    "extensions.take_offer",
                ],
            ),
            (
                P::Profiles,
                &[
                    "profiles.list",
                    "profiles.create",
                    "profiles.delete",
                    "profiles.open",
                ],
                &["settings.set", "proxy.list", "history.query"],
            ),
            (
                P::Error,
                &["error.info", "nav.retry", "proxy.state", "tabs.open"],
                &[
                    "settings.get",
                    "settings.set",
                    "history.query",
                    "proxy.list",
                    "nav.go",
                    "downloads.list",
                    "passwords.list",
                    "passwords.reveal",
                ],
            ),
            (
                P::Downloads,
                &["downloads.list", "downloads.open", "downloads.clear"],
                &["history.query", "settings.set", "proxy.list"],
            ),
            (
                P::Extensions,
                &[
                    "extensions.list",
                    "extensions.upload_begin",
                    "extensions.install",
                    "extensions.fetch",
                    "extensions.remove",
                    "extensions.open",
                    "extensions.take_offer",
                    "app.restart",
                    "tabs.open",
                ],
                &[
                    "settings.set",
                    "proxy.add",
                    "history.query",
                    "migration.run",
                    "downloads.open",
                ],
            ),
            (
                P::About,
                &["app.info", "page.init"],
                &[
                    "settings.get",
                    "settings.set",
                    "proxy.state",
                    "history.query",
                ],
            ),
            (
                P::Privacy,
                &["privacy.state", "page.init"],
                &["passwords.list", "passwords.reveal", "passwords.import"],
            ),
        ];
        for (page, allowed, denied) in cases {
            for command in *allowed {
                assert!(
                    is_allowed(Principal::Page(*page), command),
                    "{page:?} should call {command}"
                );
            }
            for command in *denied {
                assert!(
                    !is_allowed(Principal::Page(*page), command),
                    "{page:?} must not call {command}"
                );
            }
        }
    }

    /// The folder picker saves the folder chosen in it: only the settings
    /// page shows it, not the page of downloads, the toolbar or a web page.
    #[test]
    fn only_the_settings_page_opens_the_folder_picker() {
        let command = "settings.choose_download_dir";
        assert!(is_allowed(Principal::Page(P::Settings), command));
        for principal in [
            Principal::Web,
            Principal::Chrome,
            Principal::Overlay,
            Principal::Page(P::Downloads),
            Principal::Page(P::Privacy),
            Principal::Page(P::Proxy),
            Principal::Page(P::About),
            Principal::Page(P::NewTab),
        ] {
            assert!(!is_allowed(principal, command), "{principal:?}");
        }
    }

    /// The saved passwords: the Settings page alone may list, import, reveal,
    /// delete or clear them - no other page, the browser's UI, or web content.
    #[test]
    fn only_the_settings_page_reaches_the_saved_passwords() {
        for command in [
            "passwords.list",
            "passwords.import",
            "passwords.reveal",
            "passwords.delete",
            "passwords.clear",
        ] {
            assert!(
                is_allowed(Principal::Page(P::Settings), command),
                "{command}"
            );
            for principal in [Principal::Web, Principal::Chrome, Principal::Overlay] {
                assert!(!is_allowed(principal, command), "{principal:?} {command}");
            }
            for page in InternalPage::ALL {
                if page != P::Settings {
                    assert!(
                        !is_allowed(Principal::Page(page), command),
                        "{page:?} {command}"
                    );
                }
            }
        }
    }

    #[test]
    fn protected_transfers_are_exclusive_to_the_proxy_manager() {
        for command in ["proxy.archive_export", "proxy.archive_import"] {
            for principal in [Principal::Web, Principal::Chrome, Principal::Overlay] {
                assert!(!is_allowed(principal, command));
            }
            for page in InternalPage::ALL {
                assert_eq!(is_allowed(Principal::Page(page), command), page == P::Proxy);
            }
        }
    }

    #[test]
    fn only_the_proxy_manager_can_bulk_delete_site_rules() {
        let command = "proxy.rules_delete";
        for principal in [Principal::Web, Principal::Chrome, Principal::Overlay] {
            assert!(!is_allowed(principal, command));
        }
        for page in InternalPage::ALL {
            assert_eq!(is_allowed(Principal::Page(page), command), page == P::Proxy);
        }
    }

    #[test]
    fn exact_entries_override_prefixes() {
        // `tabs.` is UI-only, but `tabs.open` is available to pages.
        assert!(is_allowed(Principal::Page(P::History), "tabs.open"));
        assert!(!is_allowed(Principal::Page(P::History), "tabs.close"));
        // `proxy.` is proxy-page-only, but `proxy.state` is readable more widely.
        assert!(is_allowed(Principal::Page(P::Error), "proxy.state"));
        assert!(!is_allowed(Principal::Page(P::Error), "proxy.list"));
        // A prefix never matches a longer different word.
        assert!(!is_allowed(Principal::Page(P::History), "tabs.open_extra"));
        assert!(!is_allowed(Principal::Chrome, "proxy.state_dump"));
    }

    #[test]
    fn principal_requires_matching_view_and_document() {
        let chrome = "https://velocity-ui.localhost/chrome.html";
        let overlay = "https://velocity-ui.localhost/overlay.html";
        let settings = "https://velocity-internal.localhost/pages/settings.html#privacy";
        assert_eq!(
            principal_for(ViewKind::Chrome, chrome, WIN),
            Principal::Chrome
        );
        assert_eq!(
            principal_for(ViewKind::Overlay, overlay, WIN),
            Principal::Overlay
        );
        assert_eq!(
            principal_for(ViewKind::Content, settings, WIN),
            Principal::Page(P::Settings)
        );
        // The right document in the wrong WebView gains nothing.
        assert_eq!(
            principal_for(ViewKind::Content, chrome, WIN),
            Principal::Web
        );
        assert_eq!(
            principal_for(ViewKind::Chrome, overlay, WIN),
            Principal::Web
        );
        assert_eq!(
            principal_for(ViewKind::Chrome, settings, WIN),
            Principal::Web
        );
        assert_eq!(
            principal_for(ViewKind::Overlay, chrome, WIN),
            Principal::Web
        );
        // Web pages, look-alikes and other documents are never trusted.
        for url in [
            "https://example.com/",
            "https://velocity-internal.localhost.evil.com/pages/settings.html",
            "https://velocity-ui.localhost.evil.com/chrome.html",
            "https://velocity-ui.localhost/chrome.html.evil",
            "https://velocity-ui.localhost/other.html",
            "https://velocity-internal.localhost/pages/unknown.html",
            "https://velocity-internal.localhost/js/bridge.js",
            "about:blank",
            "data:text/html,<script>",
            "",
        ] {
            for view in [ViewKind::Chrome, ViewKind::Overlay, ViewKind::Content] {
                assert_eq!(
                    principal_for(view, url, WIN),
                    Principal::Web,
                    "{view:?} {url}"
                );
            }
        }
        assert_eq!(
            principal_for(
                ViewKind::Chrome,
                "velocity-ui://localhost/chrome.html?x=1",
                KIT
            ),
            Principal::Chrome
        );
        assert_eq!(
            principal_for(
                ViewKind::Content,
                "velocity-internal://localhost/pages/proxy.html",
                KIT
            ),
            Principal::Page(P::Proxy)
        );
    }

    #[test]
    fn table_is_well_formed() {
        for (pattern, who) in CAPABILITIES {
            assert!(!who.is_empty(), "{pattern} has no principals");
            let name = pattern.trim_end_matches('.');
            assert!(
                name.split('.').all(|p| !p.is_empty()
                    && p.chars()
                        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')),
                "{pattern}"
            );
        }
        let mut patterns: Vec<_> = CAPABILITIES.iter().map(|(p, _)| *p).collect();
        patterns.sort_unstable();
        let before = patterns.len();
        patterns.dedup();
        assert_eq!(before, patterns.len(), "duplicate capability entries");
    }

    /// Command names passed as string literals to `send(...)` / `call(...)`.
    fn commands_in(source: &str) -> Vec<String> {
        let mut found = Vec::new();
        for marker in ["send(", "call("] {
            let mut rest = source;
            while let Some(at) = rest.find(marker) {
                rest = &rest[at + marker.len()..];
                let Some(body) = rest.trim_start().strip_prefix('"') else {
                    continue;
                };
                if let Some(end) = body.find('"') {
                    if is_valid_command_name(&body[..end]) {
                        found.push(body[..end].to_string());
                    }
                }
            }
        }
        found
    }

    /// The UI and the capability table are written separately; this keeps
    /// them from drifting apart. Every command a UI document sends must be
    /// one that document is allowed to send, otherwise the feature silently
    /// does nothing at run time.
    #[test]
    fn ui_documents_only_send_commands_they_are_allowed() {
        use crate::ui::assets;
        let source =
            |path: &str| String::from_utf8(assets::embedded(path).unwrap().to_vec()).unwrap();
        let mut checked = 0;
        for path in assets::paths().filter(|p| p.ends_with(".js")) {
            let principals: Vec<Principal> = if path.starts_with("js/chrome/") {
                vec![Principal::Chrome]
            } else if path.starts_with("js/overlay/") {
                vec![Principal::Overlay]
            } else if let Some(rest) = path.strip_prefix("js/pages/") {
                let slug = rest.split(['/', '.']).next().unwrap();
                let page = InternalPage::from_slug(slug)
                    .unwrap_or_else(|| panic!("{path} does not belong to an internal page"));
                vec![Principal::Page(page)]
            } else if path == "js/lib/page.js" {
                // Shared by every internal page.
                InternalPage::ALL.into_iter().map(Principal::Page).collect()
            } else {
                continue;
            };
            for command in commands_in(&source(path)) {
                for principal in &principals {
                    assert!(
                        is_allowed(*principal, &command),
                        "{path} sends {command}, which {principal:?} may not call"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 40, "the scan found too few commands ({checked})");
    }

    #[test]
    fn principal_for_rejects_ui_document_suffix_and_traversal_tricks() {
        for bad in [
            "https://velocity-ui.localhost/chrome.html.evil",
            "https://velocity-ui.localhost/chrome.html/extra",
            "https://velocity-ui.localhost/../chrome.html",
            "https://velocity-ui.localhost/chrome.html\\",
            "https://velocity-ui.localhost/overlay.html",
            "https://velocity-ui.localhost:8443/chrome.html",
            "HTTPS://VELOCITY-UI.LOCALHOST/chrome.html",
        ] {
            assert_eq!(
                principal_for(ViewKind::Chrome, bad, WIN),
                Principal::Web,
                "{bad}"
            );
        }
        assert_eq!(
            principal_for(
                ViewKind::Chrome,
                "https://velocity-ui.localhost/chrome.html?v=1#top",
                WIN
            ),
            Principal::Chrome
        );
        assert_eq!(
            principal_for(
                ViewKind::Overlay,
                "https://velocity-ui.localhost/chrome.html",
                WIN
            ),
            Principal::Web
        );
        assert_eq!(
            principal_for(
                ViewKind::Content,
                "https://velocity-ui.localhost/chrome.html",
                WIN
            ),
            Principal::Web
        );
        assert_eq!(
            principal_for(ViewKind::Chrome, "velocity-ui://localhost/chrome.html", KIT),
            Principal::Chrome
        );
    }

    #[test]
    fn is_valid_command_name_enforces_length_and_charset_boundaries() {
        let exact_64 = format!("a.{}", "b".repeat(62));
        assert_eq!(exact_64.len(), 64);
        assert!(is_valid_command_name(&exact_64));
        let too_long = format!("a.{}", "b".repeat(63));
        assert_eq!(too_long.len(), 65);
        assert!(!is_valid_command_name(&too_long));
        assert!(is_valid_command_name("a1_b.c2_d.e3"));
        for bad in ["a.b-c", "a.B", "a.β", "a.", ".b", "a..b", "single", ""] {
            assert!(!is_valid_command_name(bad), "{bad:?}");
        }
    }

    #[test]
    fn capabilities_table_has_unique_valid_patterns_and_non_empty_grants() {
        let mut seen = std::collections::HashSet::new();
        for (pattern, who) in CAPABILITIES {
            assert!(seen.insert(*pattern), "duplicate pattern: {pattern}");
            assert!(!who.is_empty(), "empty grant list for {pattern}");
            assert!(pattern.len() <= 64, "pattern too long: {pattern}");
            let check_target = if pattern.ends_with('.') {
                format!("{pattern}x")
            } else {
                (*pattern).to_string()
            };
            assert!(
                is_valid_command_name(&check_target),
                "invalid pattern syntax: {pattern}"
            );
        }
    }
}
