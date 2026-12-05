//! Events a WebView reports to the browser. Plain data, so they can be posted
//! through the event loop.

use crate::browser::Command;

/// Identifier of a WebView, unique within the process.
pub type ViewId = u64;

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
    /// The page asked for a new window (link with a target, `window.open`).
    NewWindow {
        url: String,
        user_gesture: bool,
    },
    Favicon {
        data_url: Option<String>,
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
    /// A site asked for a permission; answered with `resolve_permission`.
    Permission {
        request: u64,
        origin: String,
        kind: String,
        user_initiated: bool,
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
    /// A page asked for one of its simple dialogs - `alert()` ("alert"),
    /// `confirm()` ("confirm") or `prompt()` ("prompt", with the text it
    /// offers) - for an engine that has the browser show them (Servo);
    /// answered with `answer_dialog`. WebView2 shows its own.
    Dialog {
        request: u64,
        kind: String,
        message: String,
        default_value: String,
    },
    /// The mouse pointer over the view is to look like this CSS `cursor`
    /// keyword (`pointer`, `text`, `none`...). Reported by an engine that
    /// draws into the browser's window itself (Servo); WebView2 sets the
    /// pointer of its own windows.
    Cursor {
        name: String,
    },
    /// The form-filling page script of a web page reported something
    /// (`autofill`: an engine without form filling of its own).
    Autofill {
        source_url: String,
        message: crate::autofill::AutofillMessage,
    },
    /// The browser's own printing of the page (an engine that cannot print,
    /// Servo: `print`) ended: how many pages were printed, or why none.
    /// `file`: the PDF written instead of printing (no printer dialog on
    /// this system). `cut_short`: only the top of a very long page was
    /// taken (`print::MAX_HEIGHT`).
    Printed {
        pages: Result<usize, String>,
        file: Option<std::path::PathBuf>,
        cut_short: bool,
    },
    /// The page shows a notification (`new Notification(...)`), its site
    /// having been allowed to. Reported by an engine that does not show
    /// them itself (Servo).
    SiteNotification {
        title: String,
        body: String,
    },
}
