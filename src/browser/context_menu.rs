//! The browser's own entries in a page's context menu.
//!
//! The web engine shows its menu (copy, save, print, inspect...). What it
//! cannot know about is added here: tabs, private windows, proxies and the
//! configured search engine. Which entries are offered is decided in this
//! module so that it can be tested without an engine; the engine integration
//! only turns the result into menu items.
//!
//! Everything in [`ContextTarget`] comes from the page that was clicked and
//! is untrusted: addresses are offered only if they are plain web addresses
//! of a sane length, and text is cut before it is shown or searched for.

/// What the user chose.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ContextAction {
    /// Open the address in a new tab next to the current one.
    OpenInNewTab(String),
    /// Open the address in the current tab.
    OpenLink(String),
    /// Preview the address over the current tab (Link Peek).
    Peek(String),
    /// Open the address in a new normal window.
    OpenInNewWindow(String),
    /// Open the address in a new private window.
    OpenInPrivateWindow(String),
    /// Open the address in a new tab bound to this proxy.
    OpenThroughProxy {
        url: String,
        proxy: i64,
    },
    /// The host resolves these against the original menu, never a URL from IPC.
    SaveImage,
    CopyImage,
    /// Copy plain text (such as a link's visible label) via the popup UI.
    CopyText(String),
    /// Derived in Rust and kept out of the popup payload.
    CopyUrl(String),
    FindSelection(String),
    /// Search the web for this text with the configured engine.
    Search(String),
    /// Translate the selected text after an explicit menu action.
    TranslateSelection(String),
    /// A screenshot of the page as it is shown (Ctrl+Shift+S).
    CapturePage,
    /// The page's article in the reader view (F9).
    ReaderView,
    /// The page as a PDF document in the downloads folder.
    SavePdf,
}

/// What was right-clicked, as the engine reports it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ContextTarget {
    /// Set only for a selection in the top-level web document.
    pub document_url: Option<String>,
    pub link_url: Option<String>,
    /// Visible label of the clicked link, when present.
    pub link_text: Option<String>,
    /// Address of the image (or other media) under the pointer.
    pub source_url: Option<String>,
    pub is_image: bool,
    pub image_actions: ImageActions,
    pub selection: Option<String>,
    pub editable: bool,
}

/// Capabilities of the exact frame that received the right click.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ImageActions {
    pub save: bool,
    pub copy: bool,
}

// Private bridge between the browser and the originating view. These are
// never accepted as raw engine ids from the overlay.
#[cfg(shell)]
pub(crate) const SAVE_IMAGE: i32 = -101;
#[cfg(shell)]
pub(crate) const COPY_IMAGE: i32 = -102;

pub(crate) fn valid_image_source(source: &str) -> bool {
    if source.is_empty() || source.len() > 16 * 1024 * 1024 || source.chars().any(char::is_control)
    {
        return false;
    }
    if let Some(data) = source
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("data:"))
        .map(|_| &source[5..])
    {
        let Some((header, body)) = data.split_once(',') else {
            return false;
        };
        let mime = header.split(';').next().unwrap_or_default();
        return mime
            .get(..6)
            .is_some_and(|s| s.eq_ignore_ascii_case("image/"))
            && mime.len() > 6
            && mime[6..]
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'.' | b'-'))
            && !body.trim().is_empty();
    }
    if source.len() > MAX_URL_LEN || source.contains([' ', '\\']) {
        return false;
    }
    let web = |url: &str| {
        (url.get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("https://"))
            || url
                .get(..7)
                .is_some_and(|p| p.eq_ignore_ascii_case("http://")))
            && crate::navigation::parse_web_url(url)
                .is_some_and(|url| url.username().is_empty() && url.password().is_none())
    };
    if let Some(inner) = source
        .get(..5)
        .filter(|prefix| prefix.eq_ignore_ascii_case("blob:"))
        .map(|_| &source[5..])
    {
        // Opaque origins use blob:null/<id>. Only the source frame can
        // resolve these, never reinterpret the inner string as a download.
        if let Some(id) = inner.strip_prefix("null/") {
            return !id.is_empty() && !id.contains(['/', '?', '#']);
        }
        return web(inner) && url::Url::parse(inner).is_ok_and(|url| url.path().len() > 1);
    }
    web(source)
}

/// What the menu depends on besides the target.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MenuConfig {
    /// Name of the configured search engine.
    pub search_engine: String,
    /// Proxies a link can be opened through: (id, name).
    pub proxies: Vec<(i64, String)>,
    /// Whether "open link in private window" is offered. Not from a tab
    /// that is bound to a proxy: a private window takes the profile's
    /// default route, so the link would leave the proxy the tab is tied to
    /// - quietly, by a click on something that sounds *more* private.
    pub private_window: bool,
    /// Whether "open link in new window" is offered. Not from a tab bound
    /// to a proxy either, for the same reason: a new window starts on the
    /// default route. (From a private window it opens a private one.)
    pub new_window: bool,
    /// Whether the page is a web page (not one of the browser's own):
    /// only then is its screenshot offered.
    pub web_page: bool,
    /// Whether a link may be previewed over the tab (Link Peek is on).
    pub peek: bool,
}

/// One entry to add to the menu. An entry with children is a submenu.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MenuEntry {
    /// An `ui/i18n/*.js` key, resolved where the menu is shown - this
    /// module has no document language of its own to translate into (see
    /// `LabelParams`).
    pub label: String,
    /// `{name}` placeholders `label`'s translation still needs filled in.
    pub label_params: Option<LabelParams>,
    pub action: Option<ContextAction>,
    pub children: Vec<MenuEntry>,
}

/// `{engine}`/`{text}` for the one translated label that needs them (see
/// ui/js/lib/i18n.js's own `t(key, params)`, which this feeds).
#[derive(Clone, Debug, Default, PartialEq, Eq, serde::Serialize)]
pub struct LabelParams {
    pub engine: String,
    pub text: String,
}

/// Longest address a menu entry will act on.
pub const MAX_URL_LEN: usize = 8192;
fn shareable(url: &str) -> bool {
    url.len() <= MAX_URL_LEN
        && !url.chars().any(char::is_control)
        && crate::navigation::parse_web_url(url)
            .is_some_and(|parsed| parsed.username().is_empty() && parsed.password().is_none())
}

// Keep query ordering, repeated keys, percent escapes and the fragment byte
// for byte. Never rewrite a signed request or the actual navigation target.
fn clean_link(url: &str) -> Option<String> {
    let (base, fragment) = url.split_at(url.find('#').unwrap_or(url.len()));
    let (path, query) = base.split_once('?')?;
    if !shareable(url) {
        return None;
    }
    let mut kept = Vec::new();
    let mut removed = false;
    for pair in query.split('&') {
        let key = pair.split('=').next()?.to_ascii_lowercase();
        match key.as_str() {
            "signature" | "sig" | "x-amz-signature" | "x-goog-signature" | "oauth_signature" => {
                return None
            }
            "utm_source"
            | "utm_medium"
            | "utm_campaign"
            | "utm_id"
            | "utm_term"
            | "utm_content"
            | "utm_source_platform"
            | "utm_creative_format"
            | "utm_marketing_tactic"
            | "gclid"
            | "dclid"
            | "fbclid"
            | "msclkid"
            | "yclid"
            | "mc_cid"
            | "mc_eid" => removed = true,
            _ => kept.push(pair),
        }
    }
    removed.then(|| {
        let separator = if kept.is_empty() { "" } else { "?" };
        format!("{path}{separator}{}{fragment}", kept.join("&"))
    })
}

/// A short Markdown label and a single canonical destination. Only the
/// selected tab's address is sent, never a list of background URLs.
#[cfg(any(shell, test))]
pub(crate) fn tab_share_data(url: &str, title: &str) -> Option<serde_json::Value> {
    if !shareable(url) || url.contains(['<', '>', '\\']) || url.contains(char::is_whitespace) {
        return None;
    }
    let (title, truncated) = single_line_capped(title, 256);
    let mut label = String::new();
    for ch in title.chars() {
        if ch.is_control() || matches!(ch, '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}') {
            continue;
        }
        if ch.is_ascii_punctuation() {
            label.push('\\');
        }
        label.push(ch);
    }
    if truncated {
        label.push('…');
    }
    let mut data = serde_json::json!({ "url": url, "label": label });
    if let Some(clean) = clean_link(url) {
        data["clean"] = clean.into();
    }
    Some(data)
}

/// Only the host's current URL is authoritative. Slice the parsed path
/// without decoding escaped slashes or rebuilding an origin from display text.
#[cfg(any(shell, test))]
pub(crate) fn address_actions(raw: &str) -> Option<serde_json::Value> {
    if !shareable(raw) {
        return None;
    }
    let url = crate::navigation::parse_web_url(raw)?;
    let origin = &url[..url::Position::BeforePath];
    let path = url.path();
    let mut actions = serde_json::json!({ "host": url.host_str()? });
    if path != "/" || url.query().is_some() || url.fragment().is_some() {
        let home = format!("{origin}/");
        if home.len() <= MAX_URL_LEN {
            actions["home"] = home.into();
        }
    }
    let stripped = path.trim_end_matches('/');
    if let Some((parent, _)) = stripped.rsplit_once('/') {
        let parent = parent.trim_end_matches('/');
        if !parent.is_empty() {
            let up = format!("{origin}{parent}/");
            if up.len() <= MAX_URL_LEN {
                actions["parent"] = up.into();
            }
        }
    }
    if let Some(clean) = clean_link(raw) {
        actions["clean"] = clean.into();
    }
    Some(actions)
}

fn highlight_url(page: &str, text: &str) -> Option<String> {
    if !shareable(page) || text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    let (base, hash) = page.split_once('#').unwrap_or((page, ""));
    let anchor = hash.split(":~:").next()?;
    // Text-fragment delimiters (including hyphens) must be escaped.
    let mut url = format!("{base}#{anchor}:~:text=");
    const HEX: &[u8] = b"0123456789ABCDEF";
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b'~') {
            url.push(char::from(byte));
        } else {
            url.push('%');
            url.push(char::from(HEX[usize::from(byte >> 4)]));
            url.push(char::from(HEX[usize::from(byte & 15)]));
        }
        if url.len() > MAX_URL_LEN {
            return None;
        }
    }
    Some(url)
}

/// Most proxies listed in the submenu.
pub const MAX_PROXIES: usize = 12;
/// Longest selection handed to the search engine.
pub const MAX_QUERY_CHARS: usize = 1000;
const LABEL_EXCERPT_CHARS: usize = 32;
const PROXY_NAME_CHARS: usize = 40;

/// Is this an address the menu may offer to open: an ordinary web address
/// (never one of the browser's own documents, whose address a page can put
/// in a link like any other), without control characters, not absurdly long?
pub fn is_web_url(url: &str) -> bool {
    url.len() <= MAX_URL_LEN
        && !url.chars().any(char::is_control)
        && crate::navigation::is_web_url(url)
}

fn excerpt(text: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(text.len().min(max_chars.saturating_mul(4)));
    let mut chars = text.chars();
    for _ in 0..max_chars {
        let Some(c) = chars.next() else {
            return out;
        };
        out.push(c);
    }
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Collapses whitespace (a selection can span lines) and trims in one pass.
fn single_line(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Cuts `text` to at most `max_chars` characters on a UTF-8 boundary with a
/// single allocation.
fn truncate_chars(text: &str, max_chars: usize) -> String {
    match text.char_indices().nth(max_chars) {
        Some((cut, _)) => text[..cut].to_owned(),
        None => text.to_owned(),
    }
}

/// Collapses whitespace and collects at most `max_chars` characters, stopping
/// immediately once `max_chars + 1` characters are seen.
/// Returns `(collapsed, was_truncated)`.
fn single_line_capped(text: &str, max_chars: usize) -> (String, bool) {
    let mut out = String::with_capacity(text.len().min(max_chars.saturating_mul(4)));
    let mut count = 0usize;
    let mut first_word = true;
    for word in text.split_whitespace() {
        if !first_word {
            if count == max_chars {
                return (out, true);
            }
            out.push(' ');
            count += 1;
        }
        first_word = false;
        for c in word.chars() {
            if count == max_chars {
                return (out, true);
            }
            out.push(c);
            count += 1;
        }
    }
    (out, false)
}

/// Single-line bounded excerpt (used for proxy names in the context submenu).
fn excerpt_single_line(text: &str, max_chars: usize) -> String {
    let (mut out, truncated) = single_line_capped(text, max_chars);
    if truncated {
        out.push('…');
    }
    out
}

/// `ui/i18n/*.js` keys for the menu's own entries (as opposed to the
/// engine's, which arrive already translated - see `MenuEntry::label`).
mod label_key {
    pub const NEW_TAB: &str = "page_menu.new_tab";
    pub const OPEN_LINK: &str = "page_menu.open_link";
    pub const PEEK: &str = "page_menu.peek";
    pub const NEW_WINDOW: &str = "page_menu.new_window";
    pub const PRIVATE_WINDOW: &str = "page_menu.private_window";
    pub const THROUGH_PROXY: &str = "page_menu.through_proxy";
    pub const COPY_LINK_TEXT: &str = "page_menu.copy_link_text";
    pub const IMAGE_NEW_TAB: &str = "page_menu.image_new_tab";
    pub const SEARCH: &str = "page_menu.search";
    pub const TRANSLATE_SELECTION: &str = "page_menu.translate_selection";
    pub const CAPTURE_PAGE: &str = "page_menu.capture_page";
    pub const READER_VIEW: &str = "page_menu.reader_view";
    pub const SAVE_PDF: &str = "page_menu.save_pdf";
}

fn entry(label: impl Into<String>, action: ContextAction) -> MenuEntry {
    MenuEntry {
        label: label.into(),
        label_params: None,
        action: Some(action),
        children: Vec::new(),
    }
}

/// The entries to put at the top of the engine's menu for this target, in
/// order. Empty when the browser has nothing to add.
pub fn entries(target: &ContextTarget, config: &MenuConfig) -> Vec<MenuEntry> {
    let valid_link = target.link_url.as_deref().filter(|url| is_web_url(url));
    entries_with_link(target, config, valid_link)
}

fn entries_with_link(
    target: &ContextTarget,
    config: &MenuConfig,
    valid_link: Option<&str>,
) -> Vec<MenuEntry> {
    let mut out = Vec::new();
    if let Some(url) = valid_link {
        // In the order people know from other browsers' menus (and asked
        // for): here, in a new tab, in a new window, in a private one.
        out.push(entry(
            label_key::OPEN_LINK,
            ContextAction::OpenLink(url.into()),
        ));
        out.push(entry(
            label_key::NEW_TAB,
            ContextAction::OpenInNewTab(url.into()),
        ));
        if config.peek {
            out.push(entry(label_key::PEEK, ContextAction::Peek(url.into())));
        }
        if config.new_window {
            out.push(entry(
                label_key::NEW_WINDOW,
                ContextAction::OpenInNewWindow(url.into()),
            ));
        }
        if config.private_window {
            out.push(entry(
                label_key::PRIVATE_WINDOW,
                ContextAction::OpenInPrivateWindow(url.into()),
            ));
        }
        let proxies: Vec<MenuEntry> = config
            .proxies
            .iter()
            .take(MAX_PROXIES)
            .map(|(id, name)| {
                entry(
                    excerpt_single_line(name, PROXY_NAME_CHARS),
                    ContextAction::OpenThroughProxy {
                        url: url.into(),
                        proxy: *id,
                    },
                )
            })
            .collect();
        if !proxies.is_empty() {
            out.push(MenuEntry {
                label: label_key::THROUGH_PROXY.into(),
                label_params: None,
                action: None,
                children: proxies,
            });
        }
        if let Some(link_text) = target.link_text.as_deref() {
            let (clean, _) = single_line_capped(link_text, MAX_QUERY_CHARS);
            if !clean.is_empty() {
                out.push(entry(
                    label_key::COPY_LINK_TEXT,
                    ContextAction::CopyText(clean),
                ));
            }
        }
    }
    if let Some(clean) = valid_link.and_then(clean_link) {
        out.push(entry("page_menu.clean_link", ContextAction::CopyUrl(clean)));
    }
    if target.is_image {
        // A linked image offers its link above; the image itself as well.
        if let Some(url) = target.source_url.as_deref().filter(|url| is_web_url(url)) {
            out.push(entry(
                label_key::IMAGE_NEW_TAB,
                ContextAction::OpenInNewTab(url.into()),
            ));
        }
        if target.source_url.as_deref().is_some_and(valid_image_source) {
            if target.image_actions.save {
                out.push(entry("page_menu.save_image_as", ContextAction::SaveImage));
            }
            if target.image_actions.copy {
                out.push(entry("page_menu.copy_image", ContextAction::CopyImage));
            }
        }
    }
    if let Some(selection) = target.selection.as_deref() {
        let (query, truncated) = single_line_capped(selection, MAX_QUERY_CHARS);
        if !query.is_empty() {
            let mut search = entry(label_key::SEARCH, ContextAction::Search(query.clone()));
            search.label_params = Some(LabelParams {
                engine: single_line(&config.search_engine),
                text: excerpt(&query, LABEL_EXCERPT_CHARS),
            });
            out.push(search);
            if !target.editable {
                if let Some(page) = target
                    .document_url
                    .as_deref()
                    .filter(|_| !truncated && query.chars().count() <= 512)
                {
                    out.push(entry(
                        "page_menu.find_selection",
                        ContextAction::FindSelection(query.clone()),
                    ));
                    if let Some(url) = highlight_url(page, &query) {
                        out.push(entry("page_menu.highlight", ContextAction::CopyUrl(url)));
                    }
                    if valid_link.is_none()
                        && !query.contains(char::is_whitespace)
                        && (query.starts_with("https://") || query.starts_with("http://"))
                        && shareable(&query)
                    {
                        out.push(entry(
                            "page_menu.open_selection",
                            ContextAction::OpenInNewTab(query),
                        ));
                    }
                }
                out.push(entry(
                    label_key::TRANSLATE_SELECTION,
                    ContextAction::TranslateSelection(truncate_chars(selection.trim(), 10_001)),
                ));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------
// The whole menu: the browser's entries and the engine's
// ---------------------------------------------------------------------------

use crate::webview::events::ContextMenuItem;

/// One row of the page menu as the browser's popup shows it.
#[derive(serde::Serialize, Clone, Debug, PartialEq)]
pub struct MenuRow {
    /// "item", "separator" or "title".
    pub kind: &'static str,
    /// An `ui/i18n/*.js` key for one of the browser's own rows (see
    /// `MenuEntry::label`), or already-translated text straight from the
    /// engine for one of its own.
    pub label: String,
    /// `{name}` placeholders `label`'s translation still needs filled in -
    /// never present on one of the engine's own rows.
    pub label_params: Option<LabelParams>,
    pub icon: &'static str,
    /// Keyboard shortcut shown next to the label.
    pub hint: String,
    pub enabled: bool,
    /// Present for entries that are switched on and off.
    pub checked: Option<bool>,
    /// The engine command this row selects, or...
    pub id: Option<i32>,
    /// ...the index of one of the browser's own actions.
    pub custom: Option<usize>,
    /// Text to place onto the clipboard when chosen.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub copy_text: Option<String>,
}

impl MenuRow {
    fn separator() -> MenuRow {
        MenuRow {
            kind: "separator",
            label: String::new(),
            label_params: None,
            icon: "",
            hint: String::new(),
            enabled: false,
            checked: None,
            id: None,
            custom: None,
            copy_text: None,
        }
    }

    fn title(label: String) -> MenuRow {
        MenuRow {
            kind: "title",
            label,
            ..MenuRow::separator()
        }
    }
}

/// The menu to show and the actions its `custom` rows stand for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PageMenu {
    pub rows: Vec<MenuRow>,
    pub actions: Vec<ContextAction>,
    /// Number of additional proxies omitted when `config.proxies` exceeds `MAX_PROXIES`.
    pub proxies_more: usize,
}

impl PageMenu {
    /// Builds the JSON payload sent to the `page_menu` overlay.
    /// Omits `proxies_more` when zero so existing payloads stay compact.
    pub fn to_overlay_json(&self, request: u64) -> serde_json::Value {
        if self.proxies_more > 0 {
            serde_json::json!({
                "request_id": request,
                "items": self.rows,
                "proxies_more": self.proxies_more,
            })
        } else {
            serde_json::json!({
                "request_id": request,
                "items": self.rows,
            })
        }
    }
}

/// Engine entries that are not shown: the browser has its own way of
/// opening a link elsewhere, and the rest are features of another product
/// (sharing, screenshots, QR codes) that would lead outside this browser.
const HIDDEN_ENGINE_ITEMS: &[&str] = &[
    "openLinkInNewWindow",
    "share",
    "webCapture",
    "createQrCode",
    "emoji",
    "other",
];

/// The engine's "Copy link address" (by its stable name).
const COPY_LINK_ENGINE_ITEM: &str = "copyLinkLocation";

/// Should an entry of the engine's menu (by its stable name) be shown?
pub fn keep_engine_item(name: &str) -> bool {
    !HIDDEN_ENGINE_ITEMS.contains(&name)
}

/// Icon (from the UI's icon set) for an engine entry.
pub fn engine_item_icon(name: &str) -> &'static str {
    match name {
        "back" => "back",
        "forward" => "forward",
        "reload" => "reload",
        "saveAs" | "saveLinkAs" | "saveImageAs" | "saveMediaAs" => "download",
        "print" => "printer",
        "copy" | "cut" | "paste" | "pasteAndMatchStyle" | "copyImage" | "copyVideoFrame" => "copy",
        "copyLinkLocation" | "copyImageLocation" | "copyMediaLocation" => "link",
        "inspectElement" => "code",
        // No icon: the column stays empty, as in other browsers' menus (a
        // check mark would read as a checked item).
        _ => "",
    }
}

/// Removes the keyboard-mnemonic marker from a native menu label
/// ("&Back" -> "Back", "Save && close" -> "Save & close").
pub fn strip_mnemonic(label: &str) -> String {
    if !label.contains('&') {
        return label.trim().to_string();
    }
    let mut out = String::with_capacity(label.len());
    let mut chars = label.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '&' {
            if chars.peek() == Some(&'&') {
                chars.next();
                out.push('&');
            }
            continue;
        }
        out.push(c);
    }
    // Some locales put the mnemonic in parentheses at the end: "戻る(B)".
    out.trim().to_string()
}

fn action_icon(action: &ContextAction) -> &'static str {
    match action {
        ContextAction::OpenInNewTab(_) => "tab",
        ContextAction::OpenLink(_) => "external",
        ContextAction::Peek(_) => "eye",
        ContextAction::OpenInNewWindow(_) => "window",
        ContextAction::OpenInPrivateWindow(_) => "private",
        ContextAction::OpenThroughProxy { .. } => "proxy",
        ContextAction::CopyText(_) | ContextAction::CopyImage => "copy",
        ContextAction::SaveImage => "download",
        ContextAction::Search(_) | ContextAction::FindSelection(_) => "search",
        ContextAction::CopyUrl(_) => "link",
        ContextAction::TranslateSelection(_) => "globe",
        ContextAction::CapturePage => "monitor",
        ContextAction::ReaderView => "book",
        ContextAction::SavePdf => "file",
    }
}

/// Builds the page menu: the browser's entries for this target first, then
/// what the engine offers (without the entries the browser replaces).
pub fn build(target: &ContextTarget, config: &MenuConfig, engine: &[ContextMenuItem]) -> PageMenu {
    let valid_link = target.link_url.as_deref().filter(|url| is_web_url(url));
    let mut menu = PageMenu {
        proxies_more: if valid_link.is_some() {
            config.proxies.len().saturating_sub(MAX_PROXIES)
        } else {
            0
        },
        ..PageMenu::default()
    };
    let add_action = |menu: &mut PageMenu,
                      label: String,
                      label_params: Option<LabelParams>,
                      action: ContextAction| {
        let copy_text = match &action {
            ContextAction::CopyText(text) => Some(text.clone()),
            _ => None,
        };
        menu.rows.push(MenuRow {
            kind: "item",
            label,
            label_params,
            icon: action_icon(&action),
            hint: String::new(),
            enabled: true,
            checked: None,
            id: None,
            custom: Some(menu.actions.len()),
            copy_text,
        });
        menu.actions.push(action);
    };
    // "Copy link text" goes right under the engine's own "Copy link
    // address", where it is looked for; without that entry, with the
    // browser's other entries.
    let mut copy_texts = Vec::new();
    for entry in entries_with_link(target, config, valid_link) {
        if matches!(entry.action, Some(ContextAction::CopyText(_))) {
            copy_texts.push(entry);
            continue;
        }
        match entry.action {
            Some(action) => add_action(&mut menu, entry.label, entry.label_params, action),
            None => {
                // A group: its title, then its entries.
                menu.rows.push(MenuRow::title(entry.label));
                for child in entry.children {
                    if let Some(action) = child.action {
                        add_action(&mut menu, child.label, child.label_params, action);
                    }
                }
            }
        }
    }
    let engine_copies_links = !copy_texts.is_empty()
        && engine.iter().any(|item| {
            item.name == COPY_LINK_ENGINE_ITEM
                && matches!(item.kind.as_str(), "command" | "check" | "radio")
                && keep_engine_item(&item.name)
        });
    if !engine_copies_links {
        for entry in copy_texts.drain(..) {
            if let Some(action) = entry.action {
                add_action(&mut menu, entry.label, entry.label_params, action);
            }
        }
    }
    let own = menu.rows.len();
    let mut pending_separator = own > 0;
    for item in engine {
        match item.kind.as_str() {
            "separator" => pending_separator = !menu.rows.is_empty(),
            "command" | "check" | "radio" if keep_engine_item(&item.name) => {
                if pending_separator && !menu.rows.is_empty() {
                    menu.rows.push(MenuRow::separator());
                }
                pending_separator = false;
                menu.rows.push(MenuRow {
                    kind: "item",
                    label: strip_mnemonic(&item.label),
                    label_params: None,
                    icon: engine_item_icon(&item.name),
                    hint: item.shortcut.clone(),
                    enabled: item.enabled,
                    checked: (item.kind != "command").then_some(item.checked),
                    id: Some(item.id),
                    custom: None,
                    copy_text: None,
                });
                if item.name == COPY_LINK_ENGINE_ITEM && !copy_texts.is_empty() {
                    for entry in copy_texts.drain(..) {
                        if let Some(action) = entry.action {
                            add_action(&mut menu, entry.label, entry.label_params, action);
                        }
                    }
                }
            }
            // Submenus and hidden entries are left out.
            _ => {}
        }
    }
    // The page itself (not a link, an image or a selection): its reader
    // view and its screenshot, last, as other browsers have them.
    let on_page = target.link_url.is_none() && !target.is_image && target.selection.is_none();
    if on_page && config.web_page {
        if !menu.rows.is_empty() {
            menu.rows.push(MenuRow::separator());
        }
        add_action(
            &mut menu,
            label_key::READER_VIEW.into(),
            None,
            ContextAction::ReaderView,
        );
        if let Some(row) = menu.rows.last_mut() {
            row.hint = "F9".into();
        }
        add_action(
            &mut menu,
            label_key::CAPTURE_PAGE.into(),
            None,
            ContextAction::CapturePage,
        );
        if let Some(row) = menu.rows.last_mut() {
            row.hint = "Ctrl+Shift+S".into();
        }
        add_action(
            &mut menu,
            label_key::SAVE_PDF.into(),
            None,
            ContextAction::SavePdf,
        );
    }
    menu
}

#[cfg(test)]
mod tests {
    use super::*;

    fn engine_item(name: &str, label: &str, id: i32, kind: &str) -> ContextMenuItem {
        ContextMenuItem {
            id,
            name: name.into(),
            label: label.into(),
            kind: kind.into(),
            enabled: true,
            checked: false,
            shortcut: String::new(),
        }
    }

    #[test]
    fn address_actions_keep_port_and_escaped_path_components() {
        let data = address_actions("https://a.org:8443/doc%2Fapi/v2/?utm_source=x&q=1#h").unwrap();
        assert_eq!(data["host"], "a.org");
        assert_eq!(data["home"], "https://a.org:8443/");
        assert_eq!(data["parent"], "https://a.org:8443/doc%2Fapi/");
        assert_eq!(data["clean"], "https://a.org:8443/doc%2Fapi/v2/?q=1#h");
        let ip = address_actions("http://[::1]:8080/a/b").unwrap();
        assert_eq!(ip["parent"], "http://[::1]:8080/a/");
    }

    #[test]
    fn address_actions_skip_credentials_and_duplicate_destinations() {
        for raw in [
            "data:image/png,abc",
            "file:///tmp/x",
            "velocity://history",
            "https://a:b@example.org/path",
        ] {
            assert!(address_actions(raw).is_none());
        }
        let root = address_actions("https://example.org/").unwrap();
        assert!(root.get("home").is_none());
        let child = address_actions("https://example.org/one").unwrap();
        assert!(child.get("parent").is_none());
        assert_eq!(child["home"], "https://example.org/");
    }

    #[test]
    fn tab_share_label_escapes_markup_and_excludes_sensitive_urls() {
        let data = tab_share_data("https://a.org/?utm_medium=q", " A]\n(x) *B* \u{202e}").unwrap();
        assert_eq!(data["label"], r"A\] \(x\) \*B\* ");
        assert_eq!(data["clean"], "https://a.org/");
        assert!(tab_share_data("velocity://settings", "title").is_none());
        assert!(tab_share_data("https://alice:pwd@a.org/", "title").is_none());
        assert!(tab_share_data("data:text/html,hi", "title").is_none());
        let data = tab_share_data("https://a.org/", &"я".repeat(300)).unwrap();
        assert_eq!(data["label"].as_str().unwrap().chars().count(), 257);
        assert!(data.get("clean").is_none());
    }

    #[test]
    fn clean_links_keep_raw_application_parameters_and_skip_signatures() {
        assert_eq!(
            clean_link("https://a.org/x?x=a%20b&UTM_Source=v&x=+&fbclid=1#s").as_deref(),
            Some("https://a.org/x?x=a%20b&x=+#s")
        );
        assert_eq!(
            clean_link("https://a.org/?yclid=v#s").as_deref(),
            Some("https://a.org/#s")
        );
        for url in [
            "https://a.org/?x=1",
            "https://a.org/?gclid=x&X-Amz-Signature=y",
            "https://a:b@a.org/?utm_medium=q",
        ] {
            assert_eq!(clean_link(url), None);
        }
    }

    #[test]
    fn text_fragment_replaces_directives_without_changing_anchor() {
        assert_eq!(
            highlight_url("https://a.org/p?q=1#sec:~:text=old", "A-Я, &").as_deref(),
            Some("https://a.org/p?q=1#sec:~:text=A%2D%D0%AF%2C%20%26")
        );
        assert!(highlight_url("file:///p", "abc").is_none());
        assert!(highlight_url("https://a.org/", &"я".repeat(MAX_URL_LEN)).is_none());
    }

    #[test]
    fn selection_tools_exclude_forms_and_do_not_serialize_derived_urls() {
        let mut target = ContextTarget {
            document_url: Some("https://a.org/private".into()),
            selection: Some("hello   world".into()),
            ..Default::default()
        };
        let menu = build(&target, &MenuConfig::default(), &[]);
        assert!(menu
            .actions
            .contains(&ContextAction::FindSelection("hello world".into())));
        assert!(menu
            .actions
            .iter()
            .any(|a| matches!(a, ContextAction::CopyUrl(_))));
        assert!(!menu
            .to_overlay_json(1)
            .to_string()
            .contains("a.org/private"));
        target.editable = true;
        assert!(!entries(&target, &MenuConfig::default())
            .iter()
            .any(|e| matches!(
                e.action,
                Some(ContextAction::CopyUrl(_) | ContextAction::FindSelection(_))
            )));
    }

    #[test]
    fn image_actions_use_capabilities_and_keep_sources_out_of_ipc() {
        for source in [
            "https://cdn.example/a.png",
            "HTTPS://cdn.example/a.png",
            "http://cdn.example/i",
            "data:image/png;base64,AAAA",
            "DATA:IMAGE/WEBP;base64,AAAA",
            "blob:https://example.org/id",
            "BLOB:HTTPS://example.org/id",
            "blob:null/id",
        ] {
            let mut target = ContextTarget {
                is_image: true,
                link_url: Some("https://example.org/".into()),
                source_url: Some(source.into()),
                image_actions: ImageActions {
                    save: true,
                    copy: false,
                },
                ..Default::default()
            };
            let menu = build(&target, &MenuConfig::default(), &[]);
            assert!(menu.actions.contains(&ContextAction::SaveImage));
            assert!(!menu.actions.contains(&ContextAction::CopyImage));
            assert!(!serde_json::to_string(&menu.rows).unwrap().contains(source));
            target.image_actions.copy = true;
            assert!(build(&target, &MenuConfig::default(), &[])
                .actions
                .contains(&ContextAction::CopyImage));
        }
    }

    #[test]
    fn rejects_non_image_data_and_unsafe_sources() {
        for source in [
            "file://server/path",
            "javascript:alert(1)",
            "data:text/html,x",
            "DATA:text/html,x",
            "data:image/png,",
            "blob:file:///id",
            "BLOB:file:///id",
            "blob:null/",
            "BLOB:null/a/b",
            "https://a:b@example.org/i",
            "https://example.org/a b.png",
            "https://example.org/a\\b.png",
            "https://example.org/\n",
            "https://example.org/\x00.png",
        ] {
            assert!(!valid_image_source(source), "{source}");
        }
    }

    #[test]
    fn the_menu_puts_the_browsers_entries_before_the_engines() {
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        let engine = [
            engine_item(
                "openLinkInNewWindow",
                "Open link in new &window",
                1,
                "command",
            ),
            engine_item("", "", 0, "separator"),
            engine_item("saveLinkAs", "Save lin&k as", 2, "command"),
            engine_item("copyLinkLocation", "C&opy link", 3, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("share", "Share", 4, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("inspectElement", "I&nspect", 5, "command"),
        ];
        let menu = build(&target, &config(), &engine);
        let shape: Vec<String> = menu
            .rows
            .iter()
            .map(|row| match row.kind {
                "separator" => "---".to_string(),
                "title" => format!("[{}]", row.label),
                _ => row.label.clone(),
            })
            .collect();
        assert_eq!(
            shape,
            [
                label_key::OPEN_LINK.to_string(),
                label_key::NEW_TAB.to_string(),
                label_key::NEW_WINDOW.to_string(),
                label_key::PRIVATE_WINDOW.to_string(),
                format!("[{}]", label_key::THROUGH_PROXY),
                "Frankfurt 1".to_string(),
                "Amsterdam".to_string(),
                "---".to_string(),
                "Save link as".to_string(),
                "Copy link".to_string(),
                "---".to_string(),
                "Inspect".to_string(),
            ]
        );
        // The browser's rows refer to actions, the engine's to command ids.
        assert_eq!(menu.actions.len(), 6);
        assert_eq!(menu.rows[0].custom, Some(0));
        assert_eq!(menu.rows[6].custom, Some(5));
        assert_eq!(
            menu.actions[5],
            ContextAction::OpenThroughProxy {
                url: "https://example.com/".into(),
                proxy: 8
            }
        );
        let save = menu
            .rows
            .iter()
            .find(|r| r.label == "Save link as")
            .unwrap();
        assert_eq!(
            (save.id, save.custom, save.icon),
            (Some(2), None, "download")
        );
    }

    #[test]
    fn a_plain_page_shows_the_engines_menu_without_stray_separators() {
        let engine = [
            engine_item("", "", 0, "separator"),
            engine_item("back", "&Back", 10, "command"),
            engine_item("reload", "&Refresh", 11, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("", "", 0, "separator"),
            engine_item("webCapture", "Screenshot", 12, "command"),
            engine_item("spellcheck", "Check spelling", 13, "check"),
            engine_item("moreTools", "More", 14, "submenu"),
            engine_item("", "", 0, "separator"),
        ];
        let menu = build(&ContextTarget::default(), &config(), &engine);
        let kinds: Vec<&str> = menu.rows.iter().map(|row| row.kind).collect();
        assert_eq!(kinds, ["item", "item", "separator", "item"]);
        assert!(menu.actions.is_empty());
        assert_eq!(menu.rows[0].label, "Back");
        assert_eq!(menu.rows[0].icon, "back");
        // A toggle reports its state; a command has none.
        assert_eq!(menu.rows[3].checked, Some(false));
        assert_eq!(menu.rows[0].checked, None);
        // An entry without an icon of its own gets none: no bullet, and no
        // check mark that would read as a checked item.
        assert_eq!(menu.rows[3].icon, "");
        assert_eq!(engine_item_icon("selectAll"), "");
    }

    #[test]
    fn mnemonic_markers_are_removed_from_labels() {
        assert_eq!(strip_mnemonic("&Back"), "Back");
        assert_eq!(strip_mnemonic("Save lin&k as"), "Save link as");
        assert_eq!(strip_mnemonic("Cut && paste"), "Cut & paste");
        assert_eq!(strip_mnemonic("Назад"), "Назад");
        assert_eq!(strip_mnemonic(""), "");
    }

    fn config() -> MenuConfig {
        MenuConfig {
            search_engine: "DuckDuckGo".into(),
            proxies: vec![(7, "Frankfurt 1".into()), (8, "Amsterdam".into())],
            private_window: true,
            new_window: true,
            web_page: false,
            peek: false,
        }
    }

    #[test]
    fn a_link_is_offered_for_a_preview_when_link_peek_is_on() {
        let target = ContextTarget {
            link_url: Some("https://a.example/x".into()),
            ..Default::default()
        };
        let on = MenuConfig {
            peek: true,
            ..config()
        };
        let entries_on = entries(&target, &on);
        let at = entries_on
            .iter()
            .position(|entry| {
                entry.action == Some(ContextAction::Peek("https://a.example/x".into()))
            })
            .expect("offered");
        // Right after "in a new tab".
        assert_eq!(entries_on[at - 1].label, label_key::NEW_TAB);
        assert!(!entries(&target, &config())
            .iter()
            .any(|entry| matches!(entry.action, Some(ContextAction::Peek(_)))));
        // Not for a link that is not a web address.
        let script = ContextTarget {
            link_url: Some("javascript:alert(1)".into()),
            ..Default::default()
        };
        assert!(entries(&script, &on).is_empty());
    }

    #[test]
    fn a_web_page_offers_its_screenshot_last_and_only_the_page_itself() {
        let page = ContextTarget::default();
        let web = MenuConfig {
            web_page: true,
            ..config()
        };
        let menu = build(&page, &web, &[]);
        assert_eq!(
            menu.rows.last().map(|row| row.label.as_str()),
            Some(label_key::SAVE_PDF)
        );
        assert_eq!(menu.actions.last(), Some(&ContextAction::SavePdf));
        assert!(menu.actions.contains(&ContextAction::CapturePage));
        // The reader view just before it.
        assert!(menu.actions.contains(&ContextAction::ReaderView));
        // Not over a link, nor on one of the browser's own pages.
        let link = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        assert!(!build(&link, &web, &[])
            .actions
            .contains(&ContextAction::CapturePage));
        assert!(!build(&page, &config(), &[])
            .actions
            .contains(&ContextAction::CapturePage));
    }

    #[test]
    fn a_tab_bound_to_a_proxy_does_not_offer_a_private_window() {
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        let ordinary = entries(&target, &config());
        assert!(ordinary
            .iter()
            .any(|entry| matches!(entry.action, Some(ContextAction::OpenInPrivateWindow(_)))));
        // A private window uses the default route; the link would leave the
        // proxy this tab is tied to.
        // A new window too: it starts on the default route as well.
        let bound = entries(
            &target,
            &MenuConfig {
                private_window: false,
                new_window: false,
                ..config()
            },
        );
        assert!(!bound.iter().any(|entry| matches!(
            entry.action,
            Some(ContextAction::OpenInPrivateWindow(_) | ContextAction::OpenInNewWindow(_))
        )));
        // Everything else stays: here, in a new tab (of the same context),
        // through a proxy.
        assert_eq!(bound.len(), ordinary.len() - 2);
        assert!(matches!(bound[0].action, Some(ContextAction::OpenLink(_))));
        assert!(matches!(
            bound[1].action,
            Some(ContextAction::OpenInNewTab(_))
        ));
    }

    #[test]
    fn the_link_text_is_copied_from_beside_the_link_address() {
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            link_text: Some("Example".into()),
            ..ContextTarget::default()
        };
        let engine = [
            engine_item("saveLinkAs", "Save link as", 2, "command"),
            engine_item("copyLinkLocation", "Copy link address", 3, "command"),
            engine_item("", "", 0, "separator"),
            engine_item("inspectElement", "Inspect", 5, "command"),
        ];
        let mut config = config();
        config.proxies.clear();
        let labels: Vec<String> = build(&target, &config, &engine)
            .rows
            .iter()
            .map(|row| row.label.clone())
            .collect();
        let address = labels
            .iter()
            .position(|l| l == "Copy link address")
            .unwrap();
        assert_eq!(labels[address + 1], label_key::COPY_LINK_TEXT);
        let menu = build(&target, &config, &engine);
        let row = &menu.rows[address + 1];
        assert_eq!(row.copy_text.as_deref(), Some("Example"));
        assert_eq!(
            menu.actions[row.custom.unwrap()],
            ContextAction::CopyText("Example".into())
        );
        // An engine without "copy link address": with the browser's own.
        let alone = build(&target, &config, &engine[3..]);
        let labels: Vec<&str> = alone.rows.iter().map(|r| r.label.as_str()).collect();
        assert_eq!(
            labels,
            [
                label_key::OPEN_LINK,
                label_key::NEW_TAB,
                label_key::NEW_WINDOW,
                label_key::PRIVATE_WINDOW,
                label_key::COPY_LINK_TEXT,
                // (a separator has no label)
                "",
                "Inspect",
            ]
        );
    }

    fn labels_of(entries: &[MenuEntry]) -> Vec<&str> {
        entries.iter().map(|e| e.label.as_str()).collect()
    }

    #[test]
    fn nothing_is_added_to_a_plain_page_menu() {
        assert!(entries(&ContextTarget::default(), &config()).is_empty());
    }

    #[test]
    fn a_link_can_be_opened_in_a_tab_a_private_window_or_through_a_proxy() {
        let target = ContextTarget {
            link_url: Some("https://example.com/a?b=1".into()),
            link_text: Some("  Click   here  ".into()),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config());
        assert_eq!(
            labels_of(&menu),
            [
                label_key::OPEN_LINK,
                label_key::NEW_TAB,
                label_key::NEW_WINDOW,
                label_key::PRIVATE_WINDOW,
                label_key::THROUGH_PROXY,
                label_key::COPY_LINK_TEXT,
            ]
        );
        assert_eq!(
            menu[0].action,
            Some(ContextAction::OpenLink("https://example.com/a?b=1".into()))
        );
        assert_eq!(
            menu[1].action,
            Some(ContextAction::OpenInNewTab(
                "https://example.com/a?b=1".into()
            ))
        );
        assert_eq!(
            menu[2].action,
            Some(ContextAction::OpenInNewWindow(
                "https://example.com/a?b=1".into()
            ))
        );
        assert_eq!(
            menu[3].action,
            Some(ContextAction::OpenInPrivateWindow(
                "https://example.com/a?b=1".into()
            ))
        );
        // The submenu itself does nothing; its entries name the proxies.
        assert_eq!(menu[4].action, None);
        assert_eq!(labels_of(&menu[4].children), ["Frankfurt 1", "Amsterdam"]);
        assert_eq!(
            menu[4].children[1].action,
            Some(ContextAction::OpenThroughProxy {
                url: "https://example.com/a?b=1".into(),
                proxy: 8
            })
        );
        assert_eq!(
            menu[5].action,
            Some(ContextAction::CopyText("Click here".into()))
        );
    }

    #[test]
    fn without_proxies_there_is_no_proxy_submenu() {
        let target = ContextTarget {
            link_url: Some("http://example.com/".into()),
            ..ContextTarget::default()
        };
        let mut config = config();
        config.proxies.clear();
        assert_eq!(entries(&target, &config).len(), 4);
    }

    #[test]
    fn only_web_addresses_are_offered() {
        for url in [
            "javascript:alert(1)",
            "file:///C:/Windows/win.ini",
            "data:text/html,<script>1</script>",
            "velocity://settings",
            "https://velocity-internal.localhost\u{0}/",
            // A page can put the address of one of the browser's own
            // documents into a link; "open in a new tab" must not load it.
            "https://velocity-internal.localhost/pages/error.html?url=data:x",
            "https://velocity-internal.localhost./pages/settings.html",
            "https://user@velocity-internal.localhost/pages/settings.html",
            "https://velocity-ui.localhost/chrome.html",
            "velocity-internal://localhost/pages/settings.html",
            "about:blank",
            "mailto:someone@example.com",
            "ms-settings:privacy",
            "https://",
            "not a url",
            "",
        ] {
            let target = ContextTarget {
                link_url: Some(url.into()),
                source_url: Some(url.into()),
                is_image: true,
                ..ContextTarget::default()
            };
            assert!(entries(&target, &config()).is_empty(), "{url:?}");
            assert!(!is_web_url(url), "{url:?}");
        }
        let long = format!("https://example.com/{}", "a".repeat(MAX_URL_LEN));
        assert!(!is_web_url(&long));
        assert!(is_web_url("https://пример.рф/страница"));
    }

    #[test]
    fn an_image_offers_itself_and_a_linked_image_also_its_link() {
        let image = ContextTarget {
            source_url: Some("https://cdn.example/pic.png".into()),
            is_image: true,
            ..ContextTarget::default()
        };
        let menu = entries(&image, &config());
        assert_eq!(labels_of(&menu), [label_key::IMAGE_NEW_TAB]);
        assert_eq!(
            menu[0].action,
            Some(ContextAction::OpenInNewTab(
                "https://cdn.example/pic.png".into()
            ))
        );
        let linked = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..image.clone()
        };
        assert_eq!(entries(&linked, &config()).len(), 6);
        // A media address that is not an image is left to the engine's menu.
        let video = ContextTarget {
            is_image: false,
            ..image
        };
        assert!(entries(&video, &config()).is_empty());
    }

    #[test]
    fn a_selection_is_searched_with_the_configured_engine() {
        let target = ContextTarget {
            selection: Some("  rust   borrow\nchecker ".into()),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config());
        assert_eq!(
            labels_of(&menu),
            [label_key::SEARCH, label_key::TRANSLATE_SELECTION]
        );
        assert_eq!(
            menu[0].label_params,
            Some(LabelParams {
                engine: "DuckDuckGo".into(),
                text: "rust borrow checker".into(),
            })
        );
        assert_eq!(
            menu[0].action,
            Some(ContextAction::Search("rust borrow checker".into()))
        );
        assert_eq!(
            menu[1].action,
            Some(ContextAction::TranslateSelection(
                "rust   borrow\nchecker".into()
            ))
        );
        assert_eq!(
            labels_of(&entries(
                &ContextTarget {
                    editable: true,
                    ..target
                },
                &config()
            )),
            [label_key::SEARCH]
        );
        // Blank selections add nothing.
        let blank = ContextTarget {
            selection: Some(" \n\t ".into()),
            ..ContextTarget::default()
        };
        assert!(entries(&blank, &config()).is_empty());
    }

    #[test]
    fn long_text_is_cut_in_the_label_and_bounded_in_the_query() {
        let target = ContextTarget {
            selection: Some("слово ".repeat(600)),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config());
        let params = menu[0].label_params.as_ref().unwrap();
        assert!(params.text.ends_with('…'), "{}", params.text);
        assert!(params.text.chars().count() <= LABEL_EXCERPT_CHARS + 1);
        let Some(ContextAction::Search(query)) = &menu[0].action else {
            panic!("a search entry");
        };
        assert_eq!(query.chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn the_proxy_list_is_bounded_and_names_are_single_line() {
        let mut config = config();
        config.proxies = (1..=30)
            .map(|id| (id, format!("proxy\n{id} {}", "x".repeat(80))))
            .collect();
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        let menu = entries(&target, &config);
        let proxies = &menu
            .iter()
            .find(|e| e.label == label_key::THROUGH_PROXY)
            .unwrap()
            .children;
        assert_eq!(proxies.len(), MAX_PROXIES);
        let built = build(&target, &config, &[]);
        assert_eq!(built.proxies_more, 18);
        assert_eq!(built.to_overlay_json(7)["proxies_more"], 18);
        // Non-link menus omit the proxy submenu and must not report overflow.
        let plain = build(&ContextTarget::default(), &config, &[]);
        assert_eq!(plain.proxies_more, 0);
        assert!(plain.to_overlay_json(7).get("proxies_more").is_none());
        assert!(proxies
            .iter()
            .all(|p| !p.label.contains('\n') && p.label.chars().count() <= PROXY_NAME_CHARS + 1));
    }

    #[test]
    fn entries_carry_an_i18n_key_not_literal_text() {
        // Must match the keys added to ui/i18n/en.js and ui/i18n/ru.js
        // exactly - this module has no document language of its own to
        // translate into (see MenuEntry::label); the document that shows
        // the menu resolves these the same way it does any other text.
        assert_eq!(label_key::NEW_TAB, "page_menu.new_tab");
        assert_eq!(label_key::OPEN_LINK, "page_menu.open_link");
        assert_eq!(label_key::NEW_WINDOW, "page_menu.new_window");
        assert_eq!(label_key::PRIVATE_WINDOW, "page_menu.private_window");
        assert_eq!(label_key::THROUGH_PROXY, "page_menu.through_proxy");
        assert_eq!(label_key::COPY_LINK_TEXT, "page_menu.copy_link_text");
        assert_eq!(label_key::IMAGE_NEW_TAB, "page_menu.image_new_tab");
        assert_eq!(label_key::SEARCH, "page_menu.search");

        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        // Only the search entry (not built from this target) ever needs
        // placeholders filled in.
        assert!(entries(&target, &config())
            .iter()
            .all(|e| e.label_params.is_none()));
    }

    #[test]
    fn single_line_capped_and_excerpt_handle_multibyte_boundaries_and_whitespace() {
        assert_eq!(
            single_line("  alpha \t\n beta   gamma "),
            "alpha beta gamma"
        );
        assert_eq!(single_line("   "), "");
        assert_eq!(
            single_line_capped("  one   two   three ", 7),
            ("one two".to_string(), true)
        );
        assert_eq!(
            single_line_capped("  one   two   ", 7),
            ("one two".to_string(), false)
        );
        assert_eq!(
            single_line_capped("  one   two   three ", 6),
            ("one tw".to_string(), true)
        );
        assert_eq!(
            single_line_capped("  one   two ", 3),
            ("one".to_string(), true)
        );
        assert_eq!(
            excerpt_single_line("  привет\nмир  длинный ", 10),
            "привет мир…".to_string()
        );
        assert_eq!(excerpt("exact", 5), "exact");
        assert_eq!(excerpt("exact!", 5), "exact…");
    }

    #[test]
    fn huge_selection_and_link_text_are_bounded_without_unbounded_copy() {
        let huge = format!("{}  word", "я ".repeat(50_000));
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            link_text: Some(huge.clone()),
            selection: Some(huge),
            ..ContextTarget::default()
        };
        let built = build(&target, &config(), &[]);
        let copy = built
            .actions
            .iter()
            .find_map(|a| match a {
                ContextAction::CopyText(s) => Some(s),
                _ => None,
            })
            .expect("copy link text");
        assert_eq!(copy.chars().count(), MAX_QUERY_CHARS);
        let search = built
            .actions
            .iter()
            .find_map(|a| match a {
                ContextAction::Search(s) => Some(s),
                _ => None,
            })
            .expect("search");
        assert_eq!(search.chars().count(), MAX_QUERY_CHARS);
    }

    #[test]
    fn strip_mnemonic_fast_path_trims_and_preserves_unicode() {
        assert_eq!(strip_mnemonic("  Reload  "), "Reload");
        assert_eq!(strip_mnemonic("  &&Save &Exit  "), "&Save Exit");
        assert_eq!(strip_mnemonic("Копировать"), "Копировать");
        assert_eq!(strip_mnemonic("&"), "");
    }

    #[test]
    fn translate_selection_truncation_engine_icons_and_toggle_states() {
        let target = ContextTarget {
            selection: Some("я".repeat(10_050)),
            ..ContextTarget::default()
        };
        let built = build(
            &target,
            &MenuConfig {
                web_page: true,
                ..config()
            },
            &[],
        );
        let translated = built
            .actions
            .iter()
            .find_map(|a| match a {
                ContextAction::TranslateSelection(s) => Some(s),
                _ => None,
            })
            .expect("translate action");
        assert_eq!(translated.chars().count(), 10_001);
        assert!(!built.actions.contains(&ContextAction::CapturePage));

        let image = ContextTarget {
            is_image: true,
            source_url: Some("https://cdn.example/a.png".into()),
            ..ContextTarget::default()
        };
        assert!(!build(
            &image,
            &MenuConfig {
                web_page: true,
                ..config()
            },
            &[]
        )
        .actions
        .contains(&ContextAction::SavePdf));

        let mut check_item = engine_item("spell", "Spell", 9, "radio");
        check_item.checked = true;
        check_item.enabled = false;
        let menu = build(&ContextTarget::default(), &config(), &[check_item]);
        assert_eq!(menu.rows[0].checked, Some(true));
        assert!(!menu.rows[0].enabled);

        assert_eq!(engine_item_icon("forward"), "forward");
        assert_eq!(engine_item_icon("reload"), "reload");
        assert_eq!(engine_item_icon("saveImageAs"), "download");
        assert_eq!(engine_item_icon("print"), "printer");
        assert_eq!(engine_item_icon("pasteAndMatchStyle"), "copy");
        assert_eq!(engine_item_icon("copyMediaLocation"), "link");
        assert_eq!(engine_item_icon("inspectElement"), "code");
    }

    #[test]
    fn copy_link_text_follows_kept_copy_link_item_and_serializes_copy_text() {
        let target = ContextTarget {
            link_url: Some("https://example.com/page".into()),
            link_text: Some("Read more".into()),
            ..ContextTarget::default()
        };
        let engine = vec![
            engine_item("back", "Back", 1, "command"),
            engine_item(COPY_LINK_ENGINE_ITEM, "Copy link address", 2, "command"),
            engine_item("inspectElement", "Inspect", 3, "command"),
        ];
        let built = build(&target, &config(), &engine);
        let copy_link_pos = built
            .rows
            .iter()
            .position(|row| row.id == Some(2))
            .expect("copy link row");
        let copy_text_row = &built.rows[copy_link_pos + 1];
        assert_eq!(copy_text_row.label, label_key::COPY_LINK_TEXT);
        assert_eq!(copy_text_row.copy_text.as_deref(), Some("Read more"));

        let json = serde_json::to_value(copy_text_row).unwrap();
        assert_eq!(json["copy_text"], "Read more");
        let plain_json = serde_json::to_value(&built.rows[copy_link_pos]).unwrap();
        assert!(plain_json.get("copy_text").is_none());

        // When engine has copyLinkLocation as a submenu (dropped), copy_text still appears.
        let submenu_engine = vec![engine_item(COPY_LINK_ENGINE_ITEM, "Copy", 2, "submenu")];
        let fallback = build(&target, &config(), &submenu_engine);
        assert!(fallback
            .rows
            .iter()
            .any(|row| row.label == label_key::COPY_LINK_TEXT));

        // When engine reports copyLinkLocation as a check item, copy_text stays right after it.
        let check_engine = vec![engine_item(COPY_LINK_ENGINE_ITEM, "Copy", 2, "check")];
        let checked = build(&target, &config(), &check_engine);
        let pos = checked
            .rows
            .iter()
            .position(|row| row.id == Some(2))
            .expect("check copy link row");
        assert_eq!(checked.rows[pos + 1].label, label_key::COPY_LINK_TEXT);
    }

    #[test]
    fn proxy_tab_config_and_peek_order_entries_without_route_leaks() {
        let target = ContextTarget {
            link_url: Some("https://example.com/".into()),
            ..ContextTarget::default()
        };
        let cfg = MenuConfig {
            new_window: false,
            private_window: false,
            peek: true,
            proxies: Vec::new(),
            ..config()
        };
        let menu = entries(&target, &cfg);
        assert_eq!(
            labels_of(&menu),
            [label_key::OPEN_LINK, label_key::NEW_TAB, label_key::PEEK,]
        );
    }

    #[test]
    fn url_len_boundary_control_chars_and_zero_cap_are_enforced() {
        let prefix = "https://example.com/";
        let exact = format!("{prefix}{}", "a".repeat(MAX_URL_LEN - prefix.len()));
        assert!(is_web_url(&exact));
        let over = format!("{exact}a");
        assert!(!is_web_url(&over));
        assert!(!is_web_url("https://example.com/\npath"));
        assert!(!is_web_url("https://example.com/\tpath"));
        assert!(!is_web_url("https://example.com/\0path"));

        assert_eq!(single_line_capped("abc", 0), (String::new(), true));
        assert_eq!(single_line_capped("   \n\t ", 0), (String::new(), false));
    }

    #[test]
    fn owner_default_menu_config_omits_link_preview_and_proxy_choices() {
        let target = ContextTarget {
            link_url: Some("https://example.com/article".into()),
            ..ContextTarget::default()
        };
        let owner_cfg = MenuConfig {
            search_engine: "DuckDuckGo".into(),
            proxies: Vec::new(),
            private_window: true,
            new_window: true,
            web_page: false,
            peek: false,
        };
        let built = build(&target, &owner_cfg, &[]);
        assert_eq!(built.proxies_more, 0);
        assert!(built.to_overlay_json(1).get("proxies_more").is_none());
        assert!(built
            .rows
            .iter()
            .all(|row| row.label != label_key::PEEK && row.label != label_key::THROUGH_PROXY));
    }
}
