//! Events a WebView reports to the browser. Plain data, so they can be posted
//! through the event loop.

use crate::browser::Command;

/// Identifier of a WebView, unique within the process.
pub type ViewId = u64;

/// Allocates a process-wide unique [`ViewId`], safe to call from both the
/// shell and CEF's `on_before_popup` hook on the main thread.
pub fn next_view_id() -> ViewId {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

#[derive(Debug, Clone, PartialEq)]
pub struct PermissionContext {
    pub top_origin: Option<String>,
    /// None when transient activation is unknown.
    pub user_initiated: Option<bool>,
}

/// How a page or user gesture asked to open a URL outside the current tab.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OpenMode {
    #[default]
    Foreground,
    Background,
    NewWindow,
}

#[derive(Debug, Clone, PartialEq)]
pub enum DownloadEvent {
    Started {
        /// Identifier chosen by the WebView layer, unique per WebView.
        key: u64,
        url: String,
        path: String,
        mime: String,
        total_bytes: i64,
    },
    Progress {
        key: u64,
        received_bytes: i64,
        total_bytes: i64,
        /// Stopped, and can be resumed.
        paused: bool,
        /// Stopped by the engine, not by the user: why
        /// (`interrupt_reason_<n>`, as `Finished::error`). A network
        /// failure the engine could resume is still a failure, not a
        /// pause the user chose, and is shown as such. `None` when the
        /// download runs or the user paused it.
        interrupted: Option<String>,
    },
    /// The page started the download of an extension's package from a
    /// store; it was not saved, so that the extension is installed instead
    /// ([`crate::extensions::webstore::store_package`]).
    /// The "Ask where to save" setting is on: the download waits until
    /// the browser settles `request` with the place the user chose
    /// (`ContentView::resolve_download_path`), or cancels it.
    ChoosePath {
        request: u64,
        suggested: std::path::PathBuf,
    },
    StorePackage {
        id: Option<String>,
        store: crate::extensions::webstore::Store,
    },
    Finished {
        key: u64,
        /// Final path when the download completed.
        path: Option<String>,
        success: bool,
        cancelled: bool,
        error: Option<String>,
        received_bytes: i64,
        total_bytes: i64,
    },
}

/// One entry of a page context menu offered by the engine.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct ContextMenuItem {
    pub id: i32,
    /// The engine's stable name of the entry ("back", "copy", ...); empty
    /// for separators.
    pub name: String,
    pub label: String,
    /// "command", "check", "radio", "separator" or "submenu".
    pub kind: String,
    pub enabled: bool,
    pub checked: bool,
    pub shortcut: String,
}

#[derive(Debug, Clone, PartialEq)]
pub enum ViewEvent {
    /// A message posted through `window.ipc` by a document the WebView layer
    /// already established to be on a trusted origin.
    Ipc {
        source_url: String,
        body: String,
    },
    /// A message of the password page script (`passwords::assist`) from a
    /// web page. `source_url` is the address of the document that sent it,
    /// as the engine reports it - never anything the page wrote.
    Login {
        source_url: String,
        message: crate::passwords::assist::LoginMessage,
    },
    /// A report of the page tools script (`browser::page_tools`) from a web
    /// page's top frame: a link to preview, text selected.
    PageTool(crate::browser::page_tools::PageTool),
    TitleChanged(String),
    /// A top-level navigation was allowed to start.
    NavStarting {
        url: String,
    },
    /// A new document started loading (the previous one is gone).
    LoadStarted {
        url: String,
    },
    LoadFinished {
        url: String,
    },
    /// The document URL changed (including same-document navigations).
    UrlChanged {
        url: String,
    },
    HistoryChanged {
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// Outcome of a top-level navigation (Windows only; carries the engine's
    /// error status when it failed).
    NavResult {
        url: String,
        success: bool,
        error_status: i32,
        http_status: i32,
        /// Another navigation of the view had started by the time this one
        /// ended: the view is busy with that one now.
        superseded: bool,
        /// What the engine put on screen for this navigation is its own
        /// error page - which, with those switched off, is a blank one: it
        /// got no document to show.
        engine_error_page: bool,
    },
    /// A navigation was refused by the navigation policy.
    NavigationDenied {
        url: String,
    },
    /// The page asked for a new window (link with a target, `window.open`,
    /// middle-click / Ctrl+click / Shift+click).
    NewWindow {
        url: String,
        user_gesture: bool,
        mode: OpenMode,
    },
    /// A user-initiated `window.open()` popup was adopted directly as a child
    /// browser so `window.opener` and `postMessage` keep working (OAuth, 3DS).
    /// Claim the stashed view via `webview::host::take_pending_popup(token)`.
    PopupAttached {
        token: u64,
        url: String,
        mode: OpenMode,
    },
    Favicon {
        request: super::icons::IconRequest,
        data_url: String,
    },
    /// Raster decoding via the engine's `DownloadImage` failed (e.g. an SVG
    /// favicon like Gemini or DeepSeek). The browser tries these URLs through
    /// the tab's own proxy context and validates the image bytes.
    FaviconFallback {
        request: super::icons::IconRequest,
        urls: Vec<String>,
    },
    Audio {
        audible: bool,
    },
    Muted {
        muted: bool,
    },
    Zoom {
        factor: f64,
    },
    /// The browser started or stopped accessing an audio or video source.
    #[cfg(windows)]
    MediaCapture {
        video: bool,
        audio: bool,
    },
    /// The page entered or left HTML fullscreen.
    Fullscreen {
        on: bool,
    },
    /// The renderer process died.
    ProcessFailed {
        kind: String,
    },
    /// A keyboard shortcut was pressed while this WebView had focus.
    Command(Command),
    /// The WebView received keyboard focus. `by_browser`: the browser itself
    /// had just asked the engine to focus this view (after a tab switch, a
    /// navigation from the address bar, a popup closing) - as opposed to the
    /// user clicking into the page. The engine reports either one only some
    /// time after it happened.
    Focused {
        by_browser: bool,
    },
    /// The WebView lost the keyboard focus (reported for extension windows
    /// only, which close then).
    FocusLost,
    /// Its page's `file_access` request was just granted
    /// (`extension_window_permission`): its native file dialog takes the
    /// focus next, for as long as the user is in it, the same way another
    /// application would. Reported for extension windows only, so that
    /// focus loss does not close them for this.
    FileDialogOpening,
    /// Script asked to close the window (`window.close()`).
    CloseRequested,
    Download(DownloadEvent),
    /// The address of the link under the pointer, or empty when there is
    /// none (the status line).
    StatusText {
        text: String,
    },
    /// A site wants a user name and password (HTTP authentication);
    /// answered with `answer_login`.
    LoginRequired {
        request: u64,
        origin: String,
        realm: String,
    },
    /// The page asks the user something (`alert`, `confirm`, `prompt`, or
    /// "leave this page?": `kind`); answered with `answer_dialog`. The
    /// browser asks in a bar of the tab, never in a window of the engine's.
    Dialog {
        request: u64,
        kind: String,
        origin: String,
        message: String,
        default_text: String,
    },
    /// The engine took back a page's dialog not yet answered (the page
    /// went on): its question is no longer to be asked.
    DialogGone {
        request: u64,
    },
    /// A site's login not yet given that its page no longer waits for (it
    /// went elsewhere): its question is no longer to be asked.
    LoginGone {
        request: u64,
    },
    /// Chromium withdrew an outstanding prompt before the user answered.
    #[cfg(windows)]
    PermissionGone {
        request: u64,
    },
    /// A site asked for a permission; answered with `resolve_permission`.
    Permission {
        request: u64,
        origin: String,
        kind: String,
        context: PermissionContext,
    },
    /// A top-level navigation to an external application protocol is about
    /// to start. It never shows a document, and ends as an aborted
    /// navigation; [`ViewEvent::ExternalProtocol`] follows if the system has
    /// an application for the scheme.
    ExternalStarting {
        url: String,
    },
    /// A site asked to launch an external application via a custom URI
    /// scheme. The engine's launch is already cancelled: the browser asks the
    /// user and starts the application itself.
    ExternalProtocol {
        url: String,
        origin: String,
        scheme: String,
        app_name: String,
        user_initiated: bool,
    },
    /// The user opened the context menu on the page.
    ContextMenu {
        request: u64,
        /// Where, in logical pixels from the view's top-left corner.
        x: f64,
        y: f64,
        items: Vec<ContextMenuItem>,
        /// What was clicked (all of it supplied by the page).
        target: crate::browser::context_menu::ContextTarget,
    },
    /// What the engine's own find in page found: the number of matches and
    /// which of them is selected (from 1; 0 for none).
    FindResult {
        active: u32,
        matches: u32,
    },
    /// The content blocker stopped a request.
    Blocked {
        url: String,
    },
    /// An external-application launch was refused.
    ExternalBlocked {
        url: String,
    },
    /// The engine reported a certificate error for the main document.
    CertificateError {
        url: String,
    },
    /// A newer WebView2 Runtime is installed and will be used after restart.
    RuntimeUpdated,
}
