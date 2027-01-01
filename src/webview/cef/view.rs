//! A page of CEF's in a child window of the browser's.
//!
//! [`ContentView`] is made at once; CEF makes its browser a moment later
//! (`on_after_created`). What is asked of the view before then is kept and
//! done when the browser is there. Everything the page does is reported
//! through [`ViewEvent`]s; downloads go only where the browser says, with
//! no dialog of the engine's.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
};

use cef::*;

use crate::browser::layout::Rect;
use crate::downloads::DownloadTarget;

/// A rectangle in physical pixels of the parent window, as CEF takes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Pixels {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Pixels {
    /// A rectangle of the layout's (in DIPs) at `scale` pixels per DIP.
    pub fn from_layout(rect: Rect, scale: f64) -> Pixels {
        if !scale.is_finite() || scale <= 0.0 {
            return Pixels::default();
        }
        let x = (rect.x * scale).round() as i32;
        let y = (rect.y * scale).round() as i32;
        Pixels {
            x,
            y,
            width: ((rect.x + rect.width.max(0.0)) * scale).round() as i32 - x,
            height: ((rect.y + rect.height.max(0.0)) * scale).round() as i32 - y,
        }
    }
}

/// What a page reports.
#[derive(Debug, Clone, PartialEq)]
pub enum ViewEvent {
    /// CEF made the browser.
    Created,
    /// The page could not be made (its context could not be set up).
    CreateFailed(String),
    /// A frame's `window.ipc.postMessage`. `source_url` is the frame's
    /// address as the browser process knows it, not what the page says.
    Ipc {
        source_url: String,
        main_frame: bool,
        body: String,
    },
    Address(String),
    /// The main frame began to show a new document at this address.
    Committed(String),
    Title(String),
    Loading {
        loading: bool,
        can_go_back: bool,
        can_go_forward: bool,
    },
    /// The main frame finished loading with this HTTP status.
    Loaded(i32),
    /// The main frame did not load.
    LoadFailed {
        code: i32,
        text: String,
        url: String,
    },
    /// The page asked for a new window: the browser opens it as it likes.
    NewWindow {
        url: String,
        user_gesture: bool,
        mode: crate::webview::events::OpenMode,
    },
    /// Where is this download to be saved? (The browser asks the user.)
    DownloadAsk {
        request: u64,
        url: String,
        suggested_name: String,
    },
    /// A download the browser did not let go anywhere.
    DownloadRefused {
        url: String,
    },
    Download(DownloadState),
    /// The engine withdrew an unanswered permission prompt.
    PermissionGone {
        id: u64,
    },
    /// The page wants a permission (camera, microphone, location,
    /// notifications...): answered with [`ContentView::resolve_permission`].
    Permission {
        id: u64,
        top_origin: Option<String>,
        origin: String,
        kind: &'static str,
    },
    /// `alert`, `confirm`, `prompt` or "leave this page?": answered with
    /// [`ContentView::answer_dialog`]. Drawn by the browser, never the engine.
    Dialog {
        id: u64,
        kind: DialogKind,
        origin: String,
        message: String,
        default_text: String,
    },
    /// The icons the page names for itself (`<link rel=icon>`, or the
    /// site's `/favicon.ico`), best first.
    FaviconUrls(Vec<String>),
    /// The engine took back a dialog not yet answered (the page went on):
    /// the browser takes away its question.
    DialogGone {
        id: u64,
    },
    /// A login not yet given that the page no longer waits for (it went
    /// elsewhere): the browser takes away its question.
    LoginGone {
        id: u64,
    },
    /// A right click: the browser shows its own menu (CEF's is never shown).
    ContextMenu(MenuTarget),
    /// The page asks for files: answered with [`ContentView::choose_files`].
    FileDialog {
        id: u64,
        mode: FileDialogKind,
        title: String,
        default_path: String,
        /// The types the page accepts: (label, "*.png;*.jpg").
        accept: Vec<(String, String)>,
    },
    /// A certificate error: the load was refused (never continued).
    CertificateError {
        url: String,
        code: i32,
    },
    /// The page's renderer process ended.
    RendererGone {
        status: i32,
        code: i32,
        text: String,
    },
    /// A site wants a user name and password (HTTP authentication):
    /// answered with [`ContentView::answer_login`].
    Login {
        id: u64,
        origin: String,
        realm: String,
    },
    /// The address under the pointer (a link), or empty.
    Status(String),
    /// The page went into or out of full screen.
    Fullscreen(bool),
    /// Actual use of audio or video sources, independent of permission prompts.
    MediaCapture(bool),
    /// The page took the keyboard focus.
    Focused,
    /// What a search in the page found (`ContentView::find`).
    FindResult {
        matches: i32,
        active: i32,
        last: bool,
    },
    /// The browser is gone: the view may be dropped.
    Closed,
}

/// What is done with the answer of a DevTools method: its JSON result, or
/// the error's.
type DevtoolsDone = Box<dyn FnOnce(Result<String, String>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DialogKind {
    Alert,
    Confirm,
    Prompt,
    BeforeUnload { reload: bool },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FileDialogKind {
    Open,
    OpenMultiple,
    OpenFolder,
    Save,
}

/// What a right click was on.
#[derive(Debug, Default, Clone, PartialEq)]
pub struct MenuTarget {
    /// In pixels of the view.
    pub x: i32,
    pub y: i32,
    pub page_url: String,
    pub link_url: String,
    pub source_url: String,
    pub edit_flags: i32,
    pub image_serial: Option<u64>,
    pub image_actions: crate::browser::context_menu::ImageActions,
    pub selection: String,
    pub editable: bool,
}

/// A navigation about to start, for the browser's policy.
#[derive(Debug, Clone)]
pub struct NavigationRequest {
    pub url: String,
    pub main_frame: bool,
    pub user_gesture: bool,
    pub redirect: bool,
    /// A reload (CEF's `TT_RELOAD`).
    pub reload: bool,
    /// A step through the history (`TT_FORWARD_BACK_FLAG`).
    pub back_forward: bool,
}

/// An editing command for the focused frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditCommand {
    Undo,
    Redo,
    Cut,
    Copy,
    Paste,
    PastePlain,
    Delete,
    SelectAll,
}

fn frame_site(frame: &Frame) -> Option<String> {
    if frame.is_valid() != 1 {
        return None;
    }
    crate::navigation::origin_of(&CefString::from(&frame.url()).to_string())
}

struct MediaSource {
    frame: Frame,
    site: String,
    top: String,
}

impl MediaSource {
    fn current(&self) -> bool {
        frame_site(&self.frame).as_ref() == Some(&self.site)
            && self
                .frame
                .browser()
                .and_then(|b| b.main_frame())
                .and_then(|main| frame_site(&main))
                .as_ref()
                == Some(&self.top)
    }
}

/// A question of the page's that waits for the browser's answer.
enum Waiting {
    Permission(u64, PermissionPromptCallback),
    Media(MediaAccessCallback, u32, MediaSource),
    Dialog(JsdialogCallback),
    Files(FileDialogCallback),
    Login(AuthCallback),
    Download(u32, BeforeDownloadCallback, bool),
}

/// A key pressed in the page, offered to the browser before the page.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyPress {
    /// The Windows virtual-key code.
    pub key_code: i32,
    /// CEF's `EVENTFLAG_*` bits (Shift, Ctrl, Alt...).
    pub modifiers: u32,
    /// The focus is in a field the user types into.
    pub editable: bool,
}

/// The browser's shortcuts: true when the key was the browser's (the page
/// does not get it).
pub type Shortcuts = Box<dyn Fn(&KeyPress) -> bool>;

/// Where a download stands.
#[derive(Debug, Clone, PartialEq)]
pub struct DownloadState {
    pub id: u32,
    pub url: String,
    pub path: PathBuf,
    pub mime: String,
    pub received: i64,
    pub total: i64,
    pub complete: bool,
    pub canceled: bool,
    pub paused: bool,
    /// Why it stopped, when it was interrupted (CEF's reason code).
    pub interrupted: Option<i32>,
}

/// What the browser decides about a download the page started.
#[derive(Debug, PartialEq)]
pub enum DownloadDecision {
    /// Saved at this full path, with no dialog.
    Save(DownloadTarget),
    /// The browser asks the user where first:
    /// [`ViewEvent::DownloadAsk`] comes, answered by
    /// [`ContentView::save_download`].
    Ask,
    /// Not downloaded at all.
    Refuse,
}

/// What the browser can do with a running download.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DownloadControl {
    Pause,
    Resume,
    Cancel,
}

/// A download the page started, offered to the browser.
#[derive(Debug, Clone)]
pub struct DownloadOffer {
    pub image_save: bool,
    pub url: String,
    pub suggested_name: String,
    pub mime_type: String,
}

fn starts_ascii_ci(text: &str, prefix: &str) -> bool {
    text.get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix))
}

fn download_display_url(url: String) -> String {
    if starts_ascii_ci(&url, "data:") {
        "data:".into()
    } else if starts_ascii_ci(&url, "blob:") {
        "blob:".into()
    } else {
        url
    }
}

/// Keep the suggested stem, but never let a redirect or Content-Disposition
/// turn a Save Image operation into a suggested executable or shell shortcut.
fn image_filename(suggested: &str, mime: &str) -> String {
    let name = crate::downloads::sanitize_filename(suggested);
    let mime = mime
        .split(';')
        .next()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let (stem, suggested_ext) = name
        .rsplit_once('.')
        .map_or((name.as_str(), ""), |(stem, ext)| (stem, ext));
    let extension = match mime.as_str() {
        "image/jpeg" | "image/jpg" => "jpg",
        "image/png" | "image/apng" => "png",
        "image/webp" => "webp",
        "image/gif" => "gif",
        "image/avif" => "avif",
        "image/bmp" => "bmp",
        "image/svg+xml" => "svg",
        "image/tiff" => "tif",
        "image/x-icon" | "image/vnd.microsoft.icon" => "ico",
        "image/jxl" => "jxl",
        // Keep a known safe image extension when a CDN serves generic/empty MIME.
        "" | "application/octet-stream" => match suggested_ext.to_ascii_lowercase().as_str() {
            "jpg" | "jpeg" => "jpg",
            "png" => "png",
            "webp" => "webp",
            "gif" => "gif",
            "avif" => "avif",
            "bmp" => "bmp",
            "svg" => "svg",
            "tif" | "tiff" => "tif",
            "ico" => "ico",
            "jxl" => "jxl",
            _ => "bin",
        },
        _ => "bin",
    };
    let stem = if stem == "download" || stem.is_empty() {
        "image"
    } else {
        stem
    };
    crate::downloads::sanitize_filename(&format!("{stem}.{extension}"))
}

/// What becomes of a download the page started.
pub type DownloadPath = Box<dyn Fn(&DownloadOffer) -> DownloadDecision>;

/// Configuration supplied by the host to adopt a user-initiated `window.open()`
/// popup directly as a child browser so `window.opener` and `postMessage` work.
pub struct AdoptedPopup {
    pub view: ContentView,
    pub parent: isize,
    pub bounds: Pixels,
    pub options: Options,
}

/// Optional host hook called inside `on_before_popup` for eligible web popups.
pub type AdoptPopup = Box<dyn Fn(&str, crate::webview::events::OpenMode) -> Option<AdoptedPopup>>;

/// The browser's part: where events go and where downloads are saved.
pub struct Owner {
    pub events: Box<dyn Fn(ViewEvent)>,
    /// The full path to save a download at, or `None` to refuse it.
    pub download_path: DownloadPath,
    /// Whether a navigation may go ahead; refused ones are not started.
    pub navigation: NavigationPolicy,
    pub shortcuts: Shortcuts,
    /// The policy of the network thread: the content filter.
    pub net: Arc<NetPolicy>,
    /// Optional hook to adopt user-initiated `window.open()` popups as child tabs.
    pub adopt_popup: Option<AdoptPopup>,
}

/// A request the content filter stopped (reported from CEF's IO thread).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockedRequest {
    pub url: String,
    pub page_host: String,
}

/// What reports a blocked request; called on CEF's IO thread.
pub type BlockedReport = Box<dyn Fn(BlockedRequest) + Send + Sync>;

/// The part of the browser's policy that runs on CEF's IO thread: only
/// things that may be shared between threads.
#[derive(Default)]
pub struct NetPolicy {
    /// The content filter (ads and trackers), if blocking applies here.
    pub filter: Option<Arc<crate::privacy::FilterShared>>,
    pub blocked: Option<BlockedReport>,
    /// One coherent snapshot belonging to the active main-frame request.
    pub main: crate::webview::main_response::MainResponse,
    /// The credentials the page answers the browser's proxy with (the
    /// gateway's front door: its context and this run's secret).
    pub proxy_login: Option<(String, String)>,
    /// Every network request of the page is refused (it belongs to a route
    /// CEF cannot take: nothing of it may go any other way).
    pub refuse_network: bool,
}

/// The lowercase host of an address, borrowing directly from `url` for the
/// common canonical HTTP(S)/WS(S)/FTP domain case and falling back to full
/// WHATWG URL parsing for IP literals, credentials, non-ASCII/IDN, or unusual
/// syntax.
fn host_of(url: &str) -> Option<std::borrow::Cow<'_, str>> {
    let rest = ["https://", "http://", "wss://", "ws://", "ftp://"]
        .iter()
        .find_map(|prefix| {
            let head = url.get(..prefix.len())?;
            head.eq_ignore_ascii_case(prefix)
                .then(|| &url[prefix.len()..])
        });
    if let Some(rest) = rest {
        let end = rest
            .bytes()
            .position(|b| matches!(b, b'/' | b'?' | b'#'))
            .unwrap_or(rest.len());
        let authority = &rest[..end];
        if !authority.is_empty()
            && authority
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-' | b':' | b'_'))
        {
            let host = match authority.split_once(':') {
                Some((h, port)) => (!port.is_empty()
                    && port.bytes().all(|b| b.is_ascii_digit())
                    && port.parse::<u16>().is_ok())
                .then_some(h),
                None => Some(authority),
            };
            if let Some(host) = host.filter(|h| !h.is_empty()) {
                let last_label = host.trim_end_matches('.').rsplit('.').next().unwrap_or("");
                let domain_like = !last_label.is_empty()
                    && last_label.as_bytes()[0].is_ascii_alphabetic()
                    && !host.contains("..")
                    && !host
                        .as_bytes()
                        .windows(4)
                        .any(|w| w.eq_ignore_ascii_case(b"xn--"));
                if domain_like {
                    return if host.bytes().any(|b| b.is_ascii_uppercase()) {
                        Some(std::borrow::Cow::Owned(host.to_ascii_lowercase()))
                    } else {
                        Some(std::borrow::Cow::Borrowed(host))
                    };
                }
            }
        }
    }
    url::Url::parse(url).ok().and_then(|url| {
        url.host_str()
            .map(|host| std::borrow::Cow::Owned(host.to_ascii_lowercase()))
    })
}

impl NetPolicy {
    pub fn filter_enabled(&self) -> bool {
        self.filter.as_ref().is_some_and(|f| f.is_enabled())
    }

    fn check_block(&self, url: &str, page_url: &str, kind: Kind) -> Option<String> {
        if kind == Kind::Document {
            return None;
        }
        let filter = self.filter.as_ref().filter(|f| f.is_enabled())?;
        let host = host_of(url)?;
        let page_host = host_of(page_url);
        let page_host_ref = page_host.as_deref().unwrap_or(host.as_ref());
        if !filter.protects(page_host_ref) {
            return None;
        }
        filter
            .current()
            .should_block_url(url, &host, page_url, page_host_ref, kind)
            .then(|| page_host_ref.to_owned())
    }

    /// The effective top-level page URL for content filtering: uses the
    /// request's `first_party_for_cookies` when present, falling back to the
    /// tab's recorded main URL for sandboxed/opaque frames so per-site shield
    /// exceptions still apply to them.
    fn effective_page_url<'a>(&self, first_party: &'a str) -> std::borrow::Cow<'a, str> {
        if !first_party.is_empty() {
            return std::borrow::Cow::Borrowed(first_party);
        }
        std::borrow::Cow::Owned(self.main.url())
    }

    /// Whether a request is stopped. The page a tab opens never is: the user
    /// asked for it.
    pub fn blocks(&self, url: &str, page_url: &str, kind: Kind) -> bool {
        let Some(page_host) = self.check_block(url, page_url, kind) else {
            return false;
        };
        if let Some(report) = &self.blocked {
            report(BlockedRequest {
                url: url.to_string(),
                page_host,
            });
        }
        true
    }

    /// The script that hides what the filter lists hide on the page at
    /// `url`, if there is anything to hide and blocking applies there.
    fn cosmetic_script(&self, url: &str, top_url: Option<&str>) -> Option<String> {
        let filter = self.filter.as_ref().filter(|f| f.is_enabled())?;
        if !url.starts_with("http://") && !url.starts_with("https://") {
            return None;
        }
        // A site exception applies to its embedded documents too. Otherwise
        // a payment or sign-in frame can remain hidden with the shield off.
        if let Some(top) = top_url {
            if !filter.protects(&host_of(top)?) {
                return None;
            }
        }
        let host = host_of(url)?;
        if !filter.protects(&host) {
            return None;
        }
        let css = filter.current().cosmetic_style(&host);
        (!css.is_empty()).then(|| crate::privacy::cosmetic::style_script(&css))
    }

    /// [`NetPolicy::blocks`] without telling anyone.
    #[allow(dead_code)]
    pub fn would_block(&self, url: &str, page_url: &str, kind: Kind) -> bool {
        self.check_block(url, page_url, kind).is_some()
    }
}

use crate::privacy::netrules::Kind;

/// What the filter lists call a kind of request CEF makes.
fn kind_of_resource(kind: ResourceType) -> Kind {
    if kind == ResourceType::MAIN_FRAME || kind == ResourceType::NAVIGATION_PRELOAD_MAIN_FRAME {
        Kind::Document
    } else if kind == ResourceType::SUB_FRAME || kind == ResourceType::NAVIGATION_PRELOAD_SUB_FRAME
    {
        Kind::Subdocument
    } else if kind == ResourceType::STYLESHEET {
        Kind::Stylesheet
    } else if kind == ResourceType::SCRIPT
        || kind == ResourceType::WORKER
        || kind == ResourceType::SHARED_WORKER
        || kind == ResourceType::SERVICE_WORKER
    {
        Kind::Script
    } else if kind == ResourceType::IMAGE || kind == ResourceType::FAVICON {
        Kind::Image
    } else if kind == ResourceType::FONT_RESOURCE {
        Kind::Font
    } else if kind == ResourceType::OBJECT || kind == ResourceType::PLUGIN_RESOURCE {
        Kind::Object
    } else if kind == ResourceType::MEDIA {
        Kind::Media
    } else if kind == ResourceType::XHR {
        Kind::Xhr
    } else if kind == ResourceType::PING || kind == ResourceType::CSP_REPORT {
        Kind::Ping
    } else {
        Kind::Other
    }
}

/// The browser's navigation policy.
pub type NavigationPolicy = Box<dyn Fn(&NavigationRequest) -> bool>;

#[derive(Default)]
struct Pending {
    url: Option<String>,
    scripts: Vec<String>,
    /// Scripts for every frame of the page, the embedded ones too.
    frame_scripts: Vec<String>,
    bounds: Option<Pixels>,
    visible: Option<bool>,
    focus: bool,
    close: bool,
}

/// What is done with a script's result (JSON; empty when it threw).
type EvalDone = Box<dyn FnOnce(String)>;

const PENDING_CALLBACK_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(30);
const MAX_PENDING_CALLBACKS: usize = 128;

/// Removes expired pending callbacks (and oldest entries if still at capacity),
/// returning them to be invoked after releasing the `RefCell` borrow.
fn drain_stale_callbacks<T>(
    map: &mut HashMap<i32, (T, std::time::Instant)>,
    now: std::time::Instant,
    timeout: std::time::Duration,
    max_entries: usize,
) -> Vec<T> {
    let expired_ids: Vec<i32> = map
        .iter()
        .filter(|(_, (_, created))| now.saturating_duration_since(*created) >= timeout)
        .map(|(&id, _)| id)
        .collect();
    let mut drained = Vec::with_capacity(expired_ids.len());
    for id in expired_ids {
        if let Some((done, _)) = map.remove(&id) {
            drained.push(done);
        }
    }
    if map.len() >= max_entries {
        let mut remaining: Vec<(i32, std::time::Instant)> = map
            .iter()
            .map(|(&id, (_, created))| (id, *created))
            .collect();
        remaining.sort_by_key(|(_, created)| *created);
        let target = max_entries.saturating_sub(1);
        let drop_count = remaining.len().saturating_sub(target);
        for (id, _) in remaining.into_iter().take(drop_count) {
            if let Some((done, _)) = map.remove(&id) {
                drained.push(done);
            }
        }
    }
    drained
}

/// Destroying a child window alone does not mean the user closed its tab.
/// The host can also drop a view to reclaim memory or move a tab.
#[derive(Clone, Copy, PartialEq, Eq)]
enum CloseSource {
    Host,
    Page,
}

// Limit pending URL storage while CEF resolves the response headers.
const MAX_PENDING_IMAGE_SAVES: usize = 4;

fn blob_download_allowed(source: &str, frame_url: &str) -> bool {
    if !starts_ascii_ci(source, "blob:") {
        return true;
    }
    let Ok(frame) = url::Url::parse(frame_url) else {
        return false;
    };
    if starts_ascii_ci(source, "blob:null/") {
        return matches!(frame.origin(), url::Origin::Opaque(_));
    }
    url::Url::parse(source).is_ok_and(|blob| blob.origin() == frame.origin())
}

// Only one native menu can be pending per browser. The serial prevents
// a late dismissal from cancelling the next menu in the same frame.
struct ImageMenu {
    serial: u64,
    frame: Frame,
    frame_url: String,
    callback: Option<RunContextMenuCallback>,
    native_save: bool,
    actions: crate::browser::context_menu::ImageActions,
}

struct ImageSave {
    serial: u64,
    source: String,
    failed: Box<dyn FnOnce()>,
}

fn take_image_save(saves: &mut Vec<ImageSave>, original: &str, url: &str) -> bool {
    let source = if original.is_empty() { url } else { original };
    let source = source.split('#').next().unwrap_or_default();
    if let Some(index) = saves.iter().position(|save| save.source == source) {
        saves.remove(index);
        return true;
    }
    false
}

struct Shared {
    owner: Owner,
    image_menu: RefCell<Option<ImageMenu>>,
    image_saves: RefCell<Vec<ImageSave>>,
    evals: RefCell<HashMap<i32, (EvalDone, std::time::Instant)>>,
    waiting: RefCell<HashMap<u64, Waiting>>,
    /// What controls each running download (its latest callback).
    downloads: RefCell<HashMap<u32, DownloadItemCallback>>,
    download_targets: RefCell<HashMap<u32, DownloadTarget>>,
    devtools: RefCell<HashMap<i32, (DevtoolsDone, std::time::Instant)>>,
    next_devtools: Cell<i32>,
    /// Held while DevTools answers are wanted.
    devtools_observer: RefCell<Option<Registration>>,
    next_waiting: Cell<u64>,
    next_eval: Cell<i32>,
    find_serial: Cell<u64>,
    browser: RefCell<Option<Browser>>,
    /// CEF still uses its platform delegate after OnAfterCreated returns.
    /// Commands that can tear it down wait for the next UI task.
    /// Whether the browser has closed (`on_before_close` ran), preventing
    /// stale clones from queueing commands onto `pending` forever.
    closed: Cell<bool>,
    commands_ready: Cell<bool>,
    close_source: Cell<Option<CloseSource>>,
    pending: RefCell<Pending>,
    /// Whether the page is to be seen, as last asked (`apply`).
    visible: Cell<bool>,
    placed: Cell<Option<Pixels>>,
    shown: Cell<Option<bool>>,
    /// Whether the page is loading, as the engine last said: counted while
    /// so (`cef::page_loading`).
    loading: Cell<bool>,
}

impl Shared {
    fn cancel_image_menu(&self) {
        let pending = self.image_menu.borrow_mut().take();
        if let Some(callback) = pending.and_then(|m| m.callback) {
            callback.cancel();
        }
    }

    fn image_save_requested(&self, item: &DownloadItem, url: &str) -> bool {
        let mut saves = self.image_saves.borrow_mut();
        if saves.is_empty() {
            return false;
        }
        let original = CefString::from(&item.original_url()).to_string();
        // Prefer the initiating URL. A redirect to a second pending image
        // must not consume that image's Save As request.
        take_image_save(&mut saves, &original, url)
    }

    fn fail_image_save(&self, serial: u64) {
        let pending = {
            let mut saves = self.image_saves.borrow_mut();
            let Some(index) = saves.iter().position(|save| save.serial == serial) else {
                return;
            };
            saves.remove(index)
        };
        (pending.failed)();
    }

    fn fail_all_image_saves(&self) {
        let saves = std::mem::take(&mut *self.image_saves.borrow_mut());
        for save in saves {
            (save.failed)();
        }
    }

    fn download_path(&self, id: u32) -> Option<PathBuf> {
        self.download_targets
            .borrow()
            .get(&id)
            .map(|target| target.path().to_owned())
    }

    fn send(&self, event: ViewEvent) {
        // Download notifications can outlive a tab. No other late event
        // should mutate the UI once the final close has been delivered.
        if !self.closed.get() || matches!(event, ViewEvent::Closed | ViewEvent::Download(_)) {
            (self.owner.events)(event);
        }
    }

    /// Keeps a question for the browser's answer; its id.
    fn wait(&self, waiting: Waiting) -> u64 {
        let id = self.next_waiting.get();
        self.next_waiting.set(id.wrapping_add(1).max(1));
        self.waiting.borrow_mut().insert(id, waiting);
        id
    }

    /// Every eval still waiting receives an empty string (the page or renderer
    /// is gone).
    fn drain_evals(&self) {
        let calls = std::mem::take(&mut *self.evals.borrow_mut());
        for (done, _) in calls.into_values() {
            done(String::new());
        }
    }

    fn fail_devtools(&self, reason: &str) {
        let calls = std::mem::take(&mut *self.devtools.borrow_mut());
        for (done, _) in calls.into_values() {
            done(Err(reason.into()));
        }
    }

    /// Every question still open is answered "no" (the page is going).
    fn refuse_all(&self) {
        let open = std::mem::take(&mut *self.waiting.borrow_mut());
        for waiting in open.into_values() {
            refuse(waiting);
        }
    }
}

fn refuse(waiting: Waiting) {
    match waiting {
        Waiting::Permission(_, callback) => callback.cont(PermissionRequestResult::DENY),
        Waiting::Media(callback, _, _) => callback.cancel(),
        Waiting::Dialog(callback) => callback.cont(0, None),
        Waiting::Files(callback) => callback.cancel(),
        Waiting::Login(callback) => callback.cancel(),
        // Not continued: CEF drops the download.
        Waiting::Download(..) => {}
    }
}

fn text(value: Option<&CefString>) -> String {
    value.map(|value| value.to_string()).unwrap_or_default()
}

/// Chromium's Windows download target must use native separators, even
/// when the selected directory came from a command line with forward slashes.
fn download_target(path: &std::path::Path) -> CefString {
    CefString::from(path.to_string_lossy().replace('/', "\\").as_str())
}

thread_local! {
    /// The pages of this process by CEF's browser id, for what CEF asks on
    /// other threads and the main thread answers (a site's login).
    static PAGES: RefCell<HashMap<i32, std::rc::Weak<Shared>>> = RefCell::default();
    static HELD_MANAGER: RefCell<Option<ContentView>> = const { RefCell::new(None) };
}

// Chromium can cancel every transfer with USER_SHUTDOWN when its last
// Chrome window closes. Alloy tabs do not count as Chrome windows. Hold
// at most one hidden manager, including the gap before the first progress
// event, while a destination is reserved or a file dialog is outstanding.
fn transfers_pending() -> bool {
    PAGES.with_borrow(|pages| {
        pages
            .values()
            .filter_map(std::rc::Weak::upgrade)
            .any(|page| {
                !page.download_targets.borrow().is_empty()
                    || !page.downloads.borrow().is_empty()
                    || page
                        .waiting
                        .borrow()
                        .values()
                        .any(|w| matches!(w, Waiting::Download(..)))
            })
    })
}

pub(super) fn retire_manager(view: ContentView) {
    if transfers_pending() {
        let previous = HELD_MANAGER.with_borrow_mut(|held| held.replace(view));
        if let Some(previous) = previous {
            previous.close();
        }
    } else {
        view.close();
    }
}

/// Whether a Chromium download interrupt reason is terminal/non-resumable so
/// the held manager window and download callbacks can be released.
/// Network/server errors (20..=23, 30..=39) are kept resumable so cut-short
/// downloads can continue in place (see `cut_short_download_can_be_resumed`).
fn is_terminal_interrupt(reason: i32) -> bool {
    matches!(reason, 1..=3 | 5..=7 | 11..=15 | 24 | 40 | 50)
}

fn revisit_manager() {
    if HELD_MANAGER.with_borrow(Option::is_some) {
        // Never close from inside a CEF callback. Recheck in case another
        // download has started by the time the task runs.
        super::on_main_thread(|| {
            if !transfers_pending() {
                close_held_manager();
            }
        });
    }
}

pub(super) fn close_held_manager() {
    if let Some(view) = HELD_MANAGER.with_borrow_mut(Option::take) {
        view.close();
    }
}

/// Whether CEF's frame is the page's own (not one of its iframes).
fn is_main(frame: Option<&mut Frame>) -> bool {
    frame.is_some_and(|frame| frame.is_main() == 1)
}

wrap_display_handler! {
    struct Display {
        shared: Rc<Shared>,
    }

    impl DisplayHandler {
        fn on_address_change(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            url: Option<&CefString>,
        ) {
            if is_main(frame) {
                self.shared.send(ViewEvent::Address(text(url)));
            }
        }

        fn on_title_change(&self, _browser: Option<&mut Browser>, title: Option<&CefString>) {
            self.shared.send(ViewEvent::Title(text(title)));
        }

        fn on_status_message(&self, _browser: Option<&mut Browser>, value: Option<&CefString>) {
            self.shared.send(ViewEvent::Status(text(value)));
        }

        fn on_media_access_change(
            &self,
            _browser: Option<&mut Browser>,
            video: ::std::os::raw::c_int,
            audio: ::std::os::raw::c_int,
        ) {
            self.shared.send(ViewEvent::MediaCapture(video != 0 || audio != 0));
        }

        fn on_fullscreen_mode_change(
            &self,
            _browser: Option<&mut Browser>,
            fullscreen: ::std::os::raw::c_int,
        ) {
            self.shared.send(ViewEvent::Fullscreen(fullscreen == 1));
        }

        fn on_favicon_urlchange(
            &self,
            _browser: Option<&mut Browser>,
            icon_urls: Option<&mut CefStringList>,
        ) {
            if self.shared.closed.get() || self.shared.close_source.get().is_some() {
                return;
            }
            let urls: Vec<String> = icon_urls
                .map(|list| list.clone().into_iter().collect())
                .unwrap_or_default();
            self.shared.send(ViewEvent::FaviconUrls(urls));
        }
    }
}

/// What becomes of an icon fetched for the page (PNG bytes, or nothing).
type IconDone = Rc<RefCell<Option<Box<dyn FnOnce(i32, Option<Vec<u8>>)>>>>;

wrap_download_image_callback! {
    struct IconFetched {
        done: IconDone,
    }

    impl DownloadImageCallback {
        fn on_download_image_finished(
            &self,
            _image_url: Option<&CefString>,
            http_status_code: ::std::os::raw::c_int,
            image: Option<&mut Image>,
        ) {
            let png = image.and_then(|image| {
                let (mut width, mut height) = (0, 0);
                let bytes = image.as_png(1.0, 1, Some(&mut width), Some(&mut height))?;
                let size = bytes.size();
                if !(1..=crate::webview::icons::MAX_ICON_BYTES).contains(&size) {
                    return None;
                }
                let mut buffer = vec![0u8; size];
                (bytes.data(Some(&mut buffer), 0) == size).then_some(buffer)
            });
            if let Some(done) = self.done.borrow_mut().take() {
                done(http_status_code, png);
            }
        }
    }
}

wrap_load_handler! {
    struct Load {
        shared: Rc<Shared>,
    }

    impl LoadHandler {
        fn on_loading_state_change(
            &self,
            _browser: Option<&mut Browser>,
            is_loading: ::std::os::raw::c_int,
            can_go_back: ::std::os::raw::c_int,
            can_go_forward: ::std::os::raw::c_int,
        ) {
            if self.shared.closed.get() { return; }
            let loading = is_loading == 1;
            if self.shared.loading.replace(loading) != loading {
                super::page_loading(loading);
            }
            self.shared.send(ViewEvent::Loading {
                loading: is_loading == 1,
                can_go_back: can_go_back == 1,
                can_go_forward: can_go_forward == 1,
            });
        }

        fn on_load_start(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            _transition_type: TransitionType,
        ) {
            if frame.as_deref().is_some_and(|frame| frame.is_main() == 1) {
                self.shared.cancel_image_menu();
                self.shared.find_serial.set(self.shared.find_serial.get().wrapping_add(1));
            }
            // What the filter lists hide of this site's pages, in every
            // frame, as its document starts.
            if let Some(frame) = frame.as_deref().filter(|_| self.shared.owner.net.filter_enabled()) {
                let url = CefString::from(&frame.url()).to_string();
                let top = if frame.is_main() == 1 {
                    None
                } else {
                    let Some(main) = browser.and_then(|b| b.main_frame()) else {
                        return;
                    };
                    Some(CefString::from(&main.url()).to_string())
                };
                if let Some(script) = self.shared.owner.net.cosmetic_script(&url, top.as_deref()) {
                    frame.execute_java_script(Some(&CefString::from(script.as_str())), None, 0);
                }
            }
            let Some(frame) = frame.filter(|frame| frame.is_main() == 1) else {
                return;
            };
            // A document comes, so the request a login was asked for is over
            // (a login answered first is no longer waiting): the question
            // goes. Taken back only now - refused while the page was being
            // left, it would end that request with its own answer instead.
            let logins: Vec<u64> = self
                .shared
                .waiting
                .borrow()
                .iter()
                .filter(|(_, waiting)| matches!(waiting, Waiting::Login(_)))
                .map(|(id, _)| *id)
                .collect();
            for id in logins {
                let waiting = self.shared.waiting.borrow_mut().remove(&id);
                if let Some(waiting) = waiting {
                    refuse(waiting);
                    self.shared.send(ViewEvent::LoginGone { id });
                }
            }
            self.shared
                .send(ViewEvent::Committed(CefString::from(&frame.url()).to_string()));
        }

        fn on_load_end(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            http_status_code: ::std::os::raw::c_int,
        ) {
            if is_main(frame) {
                // Should CEF have shown a page that is to be hidden (a page
                // of Chrome's runtime is shown when it is made), it goes.
                if !self.shared.visible.get() {
                    if let Some(host) = browser.as_ref().and_then(|browser| browser.host()) {
                        show(&host, false);
                    }
                }
                self.shared.send(ViewEvent::Loaded(http_status_code));
            }
        }

        fn on_load_error(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            error_code: Errorcode,
            error_text: Option<&CefString>,
            failed_url: Option<&CefString>,
        ) {
            if is_main(frame) {
                self.shared.send(ViewEvent::LoadFailed {
                    code: error_code.get_raw(),
                    text: text(error_text),
                    url: text(failed_url),
                });
            }
        }
    }
}

fn open_mode_of(disposition: WindowOpenDisposition) -> crate::webview::events::OpenMode {
    if disposition == WindowOpenDisposition::NEW_BACKGROUND_TAB {
        crate::webview::events::OpenMode::Background
    } else if disposition == WindowOpenDisposition::NEW_WINDOW {
        crate::webview::events::OpenMode::NewWindow
    } else {
        crate::webview::events::OpenMode::Foreground
    }
}

/// Whether a CEF `on_before_popup` request is eligible to be adopted directly
/// as a child browser preserving `window.opener` and `postMessage`.
fn can_adopt_popup(
    url: &str,
    mode: crate::webview::events::OpenMode,
    user_gesture: bool,
    no_javascript_access: bool,
) -> bool {
    user_gesture
        && !no_javascript_access
        && mode != crate::webview::events::OpenMode::NewWindow
        && (url.is_empty() || url == "about:blank" || crate::navigation::is_web_url(url))
}

wrap_life_span_handler! {
    struct LifeSpan {
        shared: Rc<Shared>,
    }

    impl LifeSpanHandler {
        #[allow(clippy::too_many_arguments)]
        fn on_before_popup(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _popup_id: ::std::os::raw::c_int,
            target_url: Option<&CefString>,
            _target_frame_name: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
            _popup_features: Option<&PopupFeatures>,
            window_info: Option<&mut WindowInfo>,
            client: Option<&mut Option<Client>>,
            settings: Option<&mut BrowserSettings>,
            extra_info: Option<&mut Option<DictionaryValue>>,
            no_javascript_access: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let url = text(target_url);
            let mode = open_mode_of(target_disposition);
            let no_js = no_javascript_access.as_deref().copied().unwrap_or(0) != 0;
            if can_adopt_popup(&url, mode, user_gesture == 1, no_js) {
                if let (Some(adopt), Some(win_info), Some(client_slot)) = (
                    self.shared.owner.adopt_popup.as_ref(),
                    window_info,
                    client,
                ) {
                    if let Some(adopted) = adopt(&url, mode) {
                        *win_info = adopted.options.child_window(adopted.parent, adopted.bounds);
                        if let Some(browser_settings) = settings {
                            let (r, g, b, a) = adopted.options.background;
                            browser_settings.background_color = u32::from_be_bytes([a, r, g, b]);
                        }
                        if let Some(extra_slot) = extra_info {
                            *extra_slot = document_scripts(&adopted.options);
                        }
                        let made = adopted.view.shared;
                        *client_slot = Some(ViewClient::new(made.clone(), LifeSpan::new(made)));
                        return 0;
                    }
                }
            }
            // No window of the engine's: the browser opens the page itself.
            self.shared.send(ViewEvent::NewWindow {
                url,
                user_gesture: user_gesture == 1,
                mode,
            });
            1
        }

        fn on_after_created(&self, browser: Option<&mut Browser>) {
            let Some(browser) = browser else {
                return;
            };
            if let Some(host) = browser.host() {
                // Made without taking the keyboard: from now on it is a
                // page like any other, which a click activates.
                allow_activation(&host);
                if !self.shared.visible.get() {
                    host.was_hidden(1);
                }
            }
            *self.shared.browser.borrow_mut() = Some(browser.clone());
            PAGES.with_borrow_mut(|pages| {
                pages.insert(browser.identifier(), Rc::downgrade(&self.shared))
            });
            super::browser_made();
            self.shared.send(ViewEvent::Created);
            let id = browser.identifier();
            super::on_main_thread(move || {
                let shared = PAGES.with_borrow(|pages| pages.get(&id).and_then(std::rc::Weak::upgrade));
                if let Some(shared) = shared {
                    shared.commands_ready.set(true);
                    let pending = std::mem::take(&mut *shared.pending.borrow_mut());
                    apply(&shared, pending);
                }
            });
        }

        fn do_close(&self, browser: Option<&mut Browser>) -> ::std::os::raw::c_int {
            // DestroyWindow can synchronously reach on_before_close.
            if self.shared.close_source.get().is_none() {
                self.shared.close_source.set(Some(CloseSource::Page));
            }
            // A page closes, not the browser's window: its own child window
            // is taken down here, and CEF goes on to `on_before_close`
            // (returning 0 would send WM_CLOSE to the browser's window).
            if let Some(host) = browser.and_then(|browser| browser.host()) {
                use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::DestroyWindow};
                let handle = host.window_handle();
                // SAFETY: CEF's child window of this browser, on the thread
                // that made it (CEF's UI thread is the browser's main one).
                unsafe {
                    let _ = DestroyWindow(HWND(handle.0.cast()));
                }
            }
            1
        }

        fn on_before_close(&self, browser: Option<&mut Browser>) {
            self.shared.closed.set(true);
            self.shared.cancel_image_menu();
            self.shared.fail_all_image_saves();
            self.shared.commands_ready.set(false);
            if let Some(browser) = browser {
                PAGES.with_borrow_mut(|pages| pages.remove(&browser.identifier()));
            }
            if self.shared.browser.borrow_mut().take().is_some() {
                super::browser_gone();
            }
            if self.shared.loading.replace(false) {
                super::page_loading(false);
            }
            self.shared.refuse_all();
            revisit_manager();
            self.shared.devtools_observer.borrow_mut().take();
            self.shared.fail_devtools("the page closed");
            // Scripts and any queued commands still waiting are dropped on close.
            self.shared.drain_evals();
            *self.shared.pending.borrow_mut() = Pending::default();
            self.shared.placed.set(None);
            self.shared.shown.set(None);
            self.shared.send(ViewEvent::Closed);
        }
    }
}

wrap_download_handler! {
    struct Downloads {
        shared: Rc<Shared>,
    }

    impl DownloadHandler {
        fn can_download(
            &self,
            _browser: Option<&mut Browser>,
            _url: Option<&CefString>,
            _request_method: Option<&CefString>,
        ) -> ::std::os::raw::c_int {
            1
        }

        fn on_before_download(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            suggested_name: Option<&CefString>,
            callback: Option<&mut BeforeDownloadCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(item) = download_item else {
                return 0;
            };
            // Chromium can request the destination again for the same item
            // on each network retry. Reuse its reservation unless a file
            // appeared there. Drop the borrow before re-entering CEF.
            let previous = self.shared.download_path(item.id());
            if let Some(target) = previous.as_ref() {
                if std::fs::symlink_metadata(target).is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound) {
                    if let Some(callback) = callback {
                        callback.cont(Some(&download_target(target)), 0);
                    }
                    return 1;
                }
            }
            let url = CefString::from(&item.url()).to_string();
            let offer = DownloadOffer {
                image_save: self.shared.image_save_requested(item, &url),
                url,
                suggested_name: text(suggested_name),
                mime_type: CefString::from(&item.mime_type()).to_string(),
            };
            match (self.shared.owner.download_path)(&offer) {
                DownloadDecision::Save(path) => {
                    if let Some(callback) = callback {
                        // Saved there, and no dialog of the engine's.
                        let target = download_target(path.path());
                        self.shared.download_targets.borrow_mut().insert(item.id(), path);
                        callback.cont(Some(&target), 0);
                    }
                }
                DownloadDecision::Ask => {
                    if let Some(callback) = callback {
                        let request = self.shared.wait(Waiting::Download(item.id(), callback.clone(), offer.image_save));
                        self.shared.send(ViewEvent::DownloadAsk {
                            request,
                            url: offer.url,
                            suggested_name: if offer.image_save {
                                image_filename(&offer.suggested_name, &offer.mime_type)
                            } else {
                                offer.suggested_name
                            },
                        });
                    }
                }
                // Not continued: CEF drops the download.
                DownloadDecision::Refuse => {
                    self.shared.send(ViewEvent::DownloadRefused { url: offer.url })
                }
            }
            1
        }

        fn on_download_updated(
            &self,
            _browser: Option<&mut Browser>,
            download_item: Option<&mut DownloadItem>,
            callback: Option<&mut DownloadItemCallback>,
        ) {
            let Some(item) = download_item else {
                return;
            };
            let id = item.id();
            let complete = item.is_complete() == 1;
            let canceled = item.is_canceled() == 1;
            let interrupted = item.is_interrupted() == 1;
            let path = CefString::from(&item.full_path()).to_string();
            let reason: sys::cef_download_interrupt_reason_t = item.interrupt_reason().into();
            if interrupted || canceled {
                tracing::debug!(
                    download = id,
                    canceled,
                    interrupted,
                    has_path = !path.is_empty(),
                    approved = self.shared.download_targets.borrow().contains_key(&id),
                    received = item.received_bytes(),
                    total = item.total_bytes(),
                    reason = reason as i32,
                    "CEF download stopped"
                );
            }
            let path = if path.is_empty() {
                // An early interruption can precede CEF creating a file.
                // Report it using the destination the browser approved.
                if !(interrupted || canceled) {
                    return;
                }
                let Some(target) = self.shared.download_path(id) else {
                    return;
                };
                target
            } else {
                PathBuf::from(path)
            };
            let terminal_interrupt = interrupted && is_terminal_interrupt(reason as i32);
            if complete || canceled || terminal_interrupt {
                self.shared.download_targets.borrow_mut().remove(&id);
                self.shared.downloads.borrow_mut().remove(&id);
                revisit_manager();
            } else if let Some(callback) = callback {
                self.shared.downloads.borrow_mut().insert(id, callback.clone());
            }
            self.shared.send(ViewEvent::Download(DownloadState {
                id,
                // Never put inline image bytes or a temporary blob token in
                // the downloads database or progress IPC.
                url: download_display_url(CefString::from(&item.url()).to_string()),
                path,
                mime: CefString::from(&item.mime_type()).to_string(),
                received: item.received_bytes(),
                total: item.total_bytes(),
                complete,
                canceled,
                paused: item.is_paused() == 1,
                interrupted: interrupted.then_some(reason as i32),
            }));
        }
    }
}

wrap_permission_handler! {
    struct Permissions {
        shared: Rc<Shared>,
    }

    impl PermissionHandler {
        fn on_request_media_access_permission(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut MediaAccessCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else {
                return 0;
            };
            let Some(kind) = super::permissions::media(requested_permissions) else {
                callback.cancel();
                return 1;
            };
            let origin = text(requesting_origin);
            let top_origin = browser.and_then(|b| b.main_frame()).and_then(|main| frame_site(&main));
            let (Some(frame), Some(site), Some(top)) = (frame, crate::navigation::origin_of(&origin), top_origin.clone()) else {
                callback.cancel();
                return 1;
            };
            let source = MediaSource { frame: frame.clone(), site, top };
            if !source.current() {
                callback.cancel();
                return 1;
            }
            let id = self.shared.wait(Waiting::Media(callback.clone(), requested_permissions, source));
            self.shared.send(ViewEvent::Permission {
                id,
                origin,
                top_origin,
                kind,
            });
            1
        }

        fn on_show_permission_prompt(
            &self,
            browser: Option<&mut Browser>,
            prompt_id: u64,
            requesting_origin: Option<&CefString>,
            requested_permissions: u32,
            callback: Option<&mut PermissionPromptCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else {
                return 0;
            };
            let Some(kind) = super::permissions::prompt(requested_permissions) else {
                callback.cont(PermissionRequestResult::DENY);
                return 1;
            };
            let id = self.shared.wait(Waiting::Permission(prompt_id, callback.clone()));
            self.shared.send(ViewEvent::Permission {
                id,
                origin: text(requesting_origin),
                top_origin: browser.and_then(|b| b.main_frame()).and_then(|main| frame_site(&main)),
                kind,
            });
            1
        }
        fn on_dismiss_permission_prompt(
            &self,
            _browser: Option<&mut Browser>,
            prompt_id: u64,
            _result: PermissionRequestResult,
        ) {
            // CEF also notifies us when we answered the prompt ourselves.
            // In that case resolve_permission already took the callback.
            let request = self.shared.waiting.borrow().iter().find_map(|(&id, waiting)| {
                matches!(waiting, Waiting::Permission(prompt, _) if *prompt == prompt_id)
                    .then_some(id)
            });
            if let Some(id) = request {
                let withdrawn = self.shared.waiting.borrow_mut().remove(&id);
                drop(withdrawn);
                self.shared.send(ViewEvent::PermissionGone { id });
            }
        }
    }
}

wrap_jsdialog_handler! {
    struct Dialogs {
        shared: Rc<Shared>,
    }

    impl JsdialogHandler {
        fn on_jsdialog(
            &self,
            _browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            dialog_type: JsdialogType,
            message_text: Option<&CefString>,
            default_prompt_text: Option<&CefString>,
            callback: Option<&mut JsdialogCallback>,
            _suppress_message: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else {
                return 0;
            };
            let kind = if dialog_type == JsdialogType::CONFIRM {
                DialogKind::Confirm
            } else if dialog_type == JsdialogType::PROMPT {
                DialogKind::Prompt
            } else {
                DialogKind::Alert
            };
            let id = self.shared.wait(Waiting::Dialog(callback.clone()));
            self.shared.send(ViewEvent::Dialog {
                id,
                kind,
                origin: text(origin_url),
                message: text(message_text),
                default_text: text(default_prompt_text),
            });
            1
        }

        fn on_before_unload_dialog(
            &self,
            _browser: Option<&mut Browser>,
            message_text: Option<&CefString>,
            is_reload: ::std::os::raw::c_int,
            callback: Option<&mut JsdialogCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else {
                return 0;
            };
            let id = self.shared.wait(Waiting::Dialog(callback.clone()));
            self.shared.send(ViewEvent::Dialog {
                id,
                kind: DialogKind::BeforeUnload {
                    reload: is_reload == 1,
                },
                origin: String::new(),
                message: text(message_text),
                default_text: String::new(),
            });
            1
        }

        fn on_reset_dialog_state(&self, _browser: Option<&mut Browser>) {
            // The page went on: its open dialogs are answered "no".
            let dialogs: Vec<u64> = self
                .shared
                .waiting
                .borrow()
                .iter()
                .filter(|(_, waiting)| matches!(waiting, Waiting::Dialog(_)))
                .map(|(id, _)| *id)
                .collect();
            for id in dialogs {
                let waiting = self.shared.waiting.borrow_mut().remove(&id);
                if let Some(waiting) = waiting {
                    refuse(waiting);
                    self.shared.send(ViewEvent::DialogGone { id });
                }
            }
        }
    }
}

wrap_context_menu_handler! {
    struct Menus {
        shared: Rc<Shared>,
    }

    impl ContextMenuHandler {
        fn run_context_menu(
            &self,
            browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            params: Option<&mut ContextMenuParams>,
            model: Option<&mut MenuModel>,
            callback: Option<&mut RunContextMenuCallback>,
        ) -> ::std::os::raw::c_int {
            self.shared.cancel_image_menu();
            let Some(params) = params else {
                if let Some(callback) = callback { callback.cancel(); }
                return 1;
            };
            let mut target = MenuTarget {
                x: params.xcoord(),
                y: params.ycoord(),
                page_url: if frame.as_deref().is_some_and(|frame| frame.is_main() == 1) {
                    CefString::from(&params.page_url()).to_string()
                } else {
                    String::new()
                },
                edit_flags: params.edit_state_flags().as_ref().0,
                link_url: CefString::from(&params.link_url()).to_string(),
                source_url: CefString::from(&params.source_url()).to_string(),
                selection: CefString::from(&params.selection_text()).to_string(),
                editable: params.is_editable() == 1,
                image_serial: None,
                image_actions: Default::default(),
            };
            let mut callback = callback;
            if let (Some(browser), Some(frame)) = (browser, frame) {
                if params.media_type() == ContextMenuMediaType::IMAGE && params.has_image_contents() == 1
                    && crate::browser::context_menu::valid_image_source(&target.source_url)
                    && !self.shared.closed.get()
                {
                    // CEF's model and params are borrowed only during this call.
                    // An explicitly disabled command must not be bypassed.
                    let available = |id| model.as_ref().and_then(|menu| {
                        (menu.index_of(id) >= 0).then(|| menu.is_enabled(id) == 1 && menu.is_visible(id) == 1)
                    });
                    let save = available(sys::IDC_CONTENT_CONTEXT_SAVEIMAGEAS);
                    let native_save = save == Some(true) && callback.is_some();
                    let copy = available(sys::IDC_CONTENT_CONTEXT_COPYIMAGE) == Some(true) && callback.is_some();
                    // A detached anchor must not navigate to a different
                    // origin if Chromium ignores its download attribute.
                    let frame_url = CefString::from(&frame.url()).to_string();
                    let allow_fallback = blob_download_allowed(&target.source_url, &frame_url);
                    let serial = self.shared.next_waiting.get();
                    self.shared.next_waiting.set(serial.wrapping_add(1).max(1));
                    target.image_serial = Some(serial);
                    target.image_actions = crate::browser::context_menu::ImageActions {
                        save: (native_save || (save.is_none() && allow_fallback))
                            && self.shared.image_saves.borrow().len() < MAX_PENDING_IMAGE_SAVES,
                        copy,
                    };
                    let pending = ImageMenu {
                        serial,
                        frame: frame.clone(),
                        frame_url,
                        native_save,
                        actions: target.image_actions,
                        callback: if native_save || copy { callback.take().map(|cb| cb.clone()) } else { None },
                    };
                    *self.shared.image_menu.borrow_mut() = Some(pending);
                    let browser_id = browser.identifier();
                    super::on_main_thread_after(std::time::Duration::from_secs(120), move || {
                        let page = PAGES.with_borrow(|pages| pages.get(&browser_id).and_then(std::rc::Weak::upgrade));
                        if let Some(page) = page {
                            if page.image_menu.borrow().as_ref().is_some_and(|menu| menu.serial == serial) {
                                page.cancel_image_menu();
                            }
                        }
                    });
                }
            }
            if let Some(callback) = callback { callback.cancel(); }
            self.shared.send(ViewEvent::ContextMenu(target));
            1
        }
    }
}

wrap_dialog_handler! {
    struct FileDialogs {
        shared: Rc<Shared>,
    }

    impl DialogHandler {
        #[allow(clippy::too_many_arguments)]
        fn on_file_dialog(
            &self,
            _browser: Option<&mut Browser>,
            mode: FileDialogMode,
            title: Option<&CefString>,
            default_file_path: Option<&CefString>,
            accept_filters: Option<&mut CefStringList>,
            accept_extensions: Option<&mut CefStringList>,
            accept_descriptions: Option<&mut CefStringList>,
            callback: Option<&mut FileDialogCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(callback) = callback else {
                return 0;
            };
            let mode = if mode == FileDialogMode::OPEN_MULTIPLE {
                FileDialogKind::OpenMultiple
            } else if mode == FileDialogMode::OPEN_FOLDER {
                FileDialogKind::OpenFolder
            } else if mode == FileDialogMode::SAVE {
                FileDialogKind::Save
            } else {
                FileDialogKind::Open
            };
            // Each accepted type as CEF expands it: its file extensions
            // (".png;.jpg") and, when it has one, its description.
            let filters: Vec<String> = accept_filters
                .map(|list| list.clone().into_iter().collect())
                .unwrap_or_default();
            let extensions: Vec<String> = accept_extensions
                .map(|list| list.clone().into_iter().collect())
                .unwrap_or_default();
            let descriptions: Vec<String> = accept_descriptions
                .map(|list| list.clone().into_iter().collect())
                .unwrap_or_default();
            let accept = file_dialog_accept(&filters, &extensions, &descriptions);
            let id = self.shared.wait(Waiting::Files(callback.clone()));
            self.shared.send(ViewEvent::FileDialog {
                id,
                mode,
                title: text(title),
                default_path: text(default_file_path),
                accept,
            });
            1
        }
    }
}

wrap_resource_request_handler! {
    struct Resources {
        net: Arc<NetPolicy>,
        document: Option<crate::webview::main_response::RequestId>,
        surrogate: Arc<std::sync::Mutex<Option<&'static str>>>,
    }

    impl ResourceRequestHandler {
        fn on_before_resource_load(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            _callback: Option<&mut Callback>,
        ) -> ReturnValue {
            if let Ok(mut slot) = self.surrogate.lock() {
                *slot = None;
            }
            let Some(request) = request else {
                return ReturnValue::CONTINUE;
            };
            let url = CefString::from(&request.url()).to_string();
            let kind = kind_of_resource(request.resource_type());
            let main_frame = kind == Kind::Document;
            let networked = ["http:", "https:", "ws:", "wss:", "ftp:"]
                .iter()
                .any(|scheme| url.get(..scheme.len()).is_some_and(|start| start.eq_ignore_ascii_case(scheme)));
            if self.net.refuse_network && networked {
                return ReturnValue::CANCEL;
            }
            if main_frame || !networked || !self.net.filter_enabled() {
                return ReturnValue::CONTINUE;
            }
            // The top-level site, as the request itself carries it (or the
            // tab's main-frame URL for sandboxed/opaque frames).
            let first_party = CefString::from(&request.first_party_for_cookies()).to_string();
            let page = self.net.effective_page_url(&first_party);
            if !self.net.blocks(&url, &page, kind) {
                return ReturnValue::CONTINUE;
            }
            // A script the page waits on gets its harmless stand-in (see
            // `resource_handler`); anything else is refused.
            if !main_frame && request.resource_type() == ResourceType::SCRIPT {
                if let Some(body) = crate::privacy::surrogate::for_url(&url) {
                    if let Ok(mut slot) = self.surrogate.lock() {
                        *slot = Some(body);
                    }
                    return ReturnValue::CONTINUE;
                }
            }
            ReturnValue::CANCEL
        }

        fn resource_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            self.surrogate
                .lock()
                .ok()
                .and_then(|mut slot| slot.take())
                .map(super::scheme::script_response)
        }

        #[allow(clippy::too_many_arguments)]
        fn on_resource_load_complete(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            response: Option<&mut Response>,
            _status: UrlrequestStatus,
            received_content_length: i64,
        ) {
            let (Some(request), Some(response)) = (request, response) else {
                return;
            };
            if let Some(id) = &self.document {
                self.net.main.complete(id, CefString::from(&request.url()).to_string(),
                    response.status(), received_content_length);
            }
        }

        fn on_resource_response(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            _request: Option<&mut Request>,
            response: Option<&mut Response>,
        ) -> ::std::os::raw::c_int {
            if let (Some(id), Some(response)) = (&self.document, response) {
                self.net.main.received(id, response.status());
            }
            0
        }
    }
}

wrap_request_handler! {
    struct Requests {
        shared: Rc<Shared>,
        net: Arc<NetPolicy>,
    }

    impl RequestHandler {
        // Called on CEF's IO thread: only `net` is touched here.
        #[allow(clippy::too_many_arguments)]
        fn resource_request_handler(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            is_navigation: ::std::os::raw::c_int,
            _is_download: ::std::os::raw::c_int,
            _request_initiator: Option<&CefString>,
            _disable_default_handling: Option<&mut ::std::os::raw::c_int>,
        ) -> Option<ResourceRequestHandler> {
            let document = request
                .filter(|req| req.resource_type() == ResourceType::MAIN_FRAME)
                .map(|req| self.net.main.begin(CefString::from(&req.url()).to_string()));
            if is_navigation == 0 && document.is_none() && !self.net.refuse_network && !self.net.filter_enabled() {
                return None;
            }
            Some(Resources::new(
                self.net.clone(),
                document,
                Arc::new(std::sync::Mutex::new(None)),
            ))
        }

        fn on_before_browse(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            request: Option<&mut Request>,
            user_gesture: ::std::os::raw::c_int,
            is_redirect: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            let (url, transition) = request
                .map(|request| {
                    let raw: sys::cef_transition_type_t = request.transition_type().into();
                    (CefString::from(&request.url()).to_string(), raw as i32)
                })
                .unwrap_or_default();
            const TT_RELOAD: i32 = 8;
            const TT_SOURCE_MASK: i32 = 0xff;
            const TT_FORWARD_BACK_FLAG: i32 = 0x0100_0000;
            let allowed = (self.shared.owner.navigation)(&NavigationRequest {
                url,
                main_frame: is_main(frame),
                user_gesture: user_gesture == 1,
                redirect: is_redirect == 1,
                reload: transition & TT_SOURCE_MASK == TT_RELOAD,
                back_forward: transition & TT_FORWARD_BACK_FLAG != 0,
            });
            // 1 cancels the navigation.
            i32::from(!allowed)
        }

        fn on_open_urlfrom_tab(
            &self,
            _browser: Option<&mut Browser>,
            _frame: Option<&mut Frame>,
            target_url: Option<&CefString>,
            target_disposition: WindowOpenDisposition,
            user_gesture: ::std::os::raw::c_int,
        ) -> ::std::os::raw::c_int {
            if target_disposition == WindowOpenDisposition::CURRENT_TAB {
                return 0;
            }
            self.shared.send(ViewEvent::NewWindow {
                url: text(target_url),
                user_gesture: user_gesture == 1,
                mode: open_mode_of(target_disposition),
            });
            1
        }

        // Called on CEF's IO thread: only `net` is touched here. The
        // browser's proxy is answered at once; a site's login goes to the
        // main thread, where the page is found by its browser id.
        #[allow(clippy::too_many_arguments)]
        fn auth_credentials(
            &self,
            browser: Option<&mut Browser>,
            origin_url: Option<&CefString>,
            is_proxy: ::std::os::raw::c_int,
            _host: Option<&CefString>,
            _port: ::std::os::raw::c_int,
            realm: Option<&CefString>,
            _scheme: Option<&CefString>,
            callback: Option<&mut AuthCallback>,
        ) -> ::std::os::raw::c_int {
            tracing::debug!(
                proxy = is_proxy == 1,
                answered = self.net.proxy_login.as_ref().map(|(user, _)| user.as_str()),
                "CEF asks for credentials"
            );
            match (is_proxy == 1, &self.net.proxy_login, callback) {
                (true, Some((user, secret)), Some(callback)) => {
                    callback.cont(
                        Some(&CefString::from(user.as_str())),
                        Some(&CefString::from(secret.as_str())),
                    );
                    1
                }
                // A site's login: the browser asks the user, on the main
                // thread, in a bar of the page's tab.
                (false, _, Some(callback)) => {
                    let Some(page) = browser.map(|browser| browser.identifier()) else {
                        return 0;
                    };
                    let callback = callback.clone();
                    let origin = text(origin_url);
                    let realm = text(realm);
                    super::on_main_thread(move || {
                        let shared = PAGES.with_borrow(|pages| pages.get(&page).and_then(std::rc::Weak::upgrade));
                        match shared {
                            Some(shared) => {
                                let id = shared.wait(Waiting::Login(callback));
                                shared.send(ViewEvent::Login { id, origin, realm });
                            }
                            None => callback.cancel(),
                        }
                    });
                    1
                }
                _ => 0,
            }
        }

        fn on_certificate_error(
            &self,
            _browser: Option<&mut Browser>,
            cert_error: Errorcode,
            request_url: Option<&CefString>,
            _ssl_info: Option<&mut Sslinfo>,
            _callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            self.shared.send(ViewEvent::CertificateError {
                url: text(request_url),
                code: cert_error.get_raw(),
            });
            // Never continued: the load fails.
            0
        }

        fn on_render_process_terminated(
            &self,
            _browser: Option<&mut Browser>,
            status: TerminationStatus,
            error_code: ::std::os::raw::c_int,
            error_string: Option<&CefString>,
        ) {
            if self.shared.closed.get() { return; }
            self.shared.cancel_image_menu();
            self.shared.fail_devtools("renderer terminated");
            self.shared.refuse_all();
            // Pending eval callbacks belong to the terminated renderer and
            // would otherwise wait until timeout before waking callers.
            self.shared.drain_evals();
            self.shared.send(ViewEvent::RendererGone {
                status: status.get_raw(),
                code: error_code,
                text: text(error_string),
            });
        }
    }
}

wrap_dev_tools_message_observer! {
    struct DevtoolsAnswers {
        shared: std::rc::Weak<Shared>,
    }

    impl DevToolsMessageObserver {
        fn on_dev_tools_method_result(
            &self,
            _browser: Option<&mut Browser>,
            message_id: ::std::os::raw::c_int,
            success: ::std::os::raw::c_int,
            result: Option<&[u8]>,
        ) {
            let Some(shared) = self.shared.upgrade() else { return; };
            let done = shared.devtools
                .borrow_mut()
                .remove(&message_id)
                .map(|(done, _)| done);
            if let Some(done) = done {
                let text = String::from_utf8_lossy(result.unwrap_or_default()).into_owned();
                done(if success == 1 { Ok(text) } else { Err(text) });
            }
        }
    }
}

wrap_keyboard_handler! {
    struct Keys {
        shared: Rc<Shared>,
    }

    impl KeyboardHandler {
        fn on_pre_key_event(
            &self,
            _browser: Option<&mut Browser>,
            event: Option<&KeyEvent>,
            _os_event: Option<&mut sys::MSG>,
            _is_keyboard_shortcut: Option<&mut ::std::os::raw::c_int>,
        ) -> ::std::os::raw::c_int {
            let Some(event) = event else {
                return 0;
            };
            if event.type_ != KeyEventType::RAWKEYDOWN {
                return 0;
            }
            let press = KeyPress {
                key_code: event.windows_key_code,
                modifiers: event.modifiers,
                editable: event.focus_on_editable_field == 1,
            };
            i32::from((self.shared.owner.shortcuts)(&press))
        }
    }
}

wrap_focus_handler! {
    struct Focus {
        shared: Rc<Shared>,
    }

    impl FocusHandler {
        /// A page that is not on the screen never takes the keyboard: a
        /// view made or loaded in the background (a tab opened behind, the
        /// spare view) would otherwise take it from the one the user is
        /// typing into. Nor does a page take it for a load of its own, as in
        /// Chrome: what the user types into the address bar while the page
        /// loads (or a script sends it elsewhere) stays there; the browser
        /// gives the page the keyboard itself when the user goes to it.
        fn on_set_focus(&self, _browser: Option<&mut Browser>, source: FocusSource) -> i32 {
            let refused = !self.shared.visible.get() || source == FocusSource::NAVIGATION;
            if refused {
                tracing::debug!(?source, "a page asked for the focus; refused");
            }
            i32::from(refused)
        }

        fn on_got_focus(&self, _browser: Option<&mut Browser>) {
            self.shared.send(ViewEvent::Focused);
        }
    }
}

wrap_client! {
    struct ViewClient {
        shared: Rc<Shared>,
        life_span: LifeSpanHandler,
    }

    impl Client {
        fn permission_handler(&self) -> Option<PermissionHandler> {
            Some(Permissions::new(self.shared.clone()))
        }

        fn jsdialog_handler(&self) -> Option<JsdialogHandler> {
            Some(Dialogs::new(self.shared.clone()))
        }

        fn context_menu_handler(&self) -> Option<ContextMenuHandler> {
            Some(Menus::new(self.shared.clone()))
        }

        fn dialog_handler(&self) -> Option<DialogHandler> {
            Some(FileDialogs::new(self.shared.clone()))
        }

        fn focus_handler(&self) -> Option<FocusHandler> {
            Some(Focus::new(self.shared.clone()))
        }

        fn keyboard_handler(&self) -> Option<KeyboardHandler> {
            Some(Keys::new(self.shared.clone()))
        }

        fn request_handler(&self) -> Option<RequestHandler> {
            Some(Requests::new(self.shared.clone(), self.shared.owner.net.clone()))
        }

        fn display_handler(&self) -> Option<DisplayHandler> {
            Some(Display::new(self.shared.clone()))
        }

        fn load_handler(&self) -> Option<LoadHandler> {
            Some(Load::new(self.shared.clone()))
        }

        fn life_span_handler(&self) -> Option<LifeSpanHandler> {
            Some(self.life_span.clone())
        }

        fn download_handler(&self) -> Option<DownloadHandler> {
            Some(Downloads::new(self.shared.clone()))
        }

        fn on_process_message_received(
            &self,
            _browser: Option<&mut Browser>,
            frame: Option<&mut Frame>,
            source_process: ProcessId,
            message: Option<&mut ProcessMessage>,
        ) -> ::std::os::raw::c_int {
            if self.shared.closed.get() || self.shared.close_source.get().is_some() || source_process != ProcessId::RENDERER {
                return 0;
            }
            let (Some(frame), Some(message)) = (frame, message) else {
                return 0;
            };
            let name = CefString::from(&message.name()).to_string();
            match name.as_str() {
                super::ipc::IPC => {
                    if let Some((_, body)) = super::ipc::read(message, false) {
                        if body.len() <= crate::security::ipc::MAX_MESSAGE_BYTES {
                            self.shared.send(ViewEvent::Ipc {
                                source_url: CefString::from(&frame.url()).to_string(),
                                main_frame: frame.is_main() == 1,
                                body,
                            });
                        }
                    }
                    1
                }
                super::ipc::EVAL_RESULT => {
                    if frame.is_main() != 1 { return 1; }
                    if let Some((id, json)) = super::ipc::read(message, true) {
                        let done = self
                            .shared
                            .evals
                            .borrow_mut()
                            .remove(&id)
                            .map(|(done, _)| done);
                        if let Some(done) = done {
                            done(json);
                        }
                    }
                    1
                }
                _ => 0,
            }
        }
    }
}

fn cef_rect(rect: Pixels) -> cef::Rect {
    cef::Rect {
        x: rect.x,
        y: rect.y,
        width: rect.width.max(0),
        height: rect.height.max(0),
    }
}

/// Does what was asked of a view whose browser is there.
fn apply(shared: &Shared, pending: Pending) {
    // The browser asked something of the engine (to load, show, focus, run
    // a script): work follows that the engine does not always ask a turn for.
    super::active();
    let browser = shared.browser.borrow().clone();
    let Some(browser) = browser else {
        return;
    };
    let host = browser.host();
    if let Some(bounds) = pending.bounds {
        if let Some(host) = &host {
            shared.placed.set(Some(bounds));
            if !place(host, bounds) {
                shared.placed.set(None);
            }
        }
    }
    if let Some(visible) = pending.visible {
        shared.visible.set(visible);
        if let Some(host) = &host {
            shared.shown.set(Some(visible));
            show(host, visible);
        }
    }
    if let Some(url) = pending.url {
        if let Some(frame) = browser.main_frame() {
            frame.load_url(Some(&CefString::from(url.as_str())));
        }
    }
    for script in pending.scripts {
        run_script(&browser, &script);
    }
    for script in pending.frame_scripts {
        run_script_in_frames(&browser, &script);
    }
    if pending.focus {
        if let Some(host) = &host {
            host.set_focus(1);
        }
    }
    if pending.close {
        if let Some(host) = &host {
            host.close_browser(1);
        }
    }
}

/// Runs a script in each frame of the page: the main one and every frame
/// embedded in it, whatever its site (each in its own context).
fn run_script_in_frames(browser: &Browser, script: &str) {
    let code = CefString::from(script);
    for_each_frame(browser, |frame| {
        frame.execute_java_script(Some(&code), None, 0)
    });
}

fn for_each_frame(browser: &Browser, mut visit: impl FnMut(&Frame)) {
    let mut ids = CefStringList::new();
    browser.frame_identifiers(Some(&mut ids));
    let ids: Vec<String> = ids.into_iter().collect();
    if ids.is_empty() {
        if let Some(frame) = browser.main_frame() {
            visit(&frame);
        }
        return;
    }
    for id in ids {
        if let Some(frame) = browser.frame_by_identifier(Some(&CefString::from(id.as_str()))) {
            visit(&frame);
        }
    }
}

fn run_script(browser: &Browser, script: &str) {
    if let Some(frame) = browser.main_frame() {
        frame.execute_java_script(Some(&CefString::from(script)), None, 0);
    }
}

fn place(host: &BrowserHost, bounds: Pixels) -> bool {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{SetWindowPos, SWP_NOACTIVATE, SWP_NOZORDER},
    };
    let handle = host.window_handle();
    let hwnd = HWND(handle.0.cast());
    let r = cef_rect(bounds);
    // SAFETY: the window is CEF's child of ours, alive while its browser is.
    unsafe {
        if SetWindowPos(
            hwnd,
            None,
            r.x,
            r.y,
            r.width,
            r.height,
            SWP_NOZORDER | SWP_NOACTIVATE,
        )
        .is_err()
        {
            return false;
        }
    }
    host.notify_move_or_resize_started();
    host.was_resized();
    true
}

/// Takes `WS_EX_NOACTIVATE`, which a page made hidden is made with, off
/// its window.
fn allow_activation(host: &BrowserHost) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{
            GetWindowLongPtrW, SetWindowLongPtrW, GWL_EXSTYLE, WS_EX_NOACTIVATE,
        },
    };
    let hwnd = HWND(host.window_handle().0.cast());
    // SAFETY: as in `place`.
    unsafe {
        let style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE);
        let without = style & !(WS_EX_NOACTIVATE.0 as isize);
        if without != style {
            SetWindowLongPtrW(hwnd, GWL_EXSTYLE, without);
        }
    }
}

fn show(host: &BrowserHost, visible: bool) {
    use windows::Win32::{
        Foundation::HWND,
        UI::WindowsAndMessaging::{ShowWindow, SW_HIDE, SW_SHOWNA},
    };
    let handle = host.window_handle();
    // SAFETY: as in `place`.
    unsafe {
        let _ = ShowWindow(
            HWND(handle.0.cast()),
            if visible { SW_SHOWNA } else { SW_HIDE },
        );
    }
    // A hidden page is told so: it slows its timers and stops painting.
    host.was_hidden(if visible { 0 } else { 1 });
}

/// The renderer's part of a page: its scripts for every document.
fn document_scripts(options: &Options) -> Option<DictionaryValue> {
    let scripts = &options.document_scripts;
    if scripts.is_empty() && options.player_exceptions.is_none() {
        return None;
    }
    let extra = dictionary_value_create()?;
    if !scripts.is_empty() {
        let mut list = list_value_create()?;
        list.set_size(scripts.len());
        for (index, script) in scripts.iter().enumerate() {
            list.set_string(index, Some(&CefString::from(script.as_str())));
        }
        extra.set_list(
            Some(&CefString::from(super::ipc::DOCUMENT_SCRIPTS)),
            Some(&mut list),
        );
    }
    if let Some(sites) = &options.player_exceptions {
        let mut exceptions = list_value_create()?;
        exceptions.set_size(sites.len());
        for (index, site) in sites.iter().enumerate() {
            exceptions.set_string(index, Some(&CefString::from(site.as_str())));
        }
        extra.set_list(
            Some(&CefString::from(super::ipc::PLAYER_EXCEPTIONS)),
            Some(&mut exceptions),
        );
    }
    Some(extra)
}

/// How a page's window starts.
#[derive(Debug, Clone)]
pub struct Options {
    /// Chrome runtime semantics, required by native extension pages.
    pub chrome_style: bool,
    pub visible: bool,
    /// RGBA painted before the document renders.
    pub background: (u8, u8, u8, u8),
    /// Scripts run at the start of every document, before its own.
    pub document_scripts: Vec<String>,
    pub player_exceptions: Option<Vec<String>>,
}

impl Options {
    fn child_window(&self, parent: isize, bounds: Pixels) -> WindowInfo {
        let mut window_info = WindowInfo {
            runtime_style: if self.chrome_style {
                RuntimeStyle::CHROME
            } else {
                RuntimeStyle::ALLOY
            },
            ..WindowInfo::default()
        }
        .set_as_child(sys::HWND(parent as *mut _), &cef_rect(bounds));
        if !self.visible {
            // Made hidden: no flash of a page that is not to be seen,
            // and the keyboard is not taken from where the user types
            // (CEF focuses a page it makes unless told not to; the style
            // is taken off once the page is made, `on_after_created`).
            window_info.style &= !windows::Win32::UI::WindowsAndMessaging::WS_VISIBLE.0;
            window_info.ex_style |= windows::Win32::UI::WindowsAndMessaging::WS_EX_NOACTIVATE.0;
        }
        window_info
    }
}

impl Default for Options {
    fn default() -> Options {
        Options {
            chrome_style: false,
            visible: true,
            background: (255, 255, 255, 255),
            document_scripts: Vec::new(),
            player_exceptions: None,
        }
    }
}

/// A page in a child window of the browser's. A clone is the same page.
#[derive(Clone)]
pub struct ContentView {
    shared: Rc<Shared>,
}

/// Non-owning handle for callbacks stored by the page itself.
#[derive(Default)]
pub(crate) struct WeakContentView(std::rc::Weak<Shared>);

impl WeakContentView {
    pub(crate) fn upgrade(&self) -> Option<ContentView> {
        self.0.upgrade().map(|shared| ContentView { shared })
    }
}

impl ContentView {
    pub(crate) fn downgrade(&self) -> WeakContentView {
        WeakContentView(Rc::downgrade(&self.shared))
    }

    /// Build callback state before CEF has produced a browser handle.
    pub(crate) fn prepare(owner: Owner, visible: bool) -> Self {
        let shared = Rc::new(Shared {
            owner,
            image_menu: RefCell::default(),
            image_saves: RefCell::default(),
            evals: RefCell::default(),
            next_eval: Cell::new(1),
            find_serial: Cell::new(0),
            waiting: RefCell::default(),
            downloads: RefCell::default(),
            download_targets: RefCell::default(),
            next_waiting: Cell::new(1),
            devtools: RefCell::default(),
            next_devtools: Cell::new(1),
            devtools_observer: RefCell::new(None),
            browser: RefCell::new(None),
            closed: Cell::new(false),
            commands_ready: Cell::new(false),
            close_source: Cell::new(None),
            pending: RefCell::new(Pending::default()),
            visible: Cell::new(visible),
            placed: Cell::new(None),
            shown: Cell::new(None),
            loading: Cell::new(false),
        });
        // A page of Chrome's runtime is shown by CEF once it is made, however
        // its window was made: one made hidden is hidden again then (unless
        // it is shown before), or it stays over the window where it was put,
        // a dark box, until it is next placed.
        if !visible {
            shared.pending.borrow_mut().visible = Some(false);
        }
        Self { shared }
    }

    /// Makes the view in `parent` (a window handle of the browser's) and
    /// starts loading `url`.
    pub fn create(
        parent: isize,
        bounds: Pixels,
        url: &str,
        context: &super::context::Context,
        owner: Owner,
    ) -> ContentView {
        Self::create_with(parent, bounds, url, context, owner, Options::default())
    }

    /// [`ContentView::create`] with how the page's window starts.
    pub fn create_with(
        parent: isize,
        bounds: Pixels,
        url: &str,
        context: &super::context::Context,
        owner: Owner,
        options: Options,
    ) -> ContentView {
        let view = Self::prepare(owner, options.visible);
        // Made once the context is set up - its proxy above all - and never
        // if it could not be: then nothing of the page goes out at all.
        let made = view.shared.clone();
        let mut request_context = context.inner.clone();
        let url = url.to_string();
        context.when_ready(move |ready| {
            if let Err(err) = ready {
                made.send(ViewEvent::CreateFailed(err));
                return;
            }
            let mut client = ViewClient::new(made.clone(), LifeSpan::new(made.clone()));
            let window_info = options.child_window(parent, bounds);
            let (r, g, b, a) = options.background;
            let settings = BrowserSettings {
                // Painted before the document renders: no white flash.
                background_color: u32::from_be_bytes([a, r, g, b]),
                ..BrowserSettings::default()
            };
            let mut extra = document_scripts(&options);
            let created = browser_host_create_browser(
                Some(&window_info),
                Some(&mut client),
                Some(&CefString::from(url.as_str())),
                Some(&settings),
                extra.as_mut(),
                Some(&mut request_context),
            );
            if created != 1 {
                made.send(ViewEvent::CreateFailed(
                    "CEF did not make the browser".into(),
                ));
            }
        });
        view
    }

    fn ask(&self, change: impl FnOnce(&mut Pending)) {
        if self.shared.closed.get() {
            return;
        }
        let mut pending = Pending::default();
        if self.shared.commands_ready.get() && self.shared.browser.borrow().is_some() {
            change(&mut pending);
            apply(&self.shared, pending);
        } else {
            change(&mut self.shared.pending.borrow_mut());
        }
    }

    /// Tries to set a preference through the request context of the made
    /// browser, then verifies its value through the same context.
    pub fn try_preference(&self, name: &str, text: &str) -> Option<(bool, String)> {
        let browser = self.shared.browser.borrow().clone()?;
        let context = browser.host()?.request_context()?;
        let result = super::context::set_preference(&context, name, &serde_json::json!(text));
        Some(match result {
            Ok(()) => (true, String::new()),
            Err(error) => (false, error),
        })
    }

    /// Method availability and thread facts only: no preference values or
    /// browsing data are included in this diagnostic.
    pub(super) fn preference_facts(&self, name: &str) -> Option<serde_json::Value> {
        let browser = self.shared.browser.borrow().clone()?;
        let context = browser.host()?.request_context()?;
        let raw = ImplRequestContext::get_raw(&context);
        // SAFETY: the live context owns this CEF method table; only its
        // inherited preference-manager prefix is inspected, without calls.
        let (get, set, size) = unsafe {
            (
                (*raw).base.get_preference.is_some(),
                (*raw).base.set_preference.is_some(),
                (*raw).base.base.size,
            )
        };
        let key = CefString::from(name);
        Some(serde_json::json!({
            "on_ui_thread": currently_on(ThreadId::UI) == 1,
            "getter_available": get,
            "setter_available": set,
            "context_struct_size": size,
            "binding_struct_size": std::mem::size_of::<sys::cef_request_context_t>(),
            "has_preference": context.has_preference(Some(&key)) == 1,
            "can_set_preference": context.can_set_preference(Some(&key)) == 1,
            "preference_count": context.all_preferences(1).map(|preferences| preferences.size()),
            "has_cache_path": !CefString::from(&context.cache_path()).to_string().is_empty(),
        }))
    }

    /// The page's own child window, once CEF has made it.
    pub fn hwnd(&self) -> Option<isize> {
        let browser = self.shared.browser.borrow().clone()?;
        let handle = browser.host()?.window_handle();
        Some(handle.0 as isize)
    }

    /// Fetches an icon of the page through the page's own network (its
    /// proxy and filter), at most `size` pixels on a side. `done` receives
    /// the HTTP status (zero if unavailable) and optional PNG.
    pub fn fetch_icon(
        &self,
        url: &str,
        size: u32,
        done: impl FnOnce(i32, Option<Vec<u8>>) + 'static,
    ) {
        let browser = self.shared.browser.borrow().clone();
        let Some(host) = browser.and_then(|browser| browser.host()) else {
            done(0, None);
            return;
        };
        let mut callback = IconFetched::new(Rc::new(RefCell::new(Some(Box::new(done)))));
        host.download_image(Some(&CefString::from(url)), 1, size, 0, Some(&mut callback));
    }

    /// Puts the page's window above its siblings.
    pub fn raise(&self) {
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{
                SetWindowPos, HWND_TOP, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE,
            },
        };
        if let Some(hwnd) = self.hwnd() {
            // SAFETY: CEF's live child window of this page.
            unsafe {
                let _ = SetWindowPos(
                    HWND(hwnd as *mut _),
                    Some(HWND_TOP),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
                );
            }
        }
    }

    pub fn is_created(&self) -> bool {
        self.shared.browser.borrow().is_some()
    }

    pub(crate) fn document_ready(&self) -> bool {
        let browser = self.shared.browser.borrow().clone();
        browser.is_some_and(|browser| browser.has_document() != 0 && browser.is_loading() == 0)
    }

    /// Browser navigation takes precedence over the old document's pending
    /// dialogs and HTTP authentication. Their callbacks can hold a navigation
    /// before CEF reports the new document or resets the dialog state.
    pub(crate) fn cancel_navigation_questions(&self) {
        let questions: Vec<_> = self
            .shared
            .waiting
            .borrow()
            .iter()
            .filter_map(|(&id, waiting)| match waiting {
                Waiting::Dialog(_) => Some((id, ViewEvent::DialogGone { id })),
                Waiting::Login(_) => Some((id, ViewEvent::LoginGone { id })),
                _ => None,
            })
            .collect();
        for (id, event) in questions {
            let waiting = self.shared.waiting.borrow_mut().remove(&id);
            if let Some(waiting) = waiting {
                refuse(waiting);
                self.shared.send(event);
            }
        }
    }

    pub fn load_url(&self, url: &str) {
        self.cancel_navigation_questions();
        let url = url.to_string();
        self.ask(|pending| pending.url = Some(url));
    }

    pub fn refresh_cosmetics(&self) {
        let Some(browser) = self.shared.browser.borrow().clone() else {
            return;
        };
        let Some(main) = browser.main_frame() else {
            return;
        };
        let top = CefString::from(&main.url()).to_string();
        let net = &self.shared.owner.net;
        for_each_frame(&browser, |frame| {
            let url = CefString::from(&frame.url()).to_string();
            if !url.starts_with("https://") && !url.starts_with("http://") {
                return;
            }
            let script = net.cosmetic_script(&url, (frame.is_main() != 1).then_some(top.as_str()));
            let script = script
                .as_deref()
                .unwrap_or(crate::privacy::cosmetic::CLEAR_STYLE);
            frame.execute_java_script(Some(&CefString::from(script)), None, 0);
        });
    }

    /// Runs a script in the page; its result is not returned.
    pub fn eval(&self, script: &str) {
        let script = script.to_string();
        self.ask(|pending| pending.scripts.push(script));
    }

    /// Runs a script in every frame of the page, the embedded ones too.
    pub fn eval_in_frames(&self, script: &str) {
        let script = script.to_string();
        self.ask(|pending| pending.frame_scripts.push(script));
    }

    /// Runs a script in the page's main frame; `done` gets its value as
    /// JSON (an empty string when it threw, or when the page went away).
    pub fn eval_with_result(&self, script: &str, done: impl FnOnce(String) + 'static) {
        if self.shared.closed.get() || self.shared.close_source.get().is_some() {
            done(String::new());
            return;
        }
        let browser = self.shared.browser.borrow().clone();
        let frame = browser.and_then(|browser| browser.main_frame());
        let id = self.shared.next_eval.get();
        self.shared.next_eval.set(id.wrapping_add(1).max(1));
        let message = super::ipc::message(super::ipc::EVAL, Some(id), script);
        match (frame, message) {
            (Some(frame), Some(mut message)) => {
                let now = std::time::Instant::now();
                let expired = drain_stale_callbacks(
                    &mut self.shared.evals.borrow_mut(),
                    now,
                    PENDING_CALLBACK_TIMEOUT,
                    MAX_PENDING_CALLBACKS,
                );
                for stale in expired {
                    stale(String::new());
                }
                if self.shared.closed.get() || self.shared.close_source.get().is_some() {
                    done(String::new());
                    return;
                }
                self.shared
                    .evals
                    .borrow_mut()
                    .insert(id, (Box::new(done), now));
                frame.send_process_message(ProcessId::RENDERER, Some(&mut message));
            }
            _ => done(String::new()),
        }
    }

    pub fn set_bounds(&self, bounds: Pixels) {
        if self.shared.commands_ready.get() && self.shared.placed.get() == Some(bounds) {
            return;
        }
        self.ask(|pending| pending.bounds = Some(bounds));
    }

    /// Clears the cached placement so the next `set_bounds` repositions the
    /// child window even at identical coordinates (e.g. after reparenting).
    pub fn reset_placed(&self) {
        self.shared.placed.set(None);
    }

    pub fn set_visible(&self, visible: bool) {
        if self.shared.commands_ready.get() && self.shared.shown.get() == Some(visible) {
            return;
        }
        self.ask(|pending| pending.visible = Some(visible));
    }

    pub fn focus(&self) {
        self.ask(|pending| pending.focus = true);
    }

    /// Closes the browser; [`ViewEvent::Closed`] follows.
    pub fn close(&self) {
        if self.shared.close_source.get().is_none() {
            self.shared.close_source.set(Some(CloseSource::Host));
            self.ask(|pending| pending.close = true);
        }
    }

    pub(crate) fn closed_by_page(&self) -> bool {
        self.shared.close_source.get() == Some(CloseSource::Page)
    }

    pub fn url(&self) -> String {
        self.shared
            .browser
            .borrow()
            .as_ref()
            .and_then(|browser| browser.main_frame())
            .map(|frame| CefString::from(&frame.url()).to_string())
            .unwrap_or_default()
    }

    fn with_browser(&self, act: impl FnOnce(&Browser)) {
        if let Some(browser) = self.shared.browser.borrow().as_ref() {
            act(browser);
        }
    }

    pub fn back(&self) {
        self.cancel_navigation_questions();
        self.with_browser(|browser| browser.go_back());
    }

    pub fn forward(&self) {
        self.cancel_navigation_questions();
        self.with_browser(|browser| browser.go_forward());
    }

    pub fn reload(&self) {
        self.cancel_navigation_questions();
        self.with_browser(|browser| browser.reload());
    }

    pub fn reload_ignoring_cache(&self) {
        self.cancel_navigation_questions();
        self.with_browser(|browser| browser.reload_ignore_cache());
    }

    /// The request context the page lives in.
    pub fn context(&self) -> Option<super::context::Context> {
        let browser = self.shared.browser.borrow().clone()?;
        let inner = browser.host()?.request_context()?;
        Some(super::context::Context::from_request_context(inner))
    }

    pub fn stop(&self) {
        self.with_browser(|browser| browser.stop_load());
    }

    /// Zoom as a factor (1.0 is 100 %); CEF's level is a power of 1.2.
    pub fn set_zoom(&self, factor: f64) {
        let level = zoom_level(factor);
        self.with_browser(|browser| {
            if let Some(host) = browser.host() {
                host.set_zoom_level(level);
            }
        });
    }

    /// The browser's answer to [`ViewEvent::Permission`]: `None` dismisses.
    pub fn resolve_permission(&self, id: u64, allow: Option<bool>) {
        let waiting = self.shared.waiting.borrow_mut().remove(&id);
        match waiting {
            Some(Waiting::Permission(_, callback)) => callback.cont(match allow {
                Some(true) => PermissionRequestResult::ACCEPT,
                Some(false) => PermissionRequestResult::DENY,
                None => PermissionRequestResult::DISMISS,
            }),
            Some(Waiting::Media(callback, kinds, source)) => match allow {
                // This callback accepts a mask, not a desktop source ID.
                // Never let an Allow fall through to full-desktop capture.
                Some(true)
                    if source.current()
                        && matches!(
                            super::permissions::media(kinds),
                            Some("microphone" | "camera" | "camera_and_microphone")
                        ) =>
                {
                    callback.cont(kinds)
                }
                _ => callback.cancel(),
            },
            Some(other) => {
                self.shared.waiting.borrow_mut().insert(id, other);
            }
            None => {}
        }
    }

    /// The browser's answer to [`ViewEvent::Dialog`].
    pub fn answer_dialog(&self, id: u64, ok: bool, text: Option<&str>) {
        let waiting = self.shared.waiting.borrow_mut().remove(&id);
        match waiting {
            Some(Waiting::Dialog(callback)) => {
                let text = text.map(CefString::from);
                callback.cont(i32::from(ok), text.as_ref());
            }
            Some(other) => {
                self.shared.waiting.borrow_mut().insert(id, other);
            }
            None => {}
        }
    }

    /// The browser's answer to [`ViewEvent::FileDialog`]: `None` cancels.
    pub fn choose_files(&self, id: u64, files: Option<Vec<PathBuf>>) {
        let waiting = self.shared.waiting.borrow_mut().remove(&id);
        match waiting {
            Some(Waiting::Files(callback)) => match files {
                Some(files) => {
                    let mut list = CefStringList::new();
                    for file in &files {
                        list.append(&file.to_string_lossy());
                    }
                    callback.cont(Some(&mut list));
                }
                None => callback.cancel(),
            },
            Some(other) => {
                self.shared.waiting.borrow_mut().insert(id, other);
            }
            None => {}
        }
    }

    pub(crate) fn is_image_save(&self, request: u64) -> bool {
        matches!(
            self.shared.waiting.borrow().get(&request),
            Some(Waiting::Download(_, _, true))
        )
    }

    /// The browser's answer to [`ViewEvent::DownloadAsk`]: saved at `path`,
    /// or dropped with `None`.
    pub fn save_download(&self, request: u64, path: Option<DownloadTarget>) {
        let waiting = self.shared.waiting.borrow_mut().remove(&request);
        match waiting {
            Some(Waiting::Download(id, callback, _)) => {
                if let Some(path) = path {
                    let target = download_target(path.path());
                    self.shared.download_targets.borrow_mut().insert(id, path);
                    callback.cont(Some(&target), 0);
                } else {
                    revisit_manager();
                }
            }
            Some(other) => {
                self.shared.waiting.borrow_mut().insert(request, other);
            }
            None => {}
        }
    }

    /// Pauses, resumes or cancels a running download; false if there is no
    /// such download (any more).
    pub fn control_download(&self, id: u32, control: DownloadControl) -> bool {
        let callback = self.shared.downloads.borrow().get(&id).cloned();
        let Some(callback) = callback else {
            return false;
        };
        match control {
            DownloadControl::Pause => callback.pause(),
            DownloadControl::Resume => callback.resume(),
            DownloadControl::Cancel => {
                tracing::debug!(download = id, "Velocity requested download cancellation");
                callback.cancel();
            }
        }
        true
    }

    /// Are downloads of this page still running?
    pub fn has_active_downloads(&self) -> bool {
        !self.shared.downloads.borrow().is_empty()
    }

    /// The browser's answer to [`ViewEvent::Login`]: `None` cancels.
    pub fn answer_login(&self, id: u64, login: Option<(&str, &str)>) {
        let waiting = self.shared.waiting.borrow_mut().remove(&id);
        match waiting {
            Some(Waiting::Login(callback)) => match login {
                Some((user, password)) => callback.cont(
                    Some(&CefString::from(user)),
                    Some(&CefString::from(password)),
                ),
                None => callback.cancel(),
            },
            Some(other) => {
                self.shared.waiting.borrow_mut().insert(id, other);
            }
            None => {}
        }
    }

    /// An editing command in the focused frame (the browser's menu).
    pub fn edit(&self, command: EditCommand) {
        self.with_browser(|browser| {
            let Some(frame) = browser.focused_frame().or_else(|| browser.main_frame()) else {
                return;
            };
            match command {
                EditCommand::Undo => frame.undo(),
                EditCommand::Redo => frame.redo(),
                EditCommand::Cut => frame.cut(),
                EditCommand::Copy => frame.copy(),
                EditCommand::Paste => frame.paste(),
                EditCommand::PastePlain => frame.paste_and_match_style(),
                EditCommand::Delete => frame.del(),
                EditCommand::SelectAll => frame.select_all(),
            }
        });
    }

    /// The color scheme offered to the page (`prefers-color-scheme`).
    pub fn set_color_scheme(&self, dark: Option<bool>) {
        // An empty feature list clears a previous override in this target.
        let features = match dark {
            Some(dark) => {
                serde_json::json!([{"name": "prefers-color-scheme", "value": if dark { "dark" } else { "light" }}])
            }
            None => serde_json::json!([]),
        };
        let params = serde_json::json!({ "features": features }).to_string();
        self.devtools_call("Emulation.setEmulatedMedia", &params, |result| {
            if let Err(err) = result {
                tracing::debug!(%err, "the color scheme could not be offered to a page");
            }
        });
    }

    pub fn main_response(&self) -> &crate::webview::main_response::MainResponse {
        &self.shared.owner.net.main
    }

    /// Searches the page; the result comes as [`ViewEvent::FindResult`].
    /// The browser's own search (`find.js`): CEF's `find` found nothing in
    /// Alloy-style pages on Windows, whatever the page held.
    pub fn find(&self, text: &str, backwards: bool, next: bool) {
        self.run_find(serde_json::json!({"text": text, "backwards": backwards, "next": next}));
    }

    /// Ends the search and takes its marks away.
    pub fn find_stop(&self) {
        self.run_find(serde_json::json!({"stop": true}));
    }

    fn run_find(&self, command: serde_json::Value) {
        let script = format!("({})({command})", include_str!("find.js").trim_end());
        let shared = self.shared.clone();
        let serial = shared.find_serial.get().wrapping_add(1);
        shared.find_serial.set(serial);
        let stopping = command["stop"] == true;
        self.eval_with_result(&script, move |json| {
            if stopping || shared.find_serial.get() != serial {
                return;
            }
            let answer: serde_json::Value = serde_json::from_str(&json).unwrap_or_default();
            let number =
                |key: &str| answer[key].as_i64().unwrap_or(0).clamp(0, i32::MAX as i64) as i32;
            shared.send(ViewEvent::FindResult {
                matches: number("matches"),
                active: number("active"),
                last: true,
            });
        });
    }

    /// Prints with the system's print dialog.
    pub fn print(&self) {
        self.with_host(|host| host.print());
    }

    pub fn set_muted(&self, muted: bool) {
        self.with_host(|host| host.set_audio_muted(i32::from(muted)));
    }

    /// Opens DevTools in a window of their own.
    pub fn open_devtools(&self) {
        self.with_host(|host| {
            let window_info = WindowInfo::default();
            // A client of its own: the engine's default one is for the
            // windows of extensions, which are opened as tabs instead.
            let mut client = super::DevToolsClient::new();
            host.show_dev_tools(Some(&window_info), Some(&mut client), None, None);
        });
    }

    /// Calls a method of the DevTools protocol (`params` is a JSON object);
    /// `done` gets the JSON result or the error.
    pub fn devtools_call(
        &self,
        method: &str,
        params: &str,
        done: impl FnOnce(Result<String, String>) + 'static,
    ) {
        if self.shared.closed.get() || self.shared.close_source.get().is_some() {
            done(Err("the page closed".into()));
            return;
        }
        let browser = self.shared.browser.borrow().clone();
        let Some(host) = browser.and_then(|browser| browser.host()) else {
            done(Err("no page".into()));
            return;
        };
        let params: serde_json::Value = match serde_json::from_str(params) {
            Ok(params @ serde_json::Value::Object(_)) => params,
            _ => {
                done(Err("params must be a JSON object".into()));
                return;
            }
        };
        if requires_hidden_before_devtools(method, &params) && self.shared.visible.get() {
            // Chromium requires the WebContents to be hidden before freezing;
            // hiding synchronously avoids a visible -> frozen -> was_hidden(1)
            // lifecycle race when a tab is slept right after switching away.
            self.set_visible(false);
        }
        if self.shared.devtools_observer.borrow().is_none() {
            let mut observer = DevtoolsAnswers::new(Rc::downgrade(&self.shared));
            *self.shared.devtools_observer.borrow_mut() =
                host.add_dev_tools_message_observer(Some(&mut observer));
        }
        if self.shared.devtools_observer.borrow().is_none() {
            done(Err("DevTools observer unavailable".into()));
            return;
        }
        let id = self.shared.next_devtools.get();
        self.shared.next_devtools.set(id.wrapping_add(1).max(1));
        let message = serde_json::json!({"id": id, "method": method, "params": params}).to_string();
        let now = std::time::Instant::now();
        let expired = drain_stale_callbacks(
            &mut self.shared.devtools.borrow_mut(),
            now,
            PENDING_CALLBACK_TIMEOUT,
            MAX_PENDING_CALLBACKS,
        );
        for stale in expired {
            stale(Err("devtools call timed out".into()));
        }
        if self.shared.closed.get() || self.shared.close_source.get().is_some() {
            done(Err("the page closed".into()));
            return;
        }
        self.shared
            .devtools
            .borrow_mut()
            .insert(id, (Box::new(done), now));
        if host.send_dev_tools_message(Some(message.as_bytes())) != 1 {
            let done = self
                .shared
                .devtools
                .borrow_mut()
                .remove(&id)
                .map(|(done, _)| done);
            if let Some(done) = done {
                done(Err("CEF did not take the message".into()));
            }
        }
    }

    fn with_host(&self, act: impl FnOnce(&BrowserHost)) {
        self.with_browser(|browser| {
            if let Some(host) = browser.host() {
                act(&host);
            }
        });
    }

    pub(crate) fn dismiss_image_menu(&self) {
        self.shared.cancel_image_menu();
    }

    pub(crate) fn answer_image_menu(
        &self,
        serial: u64,
        source: String,
        choice: Option<i32>,
        failed: Box<dyn FnOnce()>,
    ) {
        use crate::browser::context_menu::{COPY_IMAGE, SAVE_IMAGE};
        let pending = self
            .shared
            .image_menu
            .borrow_mut()
            .take_if(|menu| menu.serial == serial);
        let Some(menu) = pending else {
            if choice == Some(SAVE_IMAGE) {
                failed();
            }
            return;
        };
        let live = !self.shared.closed.get()
            && self.shared.close_source.get().is_none()
            && menu.frame.is_valid() == 1
            && menu.frame_url == CefString::from(&menu.frame.url()).to_string();
        if live && choice == Some(COPY_IMAGE) && menu.actions.copy {
            if let Some(callback) = menu.callback {
                callback.cont(sys::IDC_CONTENT_CONTEXT_COPYIMAGE, EventFlags::default());
            }
            return;
        }
        if !live
            || choice != Some(SAVE_IMAGE)
            || !menu.actions.save
            || self.shared.image_saves.borrow().len() >= MAX_PENDING_IMAGE_SAVES
        {
            if let Some(callback) = menu.callback {
                callback.cancel();
            }
            if choice == Some(SAVE_IMAGE) {
                failed();
            }
            return;
        }
        let Some(browser) = self.shared.browser.borrow().clone() else {
            if let Some(callback) = menu.callback {
                callback.cancel();
            }
            failed();
            return;
        };
        // Associate Save As with the original URL (also across redirects).
        // Other concurrent downloads retain the user's normal preferences.
        let browser_id = browser.identifier();
        let blob = starts_ascii_ci(&source, "blob:");
        let native = menu.native_save;
        let command = if native {
            None
        } else if blob {
            let literal = serde_json::to_string(&source).expect("URL string");
            let script = format!("(()=>{{const a=document.createElement('a');a.href={literal};a.download='';a.click()}})()");
            Some(CefString::from(script.as_str()))
        } else {
            Some(CefString::from(source.as_str()))
        };
        let mut source = source;
        if let Some(fragment) = source.find('#') {
            source.truncate(fragment);
        }
        self.shared.image_saves.borrow_mut().push(ImageSave {
            serial,
            source,
            failed,
        });
        super::on_main_thread_after(std::time::Duration::from_secs(120), move || {
            let page =
                PAGES.with_borrow(|pages| pages.get(&browser_id).and_then(std::rc::Weak::upgrade));
            if let Some(page) = page {
                page.fail_image_save(serial);
            }
        });
        if let Some(callback) = menu.callback {
            if native {
                callback.cont(sys::IDC_CONTENT_CONTEXT_SAVEIMAGEAS, EventFlags::default());
                return;
            }
            callback.cancel();
        }
        // Alloy may omit Chrome's image actions. Network and inline downloads
        // still run in this BrowserHost. Blob tokens belong to the source frame.
        if blob {
            menu.frame.execute_java_script(command.as_ref(), None, 0);
        } else if let Some(host) = browser.host() {
            host.start_download(command.as_ref());
        } else {
            self.shared.fail_image_save(serial);
        }
    }

    /// Asks the browser itself to download `url` (as the download command).
    pub fn download(&self, url: &str) {
        self.with_browser(|browser| {
            if let Some(host) = browser.host() {
                host.start_download(Some(&CefString::from(url)));
            }
        });
    }
}

/// Converts a zoom factor to Chromium's base-1.2 zoom level, returning `0.0`
/// (100%) for non-finite or non-positive factors and clamping extreme values.
fn zoom_level(factor: f64) -> f64 {
    if !factor.is_finite() || factor <= 0.0 {
        return 0.0;
    }
    factor.clamp(0.01, 10.0).ln() / 1.2f64.ln()
}

/// Converts CEF's parallel file-dialog filter lists into `(label, "*.ext;...")`
/// pairs, rejecting malformed or wildcard-only extension patterns.
fn file_dialog_accept(
    filters: &[String],
    extensions: &[String],
    descriptions: &[String],
) -> Vec<(String, String)> {
    (0..filters.len().max(extensions.len()))
        .filter_map(|index| {
            let fallback = filters.get(index).map(String::as_str).unwrap_or("");
            let source = extensions
                .get(index)
                .map(String::as_str)
                .unwrap_or(fallback);
            let patterns: Vec<String> = source
                .split(';')
                .filter_map(|extension| {
                    let extension = extension.trim().trim_start_matches('*');
                    (extension.len() > 1
                        && extension.starts_with('.')
                        && !extension.contains(['*', '?', ';', '\0'])
                        && !extension.chars().any(char::is_whitespace))
                    .then(|| format!("*{extension}"))
                })
                .collect();
            (!patterns.is_empty()).then(|| {
                let spec = patterns.join(";");
                let label = descriptions
                    .get(index)
                    .filter(|label| !label.is_empty())
                    .cloned()
                    .unwrap_or_else(|| spec.clone());
                (label, spec)
            })
        })
        .collect()
}

fn requires_hidden_before_devtools(method: &str, params: &serde_json::Value) -> bool {
    method == "Page.setWebLifecycleState"
        && params.get("state").and_then(|v| v.as_str()) == Some("frozen")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn save_requests_match_the_redirect_source_once_and_release_on_timeout() {
        let view = prepared_view();
        let failures = Rc::new(Cell::new(0));
        for (serial, url) in [(1, "https://a.org/a"), (2, "https://a.org/b")] {
            let count = failures.clone();
            view.shared.image_saves.borrow_mut().push(ImageSave {
                serial,
                source: url.into(),
                failed: Box::new(move || count.set(count.get() + 1)),
            });
        }
        {
            let mut saves = view.shared.image_saves.borrow_mut();
            assert!(take_image_save(
                &mut saves,
                "https://a.org/a#thumb",
                "https://a.org/b"
            ));
            assert!(!take_image_save(
                &mut saves,
                "https://a.org/a",
                "https://a.org/b"
            ));
            assert_eq!(saves[0].serial, 2);
        }
        view.shared.fail_image_save(1);
        assert_eq!(failures.get(), 0);
        view.shared.fail_image_save(2);
        view.shared.fail_image_save(2);
        assert_eq!(failures.get(), 1);
    }

    #[test]
    fn fail_all_image_saves_and_cancel_guard_notify_only_save_image() {
        let view = prepared_view();
        let failures = Rc::new(Cell::new(0));
        for serial in [10, 11, 12] {
            let count = failures.clone();
            view.shared.image_saves.borrow_mut().push(ImageSave {
                serial,
                source: format!("https://a.org/{serial}.png"),
                failed: Box::new(move || count.set(count.get() + 1)),
            });
        }
        view.shared.fail_all_image_saves();
        view.shared.fail_all_image_saves();
        assert_eq!(failures.get(), 3);
        assert!(view.shared.image_saves.borrow().is_empty());

        // Missing/stale image menu notifies failed() only for SAVE_IMAGE.
        let count = failures.clone();
        view.answer_image_menu(
            99,
            String::new(),
            None,
            Box::new(move || count.set(count.get() + 1)),
        );
        let count = failures.clone();
        view.answer_image_menu(
            99,
            String::new(),
            Some(crate::browser::context_menu::COPY_IMAGE),
            Box::new(move || count.set(count.get() + 1)),
        );
        assert_eq!(failures.get(), 3);
        let count = failures.clone();
        view.answer_image_menu(
            99,
            String::new(),
            Some(crate::browser::context_menu::SAVE_IMAGE),
            Box::new(move || count.set(count.get() + 1)),
        );
        assert_eq!(failures.get(), 4);
    }

    #[test]
    fn blob_fallback_stays_in_the_originating_frame() {
        let blob = "blob:https://example.org/id";
        assert!(blob_download_allowed(blob, "https://example.org/path"));
        assert!(!blob_download_allowed(
            blob,
            "https://other.example.org/path"
        ));
        assert!(!blob_download_allowed(blob, "http://example.org/"));
        assert!(blob_download_allowed(
            "BLOB:https://example.org/id",
            "https://example.org/path"
        ));
        assert!(!blob_download_allowed(
            "BLOB:https://example.org/id",
            "https://other.example.org/path"
        ));
        assert!(blob_download_allowed("blob:null/id", "data:text/html,test"));
    }

    #[test]
    fn inline_downloads_do_not_record_bytes_or_blob_tokens() {
        assert_eq!(
            download_display_url("data:image/png;base64,AAAA".into()),
            "data:"
        );
        assert_eq!(
            download_display_url("DATA:image/png;base64,AAAA".into()),
            "data:"
        );
        assert_eq!(
            download_display_url("blob:https://example.org/id".into()),
            "blob:"
        );
        assert_eq!(
            download_display_url("BLOB:https://example.org/id".into()),
            "blob:"
        );
        let url = "https://example.org/image.png";
        assert_eq!(download_display_url(url.into()), url);
    }

    #[test]
    fn image_names_use_response_type_and_a_safe_basename() {
        assert_eq!(
            image_filename("../name.exe", "Image/PNG; charset=binary"),
            "name.png"
        );
        assert_eq!(image_filename("", "image/jpeg"), "image.jpg");
        assert_eq!(image_filename("CON.cmd", "text/html"), "_CON.bin");
        assert_eq!(
            image_filename("photo.WEBP", "application/octet-stream"),
            "photo.webp"
        );
        assert_eq!(image_filename("cat.jpg", ""), "cat.jpg");
        assert_eq!(
            image_filename("setup.exe", "application/octet-stream"),
            "setup.bin"
        );
    }

    fn prepared_view() -> ContentView {
        let owner = Owner {
            events: Box::new(|_| {}),
            download_path: Box::new(|_| DownloadDecision::Refuse),
            navigation: Box::new(|_| false),
            shortcuts: Box::new(|_| false),
            net: Default::default(),
            adopt_popup: None,
        };
        ContentView::prepare(owner, false)
    }

    #[test]
    fn terminal_download_interrupts_are_distinguished_from_transient_ones() {
        for terminal in [1, 2, 3, 5, 6, 7, 11, 12, 13, 14, 15, 24, 40, 50] {
            assert!(
                is_terminal_interrupt(terminal),
                "reason {terminal} should be terminal"
            );
        }
        for resumable in [0, 10, 20, 21, 22, 23, 30, 31, 36, 37, 38] {
            assert!(
                !is_terminal_interrupt(resumable),
                "reason {resumable} should remain resumable"
            );
        }
    }

    #[test]
    fn stale_and_overflow_callbacks_are_pruned_oldest_first() {
        let base = std::time::Instant::now();
        let mut map: HashMap<i32, (&'static str, std::time::Instant)> = HashMap::new();
        map.insert(1, ("expired", base));
        map.insert(2, ("old", base + std::time::Duration::from_secs(25)));
        map.insert(3, ("mid", base + std::time::Duration::from_secs(28)));
        map.insert(4, ("new", base + std::time::Duration::from_secs(29)));
        let now = base + std::time::Duration::from_secs(30);
        let mut pruned =
            drain_stale_callbacks(&mut map, now, std::time::Duration::from_secs(30), 3);
        pruned.sort_unstable();
        // Entry 1 expired by timeout; entry 2 evicted oldest-first so cap=3 has room for 1 new.
        assert_eq!(pruned, vec!["expired", "old"]);
        assert_eq!(map.len(), 2);
        assert!(map.contains_key(&3));
        assert!(map.contains_key(&4));
    }

    #[test]
    fn manager_survives_the_gap_before_download_progress() {
        let tab = prepared_view();
        PAGES.with_borrow_mut(|pages| pages.insert(42, Rc::downgrade(&tab.shared)));
        tab.shared
            .download_targets
            .borrow_mut()
            .insert(7, DownloadTarget::selected("download.bin".into()));
        let manager = prepared_view();
        retire_manager(manager.clone());
        assert!(!manager.shared.pending.borrow().close);
        let next = prepared_view();
        retire_manager(next.clone());
        assert!(manager.shared.pending.borrow().close);
        assert!(!next.shared.pending.borrow().close);
        tab.shared.download_targets.borrow_mut().remove(&7);
        assert!(!transfers_pending());
        close_held_manager();
        assert!(next.shared.pending.borrow().close);
        PAGES.with_borrow_mut(|pages| pages.remove(&42));
    }

    #[test]
    fn a_script_close_is_distinct_from_discarding_the_view() {
        let discarded = prepared_view();
        discarded.close();
        let handler = LifeSpan::new(discarded.shared.clone());
        assert_eq!(handler.do_close(None), 1);
        assert!(!discarded.closed_by_page());
        assert!(discarded.shared.pending.borrow().close);

        let popup = prepared_view();
        assert!(!popup.closed_by_page());
        let handler = LifeSpan::new(popup.shared.clone());
        assert_eq!(handler.do_close(None), 1);
        assert!(popup.closed_by_page());
        popup.close();
        assert!(!popup.shared.pending.borrow().close);
    }

    #[test]
    fn hidden_child_preserves_parent_and_runtime_without_stealing_focus() {
        use windows::Win32::UI::WindowsAndMessaging::{WS_CHILD, WS_EX_NOACTIVATE, WS_VISIBLE};
        let bounds = Pixels {
            x: 7,
            y: 120,
            width: 900,
            height: 640,
        };
        for (chrome_style, runtime) in [(true, RuntimeStyle::CHROME), (false, RuntimeStyle::ALLOY)]
        {
            let options = Options {
                chrome_style,
                visible: false,
                ..Options::default()
            };
            let child = options.child_window(42, bounds);
            assert_eq!(child.parent_window.0 as isize, 42);
            assert_eq!(child.runtime_style, runtime);
            assert_ne!(child.style & WS_CHILD.0, 0);
            assert_eq!(child.style & WS_VISIBLE.0, 0);
            assert_ne!(child.ex_style & WS_EX_NOACTIVATE.0, 0);
            assert_eq!((child.bounds.x, child.bounds.y), (7, 120));
            assert_eq!((child.bounds.width, child.bounds.height), (900, 640));
        }
    }

    #[test]
    fn embedded_cosmetics_respect_both_sites_and_the_global_switch() {
        let filter = Arc::new(crate::privacy::FilterShared::default());
        filter.set_custom_rules("pay.example##.advert");
        let policy = NetPolicy {
            filter: Some(filter.clone()),
            ..NetPolicy::default()
        };
        let frame = "https://pay.example/frame";
        let shop = Some("https://checkout.shop.example/order");
        assert!(policy.cosmetic_script(frame, shop).is_some());
        filter.set_site_protection("shop.example", false);
        assert!(policy.cosmetic_script(frame, shop).is_none());
        assert!(policy.cosmetic_script(frame, None).is_some());
        assert!(policy
            .cosmetic_script(frame, Some("https://other.example"))
            .is_some());
        filter.set_site_protection("shop.example", true);
        assert!(policy.cosmetic_script(frame, shop).is_some());
        filter.set_site_protection("pay.example", false);
        assert!(policy.cosmetic_script(frame, shop).is_none());
        filter.set_site_protection("pay.example", true);
        filter.set_enabled(false);
        assert!(policy.cosmetic_script(frame, shop).is_none());
    }

    #[test]
    fn layout_rectangles_meet_without_gaps_at_fractional_scales() {
        let left = Rect {
            x: 0.0,
            y: 0.0,
            width: 100.5,
            height: 40.0,
        };
        let right = Rect {
            x: 100.5,
            y: 0.0,
            width: 50.0,
            height: 40.0,
        };
        let a = Pixels::from_layout(left, 1.25);
        let b = Pixels::from_layout(right, 1.25);
        assert_eq!(a.x + a.width, b.x);
        assert_eq!(
            Pixels::from_layout(
                Rect {
                    x: 1.0,
                    y: 2.0,
                    width: -5.0,
                    height: 3.0
                },
                2.0
            )
            .width,
            0
        );
    }

    #[test]
    fn freezing_lifecycle_requires_hidden_view_first() {
        assert!(requires_hidden_before_devtools(
            "Page.setWebLifecycleState",
            &serde_json::json!({"state": "frozen"})
        ));
        assert!(!requires_hidden_before_devtools(
            "Page.setWebLifecycleState",
            &serde_json::json!({"state": "active"})
        ));
        assert!(!requires_hidden_before_devtools(
            "Memory.forciblyPurgeJavaScriptMemory",
            &serde_json::json!({})
        ));
    }

    #[test]
    fn open_mode_maps_background_window_and_foreground_dispositions() {
        use crate::webview::events::OpenMode;
        assert_eq!(
            open_mode_of(WindowOpenDisposition::NEW_BACKGROUND_TAB),
            OpenMode::Background
        );
        assert_eq!(
            open_mode_of(WindowOpenDisposition::NEW_WINDOW),
            OpenMode::NewWindow
        );
        assert_eq!(
            open_mode_of(WindowOpenDisposition::NEW_FOREGROUND_TAB),
            OpenMode::Foreground
        );
        assert_eq!(
            open_mode_of(WindowOpenDisposition::NEW_POPUP),
            OpenMode::Foreground
        );
    }

    #[test]
    fn popup_adoption_requires_user_gesture_js_access_and_safe_url() {
        use crate::webview::events::OpenMode;
        assert!(can_adopt_popup(
            "https://accounts.google.com/o/oauth2/auth",
            OpenMode::Foreground,
            true,
            false
        ));
        assert!(can_adopt_popup("", OpenMode::Foreground, true, false));
        assert!(can_adopt_popup(
            "about:blank",
            OpenMode::Foreground,
            true,
            false
        ));
        // Unasked popups, rel=noopener, Shift+click new windows, and internal/file URLs are not adopted.
        assert!(!can_adopt_popup(
            "https://accounts.google.com/",
            OpenMode::Foreground,
            false,
            false
        ));
        assert!(!can_adopt_popup(
            "https://accounts.google.com/",
            OpenMode::Foreground,
            true,
            true
        ));
        assert!(!can_adopt_popup(
            "https://accounts.google.com/",
            OpenMode::NewWindow,
            true,
            false
        ));
        assert!(!can_adopt_popup(
            "file:///C:/Windows/win.ini",
            OpenMode::Foreground,
            true,
            false
        ));
        assert!(!can_adopt_popup(
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/options.html",
            OpenMode::Foreground,
            true,
            false
        ));
        assert!(!can_adopt_popup(
            "velocity://settings",
            OpenMode::Foreground,
            true,
            false
        ));
    }

    #[test]
    fn site_exception_applies_when_first_party_is_empty() {
        let filter = Arc::new(crate::privacy::FilterShared::default());
        filter.set_enabled(true);
        filter.set_site_protection("www.ivi.ru", false);
        let net = NetPolicy {
            filter: Some(filter),
            ..Default::default()
        };
        net.main.begin("https://www.ivi.ru/watch/123".into());
        let page = net.effective_page_url("");
        assert_eq!(page, "https://www.ivi.ru/watch/123");
        assert!(!net.would_block("https://doubleclick.net/pixel.js", &page, Kind::Script));
        // On a protected page, the same request is still blocked.
        let other = net.effective_page_url("https://news.example/");
        assert!(net.would_block("https://doubleclick.net/pixel.js", &other, Kind::Script));
    }

    #[test]
    fn find_script_traverses_shadow_dom_and_clamps_range_offsets() {
        let script = include_str!("find.js");
        assert!(script.contains("node.shadowRoot"));
        assert!(script.contains("Math.min(at, data.length)"));
        assert!(script.contains("isConnected"));
    }

    #[test]
    fn fast_host_of_matches_url_parser_and_borrows_canonical_domains() {
        let borrowed = host_of("https://cdn.ivi.ru:443/hls/segment1.ts?token=abc#frag")
            .expect("canonical https URL has a host");
        assert!(matches!(borrowed, std::borrow::Cow::Borrowed("cdn.ivi.ru")));

        let cases = [
            "https://example.com/path",
            "HTTP://Sub.Example.COM:8080/a?b=c",
            "wss://stream.vkvideo.ru/live",
            "ws://localhost:9000/socket",
            "ftp://files.example.org/pub",
            "https://example.com./trailing-dot",
            "https://user:pass@auth.example.com/login",
            "http://127.0.0.1:8080/api",
            "http://127.1/short-ipv4",
            "http://0x7f000001/hex-ipv4",
            "http://[::1]:8443/ipv6",
            "https://пример.рф/watch",
            "https://xn--e1afmkfd.xn--p1ai/watch",
            "https://xn--invalid---/bad-punycode",
            "https://example.com:/empty-port",
            "https://example.com:99999/overflow-port",
            "https://a..b.example.com/double-dot",
            "data:text/plain;base64,SGVsbG8=",
            "blob:https://example.com/550e8400-e29b-41d4-a716-446655440000",
            "about:blank",
            "chrome-extension://aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa/bg.js",
            "not a url",
            "",
        ];
        for url in cases {
            let expected = url::Url::parse(url)
                .ok()
                .and_then(|u| u.host_str().map(str::to_ascii_lowercase));
            assert_eq!(host_of(url).as_deref(), expected.as_deref(), "for {url:?}");
        }
    }

    #[test]
    fn drain_stale_callbacks_expires_timed_out_and_oldest_over_cap() {
        use std::time::{Duration, Instant};
        let base = Instant::now();
        let timeout = Duration::from_secs(30);
        let mut map: HashMap<i32, (&'static str, Instant)> = HashMap::new();
        map.insert(1, ("expired", base));
        map.insert(2, ("oldest_live", base + Duration::from_secs(20)));
        map.insert(3, ("middle_live", base + Duration::from_secs(25)));
        map.insert(4, ("newest_live", base + Duration::from_secs(30)));

        let drained = drain_stale_callbacks(&mut map, base + Duration::from_secs(35), timeout, 3);
        assert_eq!(drained, vec!["expired", "oldest_live"]);
        assert_eq!(map.len(), 2);
        assert!(map.contains_key(&3) && map.contains_key(&4));

        // Exact timeout boundary: 1ns before timeout stays, at timeout expires.
        let mut boundary: HashMap<i32, (&'static str, Instant)> = HashMap::new();
        boundary.insert(1, ("at_limit", base));
        boundary.insert(2, ("just_before", base + Duration::from_nanos(1)));
        let exact = drain_stale_callbacks(&mut boundary, base + timeout, timeout, 10);
        assert_eq!(exact, vec!["at_limit"]);
        assert!(boundary.contains_key(&2));

        // Zero cap drains everything so the caller can decide safely.
        let rest = drain_stale_callbacks(&mut map, base + Duration::from_secs(35), timeout, 0);
        assert_eq!(rest.len(), 2);
        assert!(map.is_empty());
    }

    #[test]
    fn download_target_normalizes_separators_for_windows() {
        let converted = download_target(std::path::Path::new("C:/Users/alice/Downloads/file.zip"));
        assert_eq!(converted.to_string(), r"C:\Users\alice\Downloads\file.zip");
    }

    #[test]
    fn zoom_level_handles_non_finite_and_out_of_range_factors() {
        assert_eq!(zoom_level(f64::NAN), 0.0);
        assert_eq!(zoom_level(f64::INFINITY), 0.0);
        assert_eq!(zoom_level(f64::NEG_INFINITY), 0.0);
        assert_eq!(zoom_level(0.0), 0.0);
        assert_eq!(zoom_level(-2.0), 0.0);
        assert!((zoom_level(1.0) - 0.0).abs() < 1e-12);
        assert!((zoom_level(1.2) - 1.0).abs() < 1e-12);
        assert!((zoom_level(0.0001) - zoom_level(0.01)).abs() < 1e-12);
        assert!((zoom_level(1000.0) - zoom_level(10.0)).abs() < 1e-12);
    }

    #[test]
    fn file_dialog_accept_filters_malformed_patterns_and_handles_missing_filters() {
        let accept = file_dialog_accept(
            &["image/png".into()],
            &[
                ".png; *.jpg; .; .bad*ext; .bad?ext; .a b; txt".into(),
                ".pdf;.DOCX".into(),
            ],
            &["Images".into()],
        );
        assert_eq!(
            accept,
            vec![
                ("Images".into(), "*.png;*.jpg".into()),
                ("*.pdf;*.DOCX".into(), "*.pdf;*.DOCX".into()),
            ]
        );
    }

    #[test]
    fn layout_scale_rejects_non_finite_and_non_positive_values() {
        let rect = Rect {
            x: 10.0,
            y: 20.0,
            width: 300.0,
            height: 200.0,
        };
        assert_eq!(Pixels::from_layout(rect, 0.0), Pixels::default());
        assert_eq!(Pixels::from_layout(rect, -1.5), Pixels::default());
        assert_eq!(Pixels::from_layout(rect, f64::NAN), Pixels::default());
        assert_eq!(Pixels::from_layout(rect, f64::INFINITY), Pixels::default());
    }

    #[test]
    fn closed_view_ignores_queued_commands_and_drains_pending_evals() {
        let view = prepared_view();
        let got = Rc::new(RefCell::new(Vec::new()));
        let sink = got.clone();
        view.shared.evals.borrow_mut().insert(
            1,
            (
                Box::new(move |value| sink.borrow_mut().push(value)),
                std::time::Instant::now(),
            ),
        );
        view.shared.drain_evals();
        assert_eq!(*got.borrow(), vec![String::new()]);
        assert!(view.shared.evals.borrow().is_empty());

        view.shared.closed.set(true);
        view.eval("window.x = 1");
        view.eval_in_frames("window.y = 2");
        view.load_url("https://example.com/");
        assert!(view.shared.pending.borrow().url.is_none());
        assert!(view.shared.pending.borrow().scripts.is_empty());
        assert!(view.shared.pending.borrow().frame_scripts.is_empty());
        assert!(view.shared.pending.borrow().bounds.is_none());
        assert!(!view.shared.pending.borrow().focus);
        assert!(!view.shared.pending.borrow().close);
    }

    #[test]
    fn host_of_rejects_signed_port_and_normalizes_uppercase_and_trailing_dot() {
        assert_eq!(
            host_of("https://Example.COM.:443/path").as_deref(),
            Some("example.com.")
        );
        assert_eq!(host_of("https://example.com:+443/path"), None);
        assert_eq!(
            host_of("https://example.com:0/path").as_deref(),
            Some("example.com")
        );
        assert_eq!(host_of("https://[::1]:8443/x").as_deref(), Some("[::1]"));
        assert!(matches!(
            host_of("https://cdn.example.com/a.js"),
            Some(std::borrow::Cow::Borrowed("cdn.example.com"))
        ));
    }

    #[test]
    fn reset_placed_and_closed_guard_on_eval_and_devtools() {
        let view = prepared_view();
        let bounds = Pixels {
            x: 1,
            y: 2,
            width: 300,
            height: 200,
        };
        view.shared.commands_ready.set(true);
        view.shared.placed.set(Some(bounds));
        view.set_bounds(bounds);
        assert!(view.shared.pending.borrow().bounds.is_none());

        view.reset_placed();
        assert_eq!(view.shared.placed.get(), None);
        view.set_bounds(bounds);
        assert_eq!(view.shared.pending.borrow().bounds, Some(bounds));

        // Closing rejects eval_with_result and devtools_call immediately
        // without touching pending observer or visibility state.
        view.shared.close_source.set(Some(CloseSource::Page));
        let eval_out = Rc::new(RefCell::new(None));
        let eval_slot = eval_out.clone();
        view.eval_with_result("1+1", move |res| *eval_slot.borrow_mut() = Some(res));
        assert_eq!(*eval_out.borrow(), Some(String::new()));

        let dt_out = Rc::new(RefCell::new(None));
        let dt_slot = dt_out.clone();
        view.devtools_call("Page.freeze", "{}", move |res| {
            *dt_slot.borrow_mut() = Some(res)
        });
        assert_eq!(*dt_out.borrow(), Some(Err("the page closed".into())));
        assert!(view.shared.devtools_observer.borrow().is_none());
    }
}
