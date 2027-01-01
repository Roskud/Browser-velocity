//! Browser commands: everything the user can ask the browser to do through a
//! keyboard shortcut, a menu item or a toolbar button.

/// A browser-level action. Commands carry no data beyond what identifies
/// them; anything parameterized (open this URL, close that tab) has its own
/// IPC call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Command {
    // Tabs
    NewTab,
    CloseTab,
    ReopenClosedTab,
    DuplicateTab,
    /// The window's tabs, searched by title and address.
    SearchTabs,
    TogglePinTab,
    ToggleMuteTab,
    NextTab,
    PrevTab,
    /// 1-8 select that tab, 9 selects the last one.
    SelectTab(u8),
    MoveTabLeft,
    MoveTabRight,
    // Windows
    NewWindow,
    NewPrivateWindow,
    CloseWindow,
    /// End the browser, whatever "Keep running in the tray" says.
    Quit,
    ToggleFullscreen,
    // Navigation
    Back,
    Forward,
    Reload,
    HardReload,
    Stop,
    Home,
    FocusAddressBar,
    // Page
    Find,
    FindNext,
    FindPrev,
    ZoomIn,
    ZoomOut,
    ZoomReset,
    Print,
    /// A picture of the page as it is shown, saved as PNG.
    CapturePage,
    ViewSource,
    DevTools,
    // Browser UI
    MainMenu,
    ToggleBookmarksBar,
    BookmarkPage,
    OpenBookmarks,
    OpenHistory,
    OpenDownloads,
    OpenSettings,
    OpenProxyManager,
    OpenPrivacy,
    OpenPerformance,
    OpenProfiles,
    OpenExtensions,
    OpenAbout,
    ClearBrowsingData,
    /// Open the page of the active tab translated into the user's language.
    TranslatePage,
    /// Show the article of the active tab in the reader view (or close it).
    ReaderMode,
    // Proxy
    ProxySwitcher,
    RotateProxy,
    /// Close the open popup, leave fullscreen, or stop loading.
    Escape,
}

/// Commands with a fixed name (everything except `SelectTab`).
const NAMED: &[(Command, &str)] = &[
    (Command::NewTab, "new_tab"),
    (Command::CloseTab, "close_tab"),
    (Command::ReopenClosedTab, "reopen_closed_tab"),
    (Command::DuplicateTab, "duplicate_tab"),
    (Command::SearchTabs, "search_tabs"),
    (Command::TogglePinTab, "toggle_pin_tab"),
    (Command::ToggleMuteTab, "toggle_mute_tab"),
    (Command::NextTab, "next_tab"),
    (Command::PrevTab, "prev_tab"),
    (Command::MoveTabLeft, "move_tab_left"),
    (Command::MoveTabRight, "move_tab_right"),
    (Command::NewWindow, "new_window"),
    (Command::NewPrivateWindow, "new_private_window"),
    (Command::CloseWindow, "close_window"),
    (Command::Quit, "quit"),
    (Command::ToggleFullscreen, "toggle_fullscreen"),
    (Command::Back, "back"),
    (Command::Forward, "forward"),
    (Command::Reload, "reload"),
    (Command::HardReload, "hard_reload"),
    (Command::Stop, "stop"),
    (Command::Home, "home"),
    (Command::FocusAddressBar, "focus_address_bar"),
    (Command::Find, "find"),
    (Command::FindNext, "find_next"),
    (Command::FindPrev, "find_prev"),
    (Command::ZoomIn, "zoom_in"),
    (Command::ZoomOut, "zoom_out"),
    (Command::ZoomReset, "zoom_reset"),
    (Command::Print, "print"),
    (Command::CapturePage, "capture_page"),
    (Command::ViewSource, "view_source"),
    (Command::DevTools, "devtools"),
    (Command::MainMenu, "main_menu"),
    (Command::ToggleBookmarksBar, "toggle_bookmarks_bar"),
    (Command::BookmarkPage, "bookmark_page"),
    (Command::OpenBookmarks, "open_bookmarks"),
    (Command::OpenHistory, "open_history"),
    (Command::OpenDownloads, "open_downloads"),
    (Command::OpenSettings, "open_settings"),
    (Command::OpenProxyManager, "open_proxy_manager"),
    (Command::OpenPrivacy, "open_privacy"),
    (Command::OpenPerformance, "open_performance"),
    (Command::OpenProfiles, "open_profiles"),
    (Command::OpenExtensions, "open_extensions"),
    (Command::OpenAbout, "open_about"),
    (Command::ClearBrowsingData, "clear_browsing_data"),
    (Command::TranslatePage, "translate_page"),
    (Command::ReaderMode, "reader_mode"),
    (Command::ProxySwitcher, "proxy_switcher"),
    (Command::RotateProxy, "rotate_proxy"),
    (Command::Escape, "escape"),
];

const SELECT_TAB_NAMES: [&str; 9] = [
    "select_tab_1",
    "select_tab_2",
    "select_tab_3",
    "select_tab_4",
    "select_tab_5",
    "select_tab_6",
    "select_tab_7",
    "select_tab_8",
    "select_tab_9",
];

impl Command {
    /// Stable name used by the UI (`command.run`).
    pub fn name(self) -> String {
        if let Command::SelectTab(n) = self {
            return SELECT_TAB_NAMES
                .get(usize::from(n).wrapping_sub(1))
                .map_or_else(|| format!("select_tab_{n}"), |name| (*name).to_string());
        }
        NAMED
            .iter()
            .find(|(command, _)| *command == self)
            .map(|(_, name)| (*name).to_string())
            .unwrap_or_default()
    }

    pub fn from_name(name: &str) -> Option<Command> {
        if let Some(n) = name.strip_prefix("select_tab_") {
            return match n.as_bytes() {
                [b @ b'1'..=b'9'] => Some(Command::SelectTab(b - b'0')),
                _ => None,
            };
        }
        NAMED
            .iter()
            .find(|(_, candidate)| *candidate == name)
            .map(|(command, _)| *command)
    }

    /// Every command (with `SelectTab` expanded), for tests and the UI.
    pub fn all() -> Vec<Command> {
        let mut all = Vec::with_capacity(NAMED.len() + SELECT_TAB_NAMES.len());
        all.extend(NAMED.iter().map(|(command, _)| *command));
        all.extend((1..=9).map(Command::SelectTab));
        all
    }
}

/// Zoom levels offered by Ctrl+Plus / Ctrl+Minus, as factors.
pub const ZOOM_STEPS: &[f64] = &[
    0.25, 0.33, 0.5, 0.67, 0.75, 0.8, 0.9, 1.0, 1.1, 1.25, 1.5, 1.75, 2.0, 2.5, 3.0, 4.0, 5.0,
];

/// The next zoom step above (`zoom_in`) or below the current factor.
/// The key, in `site_settings`, of the zoom chosen for a site.
pub const SITE_ZOOM_KEY: &str = "zoom";

/// The key, in `site_settings`, for permanently muting a site (`"1"`).
pub const SITE_MUTE_KEY: &str = "muted";

/// Is `zoom` one a site may be kept at: within the range the steps cover
/// (Ctrl+wheel zooms by the engine's own steps, not only these), and not
/// 100% (which is no setting at all)? A stored value that is not is ignored.
pub fn valid_site_zoom(zoom: f64) -> bool {
    zoom.is_finite()
        && (zoom - 1.0).abs() > 0.001
        && zoom >= ZOOM_STEPS[0] - 0.001
        && zoom <= ZOOM_STEPS[ZOOM_STEPS.len() - 1] + 0.001
}

pub fn next_zoom(current: f64, zoom_in: bool) -> f64 {
    if !current.is_finite() {
        return 1.0;
    }
    const EPSILON: f64 = 0.005;
    if zoom_in {
        ZOOM_STEPS
            .iter()
            .copied()
            .find(|step| *step > current + EPSILON)
            .unwrap_or(*ZOOM_STEPS.last().expect("non-empty"))
    } else {
        ZOOM_STEPS
            .iter()
            .rev()
            .copied()
            .find(|step| *step < current - EPSILON)
            .unwrap_or(ZOOM_STEPS[0])
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_zoom_step_other_than_100_percent_is_kept_for_a_site() {
        assert!(valid_site_zoom(1.25));
        assert!(valid_site_zoom(ZOOM_STEPS[0]));
        assert!(!valid_site_zoom(1.0));
        // The engine's own step (Ctrl+wheel) between two of these.
        assert!(valid_site_zoom(0.8));
        assert!(!valid_site_zoom(0.1));
        assert!(!valid_site_zoom(f64::NAN));
        assert!(!valid_site_zoom(f64::INFINITY));
        assert!(!valid_site_zoom(f64::NEG_INFINITY));
        assert!(!valid_site_zoom(-1.0));
        assert!(!valid_site_zoom(0.24));
        assert!(!valid_site_zoom(5.01));
        assert!(!valid_site_zoom(1.0005));
        assert!(!valid_site_zoom(100.0));
    }
    use std::collections::HashSet;

    #[test]
    fn names_roundtrip_and_are_unique() {
        let all = Command::all();
        let names: HashSet<String> = all.iter().map(|c| c.name()).collect();
        assert_eq!(names.len(), all.len());
        for command in all {
            let name = command.name();
            assert!(!name.is_empty());
            assert_eq!(Command::from_name(&name), Some(command), "{name}");
        }
    }

    #[test]
    fn unknown_names() {
        for name in [
            "",
            "nope",
            "select_tab_0",
            "select_tab_01",
            "select_tab_+1",
            "select_tab_-1",
            "select_tab_10",
            "select_tab_x",
            "NEW_TAB",
        ] {
            assert_eq!(Command::from_name(name), None, "{name}");
        }
    }

    #[test]
    fn zoom_steps() {
        assert!(ZOOM_STEPS.windows(2).all(|w| w[0] < w[1]));
        assert_eq!(next_zoom(1.0, true), 1.1);
        assert_eq!(next_zoom(1.0, false), 0.9);
        assert_eq!(next_zoom(5.0, true), 5.0);
        assert_eq!(next_zoom(0.25, false), 0.25);
        // Arbitrary factors (e.g. from Ctrl+wheel) snap to the next step.
        assert_eq!(next_zoom(1.07, true), 1.1);
        assert_eq!(next_zoom(1.07, false), 1.0);
        // Floating point noise around a step does not get stuck.
        assert_eq!(next_zoom(1.1000001, true), 1.25);
        assert_eq!(next_zoom(0.8999999, false), 0.8);
        // Non-finite zoom factors recover safely to 100% instead of clamping to an extreme.
        assert_eq!(next_zoom(f64::NAN, true), 1.0);
        assert_eq!(next_zoom(f64::INFINITY, false), 1.0);
        assert_eq!(next_zoom(f64::NEG_INFINITY, true), 1.0);
    }
}
