//! Typed, validated, per-profile browser settings.
//!
//! Every field of [`Settings`] is stored as one row of the `settings` table
//! (key = field name, value = JSON). Unknown or malformed rows fall back to
//! the default for that field, so a damaged value can never prevent start-up.

pub mod search;

use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::{
    proxy::config::{FailoverSettings, ProxyEngine, ProxyMode, RotationSettings},
    storage,
};

#[derive(Debug, thiserror::Error)]
pub enum SettingsError {
    #[error("unknown setting '{0}'")]
    UnknownKey(String),
    #[error("invalid value for '{key}': {reason}")]
    InvalidValue { key: String, reason: String },
    #[error(transparent)]
    Storage(#[from] storage::Error),
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum StartupMode {
    NewTab,
    #[default]
    RestoreSession,
    Homepage,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Theme {
    #[default]
    Dark,
    Light,
    System,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WebsiteTheme {
    /// Use Chromium's platform preference without attaching a media override.
    #[default]
    Native,
    Light,
    Dark,
    Browser,
}

impl WebsiteTheme {
    pub fn override_dark(self, browser_dark: bool) -> Option<bool> {
        match self {
            Self::Native => None,
            Self::Light => Some(false),
            Self::Dark => Some(true),
            Self::Browser => Some(browser_dark),
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum Density {
    #[default]
    Comfortable,
    Compact,
}

/// Size of the interface's own text: tabs, menus, the browser's pages.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum UiFontSize {
    Small,
    #[default]
    Medium,
    Large,
}

/// How round the corners of tabs, fields, menus and cards are.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum CornerStyle {
    Square,
    #[default]
    Rounded,
    Round,
}

/// Which tabs show their close button.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TabCloseButtons {
    /// The selected tab and the one under the pointer.
    #[default]
    Hover,
    /// Every tab wide enough to have one.
    Always,
}

/// The backdrop of the new tab page.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum NewTabBackground {
    Plain,
    /// A still fjord with an accent glow. Keeps the original stored name.
    #[default]
    Glow,
    /// Slowly drifting accent-coloured light (still when animations are off).
    Aurora,
}

/// The key held over a link to preview it (Link Peek).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum PeekKey {
    #[default]
    Shift,
    Alt,
}

impl PeekKey {
    pub fn as_str(self) -> &'static str {
        match self {
            PeekKey::Shift => "shift",
            PeekKey::Alt => "alt",
        }
    }
}

/// WebView2 tracking prevention level (Edge's built-in tracker blocking).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum TrackingLevel {
    Off,
    Basic,
    #[default]
    Balanced,
    Strict,
}

/// WebRTC IP handling policy. Values mirror Chromium's policy names.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "snake_case")]
pub enum WebRtcPolicy {
    /// Chromium default; when a proxy is active, Velocity still restricts
    /// non-proxied UDP while the kill switch is on.
    #[default]
    Auto,
    /// Chromium's unrestricted default in every mode.
    Default,
    /// Only the default route's public address is exposed.
    PublicInterfaceOnly,
    /// WebRTC may only use TCP through the proxy; no direct UDP.
    DisableNonProxiedUdp,
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(default)]
pub struct ClearOnExit {
    pub history: bool,
    pub downloads: bool,
    pub cookies: bool,
    pub cache: bool,
}

impl ClearOnExit {
    pub fn any(&self) -> bool {
        self.history || self.downloads || self.cookies || self.cache
    }
}

/// The widgets the new tab page offers: the weather of a place, how busy
/// the computer is (processor and memory), exchange rates, and a note of
/// the user's.
pub const NEWTAB_WIDGETS: &[&str] = &["weather", "rates", "system", "note"];
/// The most the note widget holds.
pub const NEWTAB_NOTE_MAX_CHARS: usize = 2000;

/// All persisted settings of one profile.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    // ---- General ---------------------------------------------------------
    pub startup_mode: StartupMode,
    pub homepage: String,
    pub show_home_button: bool,
    /// Id of a built-in search engine, or "custom".
    pub search_engine: String,
    /// Search URL template with `%s` for the query (used when engine = custom).
    pub custom_search_url: String,
    /// "auto" (system language) or a UI language code ("en", "ru", "uk").
    pub language: String,

    // ---- Appearance ------------------------------------------------------
    pub theme: Theme,
    pub website_theme: WebsiteTheme,
    pub accent: String,
    /// The row of bookmarks under the address bar. Shown unless the user
    /// hides it: a bookmark added with the star lands there.
    pub show_bookmarks_bar: bool,
    pub native_window_frame: bool,
    pub density: Density,
    /// Smooth UI micro-animations (tabs, buttons, popups, infobars).
    #[serde(default = "yes")]
    pub ui_animations: bool,
    /// Modern Firefox-style floating pill tabs in the tab strip.
    #[serde(default = "yes")]
    pub floating_tabs: bool,
    /// Soft translucent/layered highlights on popups, tabs, and focused inputs.
    #[serde(default = "yes")]
    pub translucent_surfaces: bool,
    /// New tabs slide open and the active tab's highlight moves smoothly.
    #[serde(default = "yes")]
    pub tab_animations: bool,
    /// Menus and popups fade in, scaled from where they open.
    #[serde(default = "yes")]
    pub popup_animations: bool,
    /// The browser's own pages fade in, and their cards lift under the
    /// pointer.
    #[serde(default = "yes")]
    pub page_animations: bool,
    /// Text size of the interface.
    #[serde(default)]
    pub ui_font_size: UiFontSize,
    /// Corner roundness of the interface.
    #[serde(default)]
    pub corner_style: CornerStyle,
    /// The tab strip and toolbar take a tint of the accent colour.
    #[serde(default)]
    pub tinted_chrome: bool,
    /// Which tabs show their close button.
    #[serde(default)]
    pub tab_close_buttons: TabCloseButtons,
    /// Slim scrollbars that widen under the pointer, on the browser's pages
    /// and in menus.
    #[serde(default = "yes")]
    pub thin_scrollbars: bool,
    /// Icons beside the items of menus.
    #[serde(default = "yes")]
    pub menu_icons: bool,
    /// The backdrop of the new tab page.
    #[serde(default)]
    pub newtab_background: NewTabBackground,
    /// The time and a greeting above the new tab page's search box.
    #[serde(default = "yes")]
    pub newtab_clock: bool,
    /// The widgets the user put on the new tab page, in their order (see
    /// [`NEWTAB_WIDGETS`]): none until the user adds one.
    #[serde(default)]
    pub newtab_widgets: Vec<String>,
    /// The place whose weather the weather widget shows, as the user typed
    /// it.
    #[serde(default)]
    pub newtab_weather_city: String,
    /// The text of the note widget: kept on this computer only.
    #[serde(default)]
    pub newtab_note: String,
    /// The currency the rates widget shows rates in ("RUB"); empty: the
    /// one of the interface's language.
    #[serde(default)]
    pub newtab_currency: String,

    // ---- Tabs ------------------------------------------------------------
    /// Minutes of inactivity before a background tab is suspended (0 = never).
    pub tab_sleep_minutes: u32,
    /// Minutes of inactivity before a background tab is unloaded (0 = never).
    pub tab_discard_minutes: u32,
    pub preload_new_tab: bool,
    pub confirm_close_multiple: bool,
    pub new_tab_next_to_current: bool,
    /// Closing the last window hides it in the notification area: the
    /// browser (its tabs, downloads and proxy service) keeps running until
    /// "Exit" is chosen in the icon's menu.
    #[serde(default)]
    pub minimize_to_tray: bool,

    // ---- Page tools ------------------------------------------------------
    /// A link hovered with `link_peek_key` held opens in a preview over the
    /// page (Link Peek).
    #[serde(default = "yes")]
    pub link_peek: bool,
    #[serde(default)]
    pub link_peek_key: PeekKey,
    /// Text selected in a page gets a bar of actions next to it.
    #[serde(default = "yes")]
    pub smart_selection: bool,

    // ---- Downloads -------------------------------------------------------
    /// Empty = the system Downloads folder.
    pub download_dir: String,
    pub ask_download_location: bool,
    /// Show a short notice when a download starts.
    #[serde(default = "yes")]
    pub notify_on_download_start: bool,

    // ---- Privacy ---------------------------------------------------------
    pub tracking_prevention: TrackingLevel,
    pub adblock_enabled: bool,
    /// Contact unvisited bookmarks and shortcuts for their missing icons.
    #[serde(default)]
    pub prefetch_site_icons: bool,
    pub webrtc_policy: WebRtcPolicy,
    /// The engine's own password saving (WebView2's built-in, which keeps
    /// what it saves to itself).
    pub password_autosave: bool,
    pub general_autofill: bool,
    /// Offer the saved passwords of a site on its sign-in pages.
    #[serde(default = "yes")]
    pub password_autofill: bool,
    /// Offer to save the password the user signs in with.
    #[serde(default = "yes")]
    pub password_offer_save: bool,
    /// Offer a strong password in fields for a new one (sign-up forms).
    #[serde(default = "yes")]
    pub password_suggest: bool,
    /// Sites (`scheme://host[:port]`) the user asked never to be offered to
    /// save a password for.
    pub password_never_save: Vec<String>,
    pub block_notification_requests: bool,
    pub clear_on_exit: ClearOnExit,

    // ---- Proxy -----------------------------------------------------------
    pub proxy_mode: ProxyMode,
    pub proxy_active_id: Option<i64>,
    /// Subscription and region for automatic selection in fixed mode.
    #[serde(default)]
    pub proxy_auto_country: Option<crate::proxy::config::CountryKey>,
    pub proxy_pac_url: String,
    /// Mandatory proxy ("kill switch"): never fall back to a direct
    /// connection when the proxy is unavailable.
    pub proxy_kill_switch: bool,
    pub proxy_engine: ProxyEngine,
    /// Connect to private/LAN addresses directly instead of through the proxy.
    pub proxy_bypass_lan: bool,
    pub proxy_rotation: RotationSettings,
    pub proxy_failover: FailoverSettings,
    /// HTTPS endpoint used to determine the external IP address.
    pub proxy_check_url: String,

    // ---- Performance / advanced -------------------------------------------
    pub hardware_acceleration: bool,
    pub devtools_enabled: bool,
    pub file_urls_enabled: bool,

    // ---- Updates ----------------------------------------------------------
    /// Tell the user when a newer version is published. On by default; a
    /// setting written before this existed is read as on.
    #[serde(default = "yes")]
    pub update_notifications_enabled: bool,
    /// After a run that did not end as it should, offer at the next start
    /// to send an error report. On by default; a setting written before
    /// this existed is read as on.
    #[serde(default = "yes")]
    pub crash_reports_ask: bool,

    // ---- Default browser ------------------------------------------------------
    /// At start, offer to make Velocity the default browser of Windows while
    /// it is not. On by default; a setting written before this existed is
    /// read as on.
    #[serde(default = "yes")]
    pub default_browser_prompt: bool,

    // ---- Translation --------------------------------------------------------
    /// Offer to translate pages in another language than the user's.
    #[serde(default = "yes")]
    pub translate_offer: bool,
    /// The language pages are translated into; empty for the language of
    /// Windows.
    pub translate_target: String,
    /// Languages the user asked never to be offered a translation from.
    pub translate_never: Vec<String>,

    // ---- Onboarding & notifications -----------------------------------------
    /// Whether the first-run setup wizard has been completed or dismissed.
    #[serde(default)]
    pub onboarding_completed: bool,
    /// Show notifications when a selected proxy or VPN stops responding.
    /// (That traffic went out directly instead is said whatever this is.)
    #[serde(default = "yes")]
    pub notify_proxy_issues: bool,
    /// Connect through the chosen proxy or VPN as soon as the browser
    /// starts. Off: every start is without it (the mode is "direct"); the
    /// one chosen stays chosen, to be switched on with one click.
    #[serde(default = "yes")]
    pub proxy_connect_on_start: bool,
}

fn yes() -> bool {
    true
}

pub const DEFAULT_HOMEPAGE: &str = "velocity://newtab";
pub const DEFAULT_CHECK_URL: &str = "https://www.cloudflare.com/cdn-cgi/trace";

impl Default for Settings {
    fn default() -> Self {
        Self {
            startup_mode: StartupMode::RestoreSession,
            homepage: DEFAULT_HOMEPAGE.into(),
            show_home_button: false,
            search_engine: "duckduckgo".into(),
            custom_search_url: String::new(),
            language: "auto".into(),

            theme: Theme::System,
            website_theme: WebsiteTheme::Native,
            accent: "violet".into(),
            show_bookmarks_bar: true,
            native_window_frame: false,
            density: Density::Comfortable,
            ui_animations: true,
            floating_tabs: true,
            translucent_surfaces: true,
            tab_animations: true,
            popup_animations: true,
            page_animations: true,
            ui_font_size: UiFontSize::Medium,
            corner_style: CornerStyle::Rounded,
            tinted_chrome: false,
            tab_close_buttons: TabCloseButtons::Hover,
            thin_scrollbars: true,
            menu_icons: true,
            newtab_background: NewTabBackground::Glow,
            newtab_clock: true,
            newtab_widgets: Vec::new(),
            newtab_weather_city: String::new(),
            newtab_note: String::new(),
            newtab_currency: String::new(),

            // Background tabs suspend after ten minutes idle - WebView2's
            // TrySuspend trims their memory and resumes them instantly - and
            // their renderer is destroyed after two hours. Both are
            // adjustable in Settings - Tabs - Memory.
            tab_sleep_minutes: 10,
            tab_discard_minutes: 120,
            preload_new_tab: true,
            confirm_close_multiple: false,
            new_tab_next_to_current: false,
            minimize_to_tray: false,

            link_peek: true,
            link_peek_key: PeekKey::Shift,
            smart_selection: true,

            download_dir: String::new(),
            ask_download_location: false,
            notify_on_download_start: true,

            tracking_prevention: TrackingLevel::Balanced,
            adblock_enabled: true,
            prefetch_site_icons: false,
            webrtc_policy: WebRtcPolicy::Auto,
            password_autosave: false,
            general_autofill: true,
            password_autofill: true,
            password_offer_save: true,
            password_suggest: true,
            password_never_save: Vec::new(),
            block_notification_requests: false,
            clear_on_exit: ClearOnExit::default(),

            proxy_mode: ProxyMode::Direct,
            proxy_active_id: None,
            proxy_auto_country: None,
            proxy_pac_url: String::new(),
            // On by default: someone who picks a proxy expects their traffic
            // to stop, not to continue without it, when the proxy fails.
            proxy_kill_switch: true,
            proxy_engine: ProxyEngine::Auto,
            proxy_bypass_lan: true,
            proxy_rotation: RotationSettings::default(),
            proxy_failover: FailoverSettings::default(),
            proxy_check_url: DEFAULT_CHECK_URL.into(),

            hardware_acceleration: true,
            devtools_enabled: true,
            file_urls_enabled: true,

            update_notifications_enabled: true,
            crash_reports_ask: true,
            default_browser_prompt: true,
            translate_offer: true,
            translate_target: String::new(),
            translate_never: Vec::new(),

            onboarding_completed: false,
            notify_proxy_issues: true,
            proxy_connect_on_start: true,
        }
    }
}

/// Settings baked into the WebView2 environment (browser arguments or
/// environment options): changing them only takes effect after a restart.
pub const RESTART_KEYS: &[&str] = &[
    "hardware_acceleration",
    "webrtc_policy",
    "native_window_frame",
    "tracking_prevention",
];

pub const ACCENTS: &[&str] = &[
    "violet", "blue", "cyan", "emerald", "amber", "rose", "arctic",
];
pub const LANGUAGES: &[&str] = &["auto", "en", "ru", "uk"];

impl Settings {
    fn to_map(&self) -> Map<String, Value> {
        match serde_json::to_value(self) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        }
    }

    /// Every setting key, in declaration order.
    /// At start, with "connect at start" off: the browser starts without its
    /// proxy or VPN. Returns whether the mode changed (to be saved).
    pub fn start_disconnected_if_asked(&mut self) -> bool {
        if self.proxy_connect_on_start
            || !matches!(self.proxy_mode, ProxyMode::Fixed | ProxyMode::Rotation)
        {
            return false;
        }
        self.proxy_mode = ProxyMode::Direct;
        true
    }

    pub fn may_prefetch_site_icons(&self, private: bool) -> bool {
        self.prefetch_site_icons && !private
    }

    pub fn keys() -> Vec<String> {
        Settings::default()
            .to_map()
            .into_iter()
            .map(|(k, _)| k)
            .collect()
    }

    /// Reset browser preferences only. User text and network profiles must
    /// survive. Compare two snapshots once instead of serializing all
    /// settings repeatedly for every untouched key.
    pub fn reset_values(&self) -> Map<String, Value> {
        let current = self.to_map();
        let mut defaults = Settings::default().to_map();
        defaults.retain(|key, value| {
            key != "newtab_note" && !key.starts_with("proxy_") && current.get(key) != Some(value)
        });
        defaults
    }

    /// Returns the explicit list of keys belonging to a settings section reset.
    /// Proxy settings (`proxy_*`) and the shared new-tab note are never included.
    pub fn section_keys(section: &str) -> Option<&'static [&'static str]> {
        Some(match section {
            "general" => &[
                "startup_mode",
                "homepage",
                "show_home_button",
                "search_engine",
                "custom_search_url",
                "language",
                "default_browser_prompt",
                "translate_offer",
                "translate_target",
                "translate_never",
            ],
            "appearance" => &[
                "theme",
                "website_theme",
                "accent",
                "show_bookmarks_bar",
                "native_window_frame",
                "density",
                "ui_animations",
                "floating_tabs",
                "translucent_surfaces",
                "tab_animations",
                "popup_animations",
                "page_animations",
                "ui_font_size",
                "corner_style",
                "tinted_chrome",
                "tab_close_buttons",
                "thin_scrollbars",
                "menu_icons",
                "newtab_background",
                "newtab_clock",
                "newtab_widgets",
                "newtab_weather_city",
                "newtab_currency",
            ],
            "tabs" => &[
                "tab_sleep_minutes",
                "tab_discard_minutes",
                "preload_new_tab",
                "confirm_close_multiple",
                "new_tab_next_to_current",
                "minimize_to_tray",
                "link_peek",
                "link_peek_key",
                "smart_selection",
                "hardware_acceleration",
            ],
            "downloads" => &[
                "download_dir",
                "ask_download_location",
                "notify_on_download_start",
            ],
            "privacy" => &[
                "tracking_prevention",
                "adblock_enabled",
                "prefetch_site_icons",
                "webrtc_policy",
                "password_autosave",
                "general_autofill",
                "password_autofill",
                "password_offer_save",
                "password_suggest",
                "password_never_save",
                "block_notification_requests",
                "clear_on_exit",
                "notify_proxy_issues",
            ],
            "advanced" => &[
                "devtools_enabled",
                "file_urls_enabled",
                "update_notifications_enabled",
                "crash_reports_ask",
            ],
            _ => return None,
        })
    }

    /// Returns only the keys of `section` whose current value differs from default.
    pub fn section_reset_values(&self, section: &str) -> Option<Map<String, Value>> {
        let keys = Self::section_keys(section)?;
        let current = self.to_map();
        let defaults = Settings::default().to_map();
        let mut out = Map::new();
        for &key in keys {
            if key == "newtab_note" || key.starts_with("proxy_") {
                continue;
            }
            if let Some(default_val) = defaults.get(key) {
                if current.get(key) != Some(default_val) {
                    out.insert(key.to_string(), default_val.clone());
                }
            }
        }
        Some(out)
    }

    /// The note is shared by all regular windows. Compare with the text the
    /// user actually edited on the DB thread, not a possibly older UI cache.
    /// Return the current text on conflict without overwriting either draft.
    pub fn save_note(
        conn: &mut Connection,
        expected: &str,
        text: &str,
    ) -> storage::Result<Option<String>> {
        use rusqlite::OptionalExtension;
        if text.chars().count() > NEWTAB_NOTE_MAX_CHARS {
            return Err(storage::Error::Invalid("note too long".into()));
        }
        let tx = conn.transaction()?;
        let stored: Option<String> = tx
            .prepare_cached("SELECT value FROM settings WHERE key='newtab_note'")?
            .query_row([], |row| row.get(0))
            .optional()?;
        let current = stored
            .and_then(|raw| serde_json::from_str::<String>(&raw).ok())
            .filter(|s| s.chars().count() <= NEWTAB_NOTE_MAX_CHARS)
            .unwrap_or_default();
        if current == text {
            return Ok(None);
        }
        if current != expected {
            return Ok(Some(current));
        }
        tx.prepare_cached(
            "INSERT INTO settings (key, value) VALUES ('newtab_note', ?1)
                    ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )?
        .execute([Value::String(text.to_owned()).to_string()])?;
        tx.commit()?;
        Ok(None)
    }

    /// Loads settings, falling back to the default for any missing or
    /// malformed key.
    pub fn load(conn: &Connection) -> storage::Result<Settings> {
        let mut map = Settings::default().to_map();
        let mut stmt = conn.prepare_cached("SELECT key, value FROM settings")?;
        let rows = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })?;
        let mut parsed = Vec::new();
        for row in rows {
            let (key, raw) = row?;
            if !map.contains_key(&key) {
                continue; // not a Settings field (other modules use this table too)
            }
            match serde_json::from_str::<Value>(&raw) {
                Ok(value) => parsed.push((key, value)),
                Err(_) => tracing::warn!(key, "ignoring unparsable setting"),
            }
        }

        if parsed.is_empty() {
            return Ok(Settings::default());
        }
        // The common case: every stored value is still valid together,
        // exactly as it was when `save_all` last wrote it. Applying all of
        // them at once and validating the whole struct a single time gets
        // there regardless of the order SQLite happens to return rows in -
        // unlike validating after each one, which breaks for a pair like
        // proxy_mode/proxy_pac_url where one field's validity depends on
        // another that may not have been applied yet.
        let mut whole = map.clone();
        for (key, value) in &parsed {
            whole.insert(key.clone(), value.clone());
        }
        if let Ok(settings) = serde_json::from_value::<Settings>(Value::Object(whole)) {
            if settings.validate().is_ok() {
                return Ok(settings);
            }
        }

        // The stored rows don't hold together as a whole - not just an
        // artifact of application order, since that was already ruled out
        // above. First drop only rows that fail type deserialization so
        // valid coupled pairs (like `proxy_mode` + `proxy_pac_url`) survive
        // even when an unrelated key (like `theme`) is invalid.
        let mut typed = map.clone();
        for (key, value) in &parsed {
            let mut probe = map.clone();
            probe.insert(key.clone(), value.clone());
            if serde_json::from_value::<Settings>(Value::Object(probe)).is_ok() {
                typed.insert(key.clone(), value.clone());
            } else {
                tracing::warn!(key, "ignoring invalid stored setting");
            }
        }
        if let Ok(settings) = serde_json::from_value::<Settings>(Value::Object(typed)) {
            if settings.validate().is_ok() {
                return Ok(settings);
            }
        }

        // Still inconsistent after dropping bad types: fall back to accepting
        // rows one at a time, keeping whatever validates and reverting the rest.
        for (key, value) in parsed {
            let previous = map.insert(key.clone(), value);
            let ok = serde_json::from_value::<Settings>(Value::Object(map.clone()))
                .ok()
                .map(|s| s.validate().is_ok())
                .unwrap_or(false);
            if !ok {
                tracing::warn!(key, "ignoring invalid stored setting");
                if let Some(previous) = previous {
                    map.insert(key, previous);
                }
            }
        }
        Ok(serde_json::from_value(Value::Object(map)).unwrap_or_default())
    }

    /// Returns a copy with `key` set to `value`, after type checking and
    /// validation. Does not persist.
    pub fn with(&self, key: &str, value: Value) -> Result<Settings, SettingsError> {
        let mut map = self.to_map();
        if !map.contains_key(key) {
            return Err(SettingsError::UnknownKey(key.to_string()));
        }
        map.insert(key.to_string(), value);
        let updated: Settings = serde_json::from_value(Value::Object(map)).map_err(|err| {
            SettingsError::InvalidValue {
                key: key.to_string(),
                reason: err.to_string(),
            }
        })?;
        updated
            .validate()
            .map_err(|reason| SettingsError::InvalidValue {
                key: key.to_string(),
                reason,
            })?;
        Ok(updated)
    }

    /// Applies multiple `(key, value)` updates in a single JSON round-trip on
    /// the happy path, returning the updated settings and the deduplicated
    /// list of keys whose value actually changed.
    pub fn with_many(
        &self,
        pairs: impl IntoIterator<Item = (String, Value)>,
    ) -> Result<(Settings, Vec<String>), SettingsError> {
        let entries: Vec<(String, Value)> = pairs.into_iter().collect();
        let mut map = self.to_map();
        let mut changed_keys = Vec::new();
        for (key, value) in &entries {
            let Some(current) = map.get(key) else {
                return Err(SettingsError::UnknownKey(key.clone()));
            };
            if current != value {
                map.insert(key.clone(), value.clone());
                if !changed_keys.iter().any(|existing| existing == key) {
                    changed_keys.push(key.clone());
                }
            }
        }
        if changed_keys.is_empty() {
            return Ok((self.clone(), Vec::new()));
        }
        if let Ok(updated) = serde_json::from_value::<Settings>(Value::Object(map)) {
            if updated.validate().is_ok() {
                return Ok((updated, changed_keys));
            }
        }
        // Slow fallback to report the exact offending key and reason.
        let mut updated = self.clone();
        changed_keys.clear();
        for (key, value) in entries {
            let next = updated.with(&key, value)?;
            if next != updated {
                updated = next;
                if !changed_keys.iter().any(|existing| existing == &key) {
                    changed_keys.push(key);
                }
            }
        }
        Ok((updated, changed_keys))
    }

    /// JSON value of one key.
    pub fn get(&self, key: &str) -> Option<Value> {
        self.to_map().remove(key)
    }

    /// Persists a single key of `self`.
    pub fn save_key(&self, conn: &Connection, key: &str) -> Result<(), SettingsError> {
        let value = self
            .get(key)
            .ok_or_else(|| SettingsError::UnknownKey(key.to_string()))?;
        conn.prepare_cached(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value
             WHERE settings.value IS NOT excluded.value",
        )
        .and_then(|mut stmt| stmt.execute(params![key, value.to_string()]))
        .map_err(storage::Error::from)?;
        Ok(())
    }

    /// Persists every key atomically inside a savepoint.
    pub fn save_all(&self, conn: &Connection) -> Result<(), SettingsError> {
        let map = self.to_map();
        conn.execute_batch("SAVEPOINT settings_save_all")
            .map_err(storage::Error::from)?;
        let outcome = (|| -> Result<(), SettingsError> {
            let mut stmt = conn
                .prepare_cached(
                    "INSERT INTO settings (key, value) VALUES (?1, ?2)
                     ON CONFLICT(key) DO UPDATE SET value = excluded.value
                     WHERE settings.value IS NOT excluded.value",
                )
                .map_err(storage::Error::from)?;
            for (key, value) in &map {
                stmt.execute(params![key, value.to_string()])
                    .map_err(storage::Error::from)?;
            }
            Ok(())
        })();
        if outcome.is_ok() {
            if let Err(err) = conn.execute_batch("RELEASE settings_save_all") {
                let _ =
                    conn.execute_batch("ROLLBACK TO settings_save_all; RELEASE settings_save_all");
                return Err(storage::Error::from(err).into());
            }
        } else {
            let _ = conn.execute_batch("ROLLBACK TO settings_save_all; RELEASE settings_save_all");
        }
        outcome
    }

    /// Semantic validation beyond what the types enforce.
    pub fn validate(&self) -> Result<(), String> {
        for (index, widget) in self.newtab_widgets.iter().enumerate() {
            if !NEWTAB_WIDGETS.contains(&widget.as_str()) {
                return Err(format!(
                    "newtab_widgets: each must be one of {NEWTAB_WIDGETS:?}"
                ));
            }
            if self.newtab_widgets[..index].contains(widget) {
                return Err("newtab_widgets: a widget is there once".into());
            }
        }
        if self.newtab_weather_city.chars().count() > 100
            || self.newtab_weather_city.chars().any(char::is_control)
        {
            return Err(
                "newtab_weather_city: at most 100 characters, no control characters".into(),
            );
        }
        if !self.newtab_currency.is_empty()
            && !crate::widgets::CURRENCIES.contains(&self.newtab_currency.as_str())
        {
            return Err(format!(
                "newtab_currency must be one of {:?}",
                crate::widgets::CURRENCIES
            ));
        }
        if self.newtab_note.chars().count() > NEWTAB_NOTE_MAX_CHARS {
            return Err(format!(
                "newtab_note: at most {NEWTAB_NOTE_MAX_CHARS} characters"
            ));
        }
        if !ACCENTS.contains(&self.accent.as_str()) {
            return Err(format!("accent must be one of {ACCENTS:?}"));
        }
        if !LANGUAGES.contains(&self.language.as_str()) {
            return Err(format!("language must be one of {LANGUAGES:?}"));
        }
        if self.tab_sleep_minutes > 24 * 60 || self.tab_discard_minutes > 7 * 24 * 60 {
            return Err("tab timeout is out of range".into());
        }
        if self.homepage.len() > 2048 {
            return Err("homepage is too long".into());
        }
        if !self.homepage.is_empty() && !is_allowed_page_url(&self.homepage) {
            return Err("homepage must be an http(s) or velocity:// URL".into());
        }
        if !self.custom_search_url.is_empty() {
            if self.custom_search_url.len() > 2048
                || self.custom_search_url.chars().any(char::is_control)
            {
                return Err("search URL must be an http(s) URL".into());
            }
            if !self.custom_search_url.contains("%s") {
                return Err("search URL must contain %s where the query goes".into());
            }
            let probe = self.custom_search_url.replace("%s", "q");
            if !is_http_url(&probe) {
                return Err("search URL must be an http(s) URL".into());
            }
        }
        if self.search_engine == "custom" && self.custom_search_url.is_empty() {
            return Err("a custom search URL is required".into());
        }
        if !self.translate_target.is_empty()
            && crate::translate::primary_language(&self.translate_target).as_deref()
                != Some(self.translate_target.as_str())
        {
            return Err("translate_target must be a language code".into());
        }
        if self.translate_never.len() > 100
            || self.translate_never.iter().any(|lang| {
                crate::translate::primary_language(lang).as_deref() != Some(lang.as_str())
            })
        {
            return Err("translate_never must list language codes".into());
        }
        if self.password_never_save.len() > 1000
            || self.password_never_save.iter().any(|site| {
                crate::passwords::normalize_site(site).ok().as_deref() != Some(site.as_str())
            })
        {
            return Err("password_never_save must list web sites".into());
        }
        if !self.proxy_pac_url.is_empty() && !is_http_url(&self.proxy_pac_url) {
            return Err("PAC URL must be an http(s) URL".into());
        }
        if self.proxy_mode == ProxyMode::Pac && self.proxy_pac_url.is_empty() {
            return Err("a PAC URL is required for PAC mode".into());
        }
        if !self.proxy_check_url.starts_with("https://") || !is_http_url(&self.proxy_check_url) {
            return Err("the IP check endpoint must be an https:// URL".into());
        }
        let rotation = &self.proxy_rotation;
        if rotation.interval_secs != 0 && rotation.interval_secs < 10 {
            return Err("rotation interval must be at least 10 seconds".into());
        }
        if rotation.schedule.len() > 48 {
            return Err("too many schedule entries".into());
        }
        for entry in &rotation.schedule {
            if crate::proxy::config::parse_schedule_time(entry).is_none() {
                return Err(format!("'{entry}' is not a valid HH:MM time"));
            }
        }
        let failover = &self.proxy_failover;
        if failover.failure_threshold == 0 || failover.failure_threshold > 20 {
            return Err("failover threshold must be between 1 and 20".into());
        }
        if failover.retest_secs < 10 {
            return Err("failover re-test interval must be at least 10 seconds".into());
        }
        if self.download_dir.len() > 1024 {
            return Err("download folder path is too long".into());
        }
        if !self.download_dir.is_empty() && !is_download_folder(&self.download_dir) {
            return Err("the download folder must be a full path".into());
        }
        Ok(())
    }

    /// Country selection only permits failover inside that subscription.
    /// Preserve the user's general preference for other modes.
    pub fn effective_kill_switch(&self) -> bool {
        self.proxy_kill_switch
            || (self.proxy_mode == ProxyMode::Fixed && self.proxy_auto_country.is_some())
    }

    /// True when the proxy configuration promises that traffic never leaves
    /// directly: the kill switch is on and the route is one Velocity itself
    /// enforces (a fixed proxy or rotation, through the gateway).
    ///
    /// Not with a PAC script or the system proxy settings: there the engine
    /// decides, and it connects directly whenever the script says so or
    /// cannot be fetched. The kill switch does not apply in those modes, and
    /// nothing may present them as protected.
    pub fn proxy_is_mandatory(&self) -> bool {
        self.effective_kill_switch()
            && matches!(self.proxy_mode, ProxyMode::Fixed | ProxyMode::Rotation)
    }
}

/// May downloads be saved into `path`? It must be a full path: a relative one
/// would be taken from the folder the browser was started in (for the Start
/// menu shortcut, the program's own folder) and could change from one start
/// to the next. On Windows it must also be on a drive of this computer
/// ([`is_drive_path`]).
pub fn is_download_folder(path: &str) -> bool {
    if path.chars().any(char::is_control) {
        return false;
    }
    if cfg!(windows) {
        is_drive_path(path)
    } else {
        std::path::Path::new(path).is_absolute()
    }
}

/// Is `path` a full path on a drive, as Windows writes one: a drive letter,
/// a colon and a separator (`D:\Загрузки`)? Not a network folder
/// (`\\server\share`, `//server/share`): saving there makes Windows connect
/// to that computer by itself - past any proxy, and offering it the user's
/// credentials - as opening a file there would (see
/// `navigation::is_local_file_url`). Nor the forms the system keeps for
/// itself (`\\?\`, `\\.\`), nor one relative to a drive's current folder
/// (`D:Загрузки`).
pub fn is_drive_path(path: &str) -> bool {
    matches!(path.as_bytes(), [letter, b':', b'\\' | b'/', ..] if letter.is_ascii_alphabetic())
}

fn is_http_url(value: &str) -> bool {
    value.len() <= 2048
        && !value.chars().any(char::is_control)
        && url::Url::parse(value)
            .map(|u| matches!(u.scheme(), "http" | "https") && u.host_str().is_some())
            .unwrap_or(false)
}

fn is_allowed_page_url(value: &str) -> bool {
    if let Some(rest) = value.strip_prefix("velocity://") {
        return !rest.is_empty()
            && rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '/');
    }
    is_http_url(value)
}

#[cfg(test)]
mod tests {

    #[test]
    fn a_browser_that_does_not_connect_at_start_starts_direct() {
        let mut settings = Settings {
            proxy_mode: ProxyMode::Fixed,
            proxy_active_id: Some(7),
            ..Settings::default()
        };
        // On by default: what was chosen is used at once.
        assert!(settings.proxy_connect_on_start);
        assert!(!settings.start_disconnected_if_asked());
        assert_eq!(settings.proxy_mode, ProxyMode::Fixed);
        settings.proxy_connect_on_start = false;
        assert!(settings.start_disconnected_if_asked());
        assert_eq!(settings.proxy_mode, ProxyMode::Direct);
        // The proxy stays chosen, a click away.
        assert_eq!(settings.proxy_active_id, Some(7));
        // Nothing to change for the modes the engine handles itself.
        settings.proxy_mode = ProxyMode::System;
        assert!(!settings.start_disconnected_if_asked());
        assert_eq!(settings.proxy_mode, ProxyMode::System);
        // A setting written before this existed reads as on.
        let old: Settings = serde_json::from_value(serde_json::json!({})).unwrap();
        assert!(old.proxy_connect_on_start);
    }
    use super::*;
    use crate::storage::{open_memory_connection, PROFILE_SCHEMA};
    use serde_json::json;

    fn conn() -> Connection {
        open_memory_connection(&PROFILE_SCHEMA).unwrap()
    }

    #[test]
    fn resetting_preferences_preserves_notes_and_proxy_choices() {
        let settings = Settings {
            newtab_note: "meeting".into(),
            proxy_connect_on_start: false,
            theme: Theme::Light,
            ..Settings::default()
        };
        let reset = settings.reset_values();
        assert_eq!(reset.len(), 1);
        assert_eq!(reset.get("theme"), Some(&json!("system")));
        assert!(Settings::default().reset_values().is_empty());
    }

    #[test]
    fn note_edits_from_two_windows_cannot_overwrite_newer_text() {
        let mut db = conn();
        assert_eq!(Settings::save_note(&mut db, "", "хлеб").unwrap(), None);
        let before = db.total_changes();
        assert_eq!(Settings::save_note(&mut db, "", "хлеб").unwrap(), None);
        assert_eq!(
            Settings::save_note(&mut db, "", "draft").unwrap(),
            Some("хлеб".into())
        );
        assert_eq!(db.total_changes(), before);
        db.execute_batch(
            "CREATE TEMP TRIGGER fail_note BEFORE UPDATE ON settings
             BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        assert!(Settings::save_note(&mut db, "хлеб", "draft").is_err());
        assert_eq!(Settings::load(&db).unwrap().newtab_note, "хлеб");
        db.execute_batch("DROP TRIGGER fail_note").unwrap();
        assert_eq!(Settings::save_note(&mut db, "хлеб", "draft").unwrap(), None);
        assert_eq!(Settings::load(&db).unwrap().newtab_note, "draft");
        assert!(
            Settings::save_note(&mut db, "draft", &"a".repeat(NEWTAB_NOTE_MAX_CHARS + 1)).is_err()
        );
    }

    #[test]
    fn closing_exits_and_startup_restores_unless_explicitly_configured() {
        let db = conn();
        let initial = Settings::load(&db).unwrap();
        assert!(!initial.minimize_to_tray);
        assert_eq!(initial.startup_mode, StartupMode::RestoreSession);
        assert_eq!(StartupMode::default(), initial.startup_mode);
        let fresh = initial.with("startup_mode", json!("new_tab")).unwrap();
        fresh.save_key(&db, "startup_mode").unwrap();
        let loaded = Settings::load(&db).unwrap();
        assert!(!loaded.minimize_to_tray);
        assert_eq!(loaded.startup_mode, StartupMode::NewTab);
        let custom = fresh
            .with("minimize_to_tray", json!(true))
            .unwrap()
            .with("startup_mode", json!("homepage"))
            .unwrap();
        custom.save_all(&db).unwrap();
        assert_eq!(Settings::load(&db).unwrap(), custom);
    }

    #[test]
    fn defaults_are_valid() {
        let settings = Settings::default();
        settings.validate().unwrap();
        assert_eq!(settings.theme, Theme::System);
        assert_eq!(settings.proxy_mode, ProxyMode::Direct);
        assert!(!settings.proxy_is_mandatory());
    }

    #[test]
    fn load_from_empty_database_gives_defaults() {
        assert_eq!(Settings::load(&conn()).unwrap(), Settings::default());
    }

    #[test]
    fn website_scheme_is_independent_and_old_profiles_use_native_media() {
        let conn = conn();
        let old = Settings::default().with("theme", json!("dark")).unwrap();
        old.save_key(&conn, "theme").unwrap();
        let loaded = Settings::load(&conn).unwrap();
        assert_eq!(loaded.theme, Theme::Dark);
        assert_eq!(loaded.website_theme, WebsiteTheme::Native);
        for dark in [true, false] {
            assert_eq!(loaded.website_theme.override_dark(dark), None);
            assert_eq!(WebsiteTheme::Browser.override_dark(dark), Some(dark));
            assert_eq!(WebsiteTheme::Light.override_dark(dark), Some(false));
            assert_eq!(WebsiteTheme::Dark.override_dark(dark), Some(true));
        }
        assert!(loaded.with("website_theme", json!("bad")).is_err());
        let next = loaded.with("website_theme", json!("light")).unwrap();
        next.save_key(&conn, "website_theme").unwrap();
        let restored = Settings::load(&conn).unwrap();
        assert_eq!(restored.website_theme, WebsiteTheme::Light);
        assert_eq!(restored.theme, Theme::Dark);
    }

    #[test]
    fn missing_site_icons_are_local_by_default_and_in_private_windows() {
        let conn = conn();
        let settings = Settings::load(&conn).unwrap();
        assert!(!settings.may_prefetch_site_icons(false));
        assert!(!settings.may_prefetch_site_icons(true));
        let enabled = settings.with("prefetch_site_icons", json!(true)).unwrap();
        enabled.save_key(&conn, "prefetch_site_icons").unwrap();
        let reloaded = Settings::load(&conn).unwrap();
        assert!(reloaded.may_prefetch_site_icons(false));
        assert!(!reloaded.may_prefetch_site_icons(true));
    }

    #[test]
    fn save_and_reload_single_key() {
        let conn = conn();
        let settings = Settings::default()
            .with("show_bookmarks_bar", json!(false))
            .unwrap()
            .with("theme", json!("light"))
            .unwrap();
        settings.save_key(&conn, "show_bookmarks_bar").unwrap();
        settings.save_key(&conn, "theme").unwrap();
        let loaded = Settings::load(&conn).unwrap();
        assert!(Settings::default().show_bookmarks_bar);
        assert!(!loaded.show_bookmarks_bar);
        assert_eq!(loaded.theme, Theme::Light);
    }

    #[test]
    fn save_all_roundtrip() {
        let conn = conn();
        let mut settings = Settings::default();
        settings.proxy_rotation.interval_secs = 120;
        settings.proxy_rotation.schedule = vec!["08:30".into()];
        settings.clear_on_exit.cookies = true;
        settings.save_all(&conn).unwrap();
        assert_eq!(Settings::load(&conn).unwrap(), settings);
    }

    #[test]
    fn pac_mode_survives_a_reload_regardless_of_row_order() {
        let conn = conn();
        let settings = Settings {
            proxy_mode: ProxyMode::Pac,
            proxy_pac_url: "https://example.com/proxy.pac".into(),
            ..Settings::default()
        };
        settings.save_all(&conn).unwrap();
        // save_all writes "proxy_mode" and "proxy_pac_url" as separate
        // rows; load() must not care that SQLite's WITHOUT ROWID table
        // returns them in key order, with "proxy_mode" first - the
        // coupling runs the other way (mode needs the URL already set).
        assert_eq!(Settings::load(&conn).unwrap(), settings);
    }

    #[test]
    fn a_single_bad_row_still_falls_back_to_default_without_the_rest() {
        let conn = conn();
        let settings = Settings {
            theme: Theme::Light,
            ..Settings::default()
        };
        settings.save_all(&conn).unwrap();
        conn.execute(
            "UPDATE settings SET value = ? WHERE key = 'show_bookmarks_bar'",
            rusqlite::params![json!("not a bool").to_string()],
        )
        .unwrap();
        let loaded = Settings::load(&conn).unwrap();
        assert_eq!(loaded.theme, Theme::Light);
        assert_eq!(
            loaded.show_bookmarks_bar,
            Settings::default().show_bookmarks_bar
        );
    }

    #[test]
    fn rejects_unknown_key_and_wrong_type() {
        let settings = Settings::default();
        assert!(matches!(
            settings.with("nope", json!(1)),
            Err(SettingsError::UnknownKey(_))
        ));
        assert!(matches!(
            settings.with("show_bookmarks_bar", json!("yes")),
            Err(SettingsError::InvalidValue { .. })
        ));
        assert!(matches!(
            settings.with("theme", json!("neon")),
            Err(SettingsError::InvalidValue { .. })
        ));
    }

    #[test]
    fn semantic_validation() {
        let s = Settings::default();
        assert!(s.with("homepage", json!("javascript:alert(1)")).is_err());
        assert!(s.with("homepage", json!("https://example.com/")).is_ok());
        assert!(s.with("homepage", json!("velocity://newtab")).is_ok());
        assert!(s
            .with("custom_search_url", json!("https://x.test/?q="))
            .is_err());
        assert!(s
            .with("custom_search_url", json!("https://x.test/?q=%s"))
            .is_ok());
        assert!(s.with("search_engine", json!("custom")).is_err());
        assert!(s.with("proxy_mode", json!("pac")).is_err());
        assert!(s
            .with("proxy_check_url", json!("http://insecure.test/"))
            .is_err());
        assert!(s.with("accent", json!("arctic")).is_ok());
        assert!(s.with("accent", json!("#ff0000")).is_err());
        let rot = json!({"interval_secs": 5});
        assert!(s.with("proxy_rotation", rot).is_err());
        let rot = json!({"schedule": ["25:00"]});
        assert!(s.with("proxy_rotation", rot).is_err());
    }

    /// The settings page writes "ya.ru" as "https://ya.ru", as the address
    /// bar reads it; what reaches the host must still carry its scheme.
    #[test]
    fn homepage_needs_a_scheme_the_page_adds() {
        let s = Settings::default();
        assert!(s.with("homepage", json!("https://ya.ru")).is_ok());
        assert!(s
            .with("homepage", json!("http://localhost:3000/app"))
            .is_ok());
        assert!(s.with("homepage", json!("ya.ru")).is_err());
        assert!(s.with("homepage", json!("ftp://ya.ru")).is_err());
        assert!(s.with("homepage", json!("")).is_ok());
    }

    #[test]
    fn download_folder_is_a_full_path_or_the_default() {
        let s = Settings::default();
        assert!(s.with("download_dir", json!("")).is_ok());
        for relative in ["Загрузки", "downloads/today", "./x", "..\\x"] {
            assert!(
                matches!(
                    s.with("download_dir", json!(relative)),
                    Err(SettingsError::InvalidValue { .. })
                ),
                "{relative}"
            );
        }
        #[cfg(windows)]
        {
            assert!(s.with("download_dir", json!("D:\\Загрузки")).is_ok());
            assert!(s.with("download_dir", json!("c:/Users/me/x")).is_ok());
            // A network folder, the system's own forms: not a drive here.
            for elsewhere in [
                "\\\\server\\share\\x",
                "//server/share/x",
                "\\\\?\\C:\\Downloads",
                "\\\\?\\UNC\\server\\share",
                "\\\\.\\pipe\\x",
            ] {
                assert!(
                    s.with("download_dir", json!(elsewhere)).is_err(),
                    "{elsewhere}"
                );
            }
            // On the current drive, but from its root only: still relative.
            assert!(s.with("download_dir", json!("\\Downloads")).is_err());
            assert!(s.with("download_dir", json!("D:Downloads")).is_err());
        }
        #[cfg(not(windows))]
        assert!(s.with("download_dir", json!("/home/me/Загрузки")).is_ok());
    }

    /// What Windows reads as a folder on a drive of this computer, checked
    /// wherever the tests run.
    #[test]
    fn a_download_folder_on_windows_is_on_a_drive() {
        for drive in ["D:\\Загрузки", "C:\\", "c:/Users/me", "Z:\\shared"] {
            assert!(is_drive_path(drive), "{drive}");
        }
        for other in [
            "",
            "Загрузки",
            "D:",
            "D:Загрузки",
            "\\Downloads",
            "\\\\server\\share\\Downloads",
            "//server/share/Downloads",
            "\\\\?\\C:\\Downloads",
            "\\\\?\\UNC\\server\\share",
            "\\\\.\\C:\\Downloads",
            "1:\\x",
            "Ж:\\x",
            "/home/me",
        ] {
            assert!(!is_drive_path(other), "{other}");
        }
    }

    /// A network folder saved by a version that took any text is not used:
    /// the downloads go to the default folder again. (Elsewhere than on
    /// Windows the same text is a relative path, refused all the same.)
    #[test]
    fn a_stored_network_download_folder_falls_back_to_the_default() {
        let conn = conn();
        conn.execute_batch(
            r#"INSERT INTO settings (key, value) VALUES ('download_dir', '"\\\\server\\share\\x"');"#,
        )
        .unwrap();
        assert_eq!(Settings::load(&conn).unwrap().download_dir, "");
    }

    #[test]
    fn a_stored_relative_download_folder_falls_back_to_the_default() {
        let conn = conn();
        conn.execute_batch(
            r#"INSERT INTO settings (key, value) VALUES ('download_dir', '"Загрузки"');"#,
        )
        .unwrap();
        assert_eq!(Settings::load(&conn).unwrap().download_dir, "");
    }

    #[test]
    fn invalid_stored_values_fall_back_to_default() {
        let conn = conn();
        conn.execute_batch(
            r#"INSERT INTO settings (key, value) VALUES
               ('theme', '"neon"'),
               ('tab_sleep_minutes', '"many"'),
               ('homepage', '"javascript:alert(1)"'),
               ('show_home_button', 'true'),
               ('some_other_module_key', '123'),
               ('accent', 'not json');"#,
        )
        .unwrap();
        let loaded = Settings::load(&conn).unwrap();
        let defaults = Settings::default();
        assert_eq!(loaded.theme, defaults.theme);
        assert_eq!(loaded.tab_sleep_minutes, defaults.tab_sleep_minutes);
        assert_eq!(loaded.homepage, defaults.homepage);
        assert_eq!(loaded.accent, defaults.accent);
        assert!(loaded.show_home_button);
    }

    #[test]
    fn kill_switch_semantics() {
        let direct = Settings {
            proxy_kill_switch: true,
            ..Settings::default()
        };
        assert!(
            !direct.proxy_is_mandatory(),
            "direct mode is never 'mandatory proxy'"
        );
        let fixed = Settings {
            proxy_mode: ProxyMode::Fixed,
            ..direct.clone()
        };
        assert!(fixed.proxy_is_mandatory());
        let rotation = Settings {
            proxy_mode: ProxyMode::Rotation,
            ..direct.clone()
        };
        assert!(rotation.proxy_is_mandatory());
        // The engine follows a PAC script or the system settings by itself
        // and falls back to a direct connection on its own terms: the kill
        // switch cannot hold there, so it is not claimed to.
        for mode in [ProxyMode::Pac, ProxyMode::System] {
            let native = Settings {
                proxy_mode: mode,
                proxy_pac_url: "https://example.com/proxy.pac".into(),
                ..direct.clone()
            };
            assert!(!native.proxy_is_mandatory(), "{mode:?}");
        }
    }

    #[test]
    fn restart_keys_exist() {
        let keys = Settings::keys();
        for key in RESTART_KEYS {
            assert!(keys.iter().any(|k| k == key), "{key} is not a setting");
        }
    }

    #[test]
    fn save_all_is_atomic_on_failure() {
        let conn = conn();
        conn.execute_batch(
            "CREATE TEMP TRIGGER fail_theme_save BEFORE INSERT ON settings
             WHEN NEW.key = 'theme' BEGIN SELECT RAISE(ABORT, 'simulated failure'); END;",
        )
        .unwrap();
        let err = Settings::default().save_all(&conn);
        assert!(err.is_err());
        let rows: i64 = conn
            .query_row("SELECT COUNT(*) FROM settings", [], |r| r.get(0))
            .unwrap();
        assert_eq!(rows, 0);
    }

    #[test]
    fn validates_widget_duplicates_url_lengths_and_partial_recovery() {
        let s = Settings::default();
        assert!(s
            .with("newtab_widgets", json!(["weather", "weather"]))
            .is_err());
        assert!(s.with("newtab_widgets", json!(["unknown"])).is_err());
        assert!(s.with("newtab_widgets", json!(["weather", "note"])).is_ok());

        let long_url = format!("https://example.org/{}?q=%s", "a".repeat(2050));
        assert!(s.with("custom_search_url", json!(long_url)).is_err());

        let too_many_langs: Vec<String> = (0..101).map(|_| "en".to_string()).collect();
        assert!(s.with("translate_never", json!(too_many_langs)).is_err());

        // Valid coupled proxy settings must survive alongside an unrelated bad key.
        let conn = conn();
        let saved = Settings {
            proxy_mode: ProxyMode::Pac,
            proxy_pac_url: "https://example.org/proxy.pac".into(),
            ..Settings::default()
        };
        saved.save_all(&conn).unwrap();
        conn.execute(
            "UPDATE settings SET value = '\"neon\"' WHERE key = 'theme'",
            [],
        )
        .unwrap();
        let loaded = Settings::load(&conn).unwrap();
        assert_eq!(loaded.theme, Theme::System);
        assert_eq!(loaded.proxy_mode, ProxyMode::Pac);
        assert_eq!(loaded.proxy_pac_url, "https://example.org/proxy.pac");
    }

    #[test]
    fn http_url_rejects_control_characters_and_oversized_values() {
        let s = Settings::default();
        for bad in [
            "https://example.org/\npath",
            "https://example.org/\r\nHost: evil",
            "https://example.org/\tpath",
            "https://example.org/\0",
        ] {
            assert!(s.with("homepage", json!(bad)).is_err(), "{bad:?}");
            assert!(s.with("proxy_pac_url", json!(bad)).is_err(), "{bad:?}");
            assert!(s.with("proxy_check_url", json!(bad)).is_err(), "{bad:?}");
        }
        let keys = Settings::keys();
        let unique: std::collections::HashSet<&String> = keys.iter().collect();
        assert_eq!(keys.len(), unique.len());
    }

    #[test]
    fn custom_search_url_rejects_oversized_and_control_char_values_before_substitution() {
        let s = Settings::default();
        // 2049 bytes with %s would shrink to 2048 after replacing "%s" with "q".
        let boundary = format!("https://example.org/{}?q=%s", "a".repeat(2024));
        assert_eq!(boundary.len(), 2049);
        assert!(s.with("custom_search_url", json!(boundary)).is_err());

        let exact = format!("https://example.org/{}?q=%s", "a".repeat(2023));
        assert_eq!(exact.len(), 2048);
        assert!(s.with("custom_search_url", json!(exact)).is_ok());

        for bad in [
            "https://example.org/?q=%s\n",
            "https://example.org/?q=%s\t",
            "https://example.org/search",
            "velocity://settings?q=%s",
        ] {
            assert!(s.with("custom_search_url", json!(bad)).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn load_tier3_recovers_valid_settings_around_cross_field_conflict() {
        let conn = conn();
        let saved = Settings {
            theme: Theme::Dark,
            proxy_mode: ProxyMode::Pac,
            proxy_pac_url: String::new(),
            newtab_weather_city: "Kyiv".into(),
            ..Settings::default()
        };
        saved.save_all(&conn).unwrap();
        let loaded = Settings::load(&conn).unwrap();
        assert_eq!(loaded.theme, Theme::Dark);
        assert_eq!(loaded.newtab_weather_city, "Kyiv");
        // Semantically invalid PAC mode without URL falls back to default.
        assert_eq!(loaded.proxy_mode, ProxyMode::Direct);
    }

    #[test]
    fn save_note_detects_conflicts_and_validates_bounds() {
        let mut conn = conn();
        assert_eq!(Settings::save_note(&mut conn, "", "first").unwrap(), None);
        // Stale base returns the current note without overwriting.
        assert_eq!(
            Settings::save_note(&mut conn, "wrong", "second").unwrap(),
            Some("first".to_string())
        );
        // Exact boundary succeeds; one char over fails.
        let max_note = "я".repeat(NEWTAB_NOTE_MAX_CHARS);
        assert_eq!(
            Settings::save_note(&mut conn, "first", &max_note).unwrap(),
            None
        );
        let too_long = format!("{max_note}!");
        assert!(Settings::save_note(&mut conn, &max_note, &too_long).is_err());
        assert_eq!(Settings::load(&conn).unwrap().newtab_note, max_note);
    }

    #[test]
    fn allowed_page_url_and_drive_path_boundaries() {
        assert!(is_allowed_page_url("velocity://newtab"));
        assert!(is_allowed_page_url("velocity://settings/privacy"));
        assert!(!is_allowed_page_url("velocity://"));
        assert!(!is_allowed_page_url("velocity://bad?x=1"));
        assert!(!is_allowed_page_url("file:///C:/Windows/win.ini"));
        assert!(is_allowed_page_url("https://example.org/"));

        assert!(is_drive_path(r"C:\Downloads"));
        assert!(is_drive_path("D:/Downloads"));
        assert!(!is_drive_path(r"\\server\share"));
        assert!(!is_drive_path(r"//server/share"));
        assert!(!is_drive_path(r"\\?\C:\Downloads"));
        assert!(!is_drive_path(r"C:relative"));
        for bad in [
            "C:\\Downloads\0",
            "C:\\Downloads\r\n",
            "C:\\Downloads\t",
            "/tmp/dl\0",
            "/tmp/dl\n",
        ] {
            assert!(!is_download_folder(bad), "{bad:?}");
        }
    }

    #[test]
    fn effective_kill_switch_enables_for_auto_country_fixed_proxy_only() {
        let base = Settings {
            proxy_kill_switch: false,
            proxy_mode: ProxyMode::Fixed,
            proxy_auto_country: Some((1, "DE".to_string(), 0)),
            ..Settings::default()
        };
        assert!(base.effective_kill_switch());
        assert!(base.proxy_is_mandatory());

        let direct = Settings {
            proxy_mode: ProxyMode::Direct,
            ..base
        };
        assert!(!direct.effective_kill_switch());
        assert!(!direct.proxy_is_mandatory());
    }

    #[test]
    fn save_key_and_save_all_skip_unchanged_rows() {
        let db = conn();
        let initial = Settings::default();
        initial.save_all(&db).unwrap();
        let after_first = db.total_changes();
        assert!(after_first > 0);

        // Repeating save_all() with identical settings must not write any row.
        initial.save_all(&db).unwrap();
        assert_eq!(db.total_changes(), after_first);

        // Repeating save_key() with an unchanged value must not write.
        initial.save_key(&db, "theme").unwrap();
        assert_eq!(db.total_changes(), after_first);

        // Changing a single key writes exactly that one row even via save_all().
        let updated = initial.with("theme", json!("dark")).unwrap();
        updated.save_all(&db).unwrap();
        assert_eq!(db.total_changes(), after_first + 1);
    }

    #[test]
    fn section_keys_never_include_proxy_or_newtab_note() {
        for section in [
            "general",
            "appearance",
            "tabs",
            "downloads",
            "privacy",
            "advanced",
        ] {
            let keys = Settings::section_keys(section).expect(section);
            assert!(!keys.is_empty(), "{section} must have keys");
            for key in keys {
                assert!(
                    !key.starts_with("proxy_") && *key != "newtab_note",
                    "forbidden key {key} in section {section}"
                );
            }
        }
        assert!(Settings::section_keys("nonexistent").is_none());

        let changed = Settings::default()
            .with("theme", json!("dark"))
            .unwrap()
            .with("proxy_kill_switch", json!(true))
            .unwrap()
            .with("newtab_note", json!("keep me"))
            .unwrap();
        let reset = changed.section_reset_values("appearance").unwrap();
        assert_eq!(reset.get("theme"), Some(&json!("system")));
        assert!(!reset.contains_key("proxy_kill_switch"));
        assert!(!reset.contains_key("newtab_note"));
    }
}
