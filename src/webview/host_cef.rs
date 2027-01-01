//! The browser's views on CEF (Windows).
//!
//! What does not depend on the engine - appearance, the navigation policy
//! of a tab, the kinds of data, cookies and downloads as the browser sees
//! them, the network contexts - is `webview::common`'s.

use std::{
    cell::RefCell,
    collections::{HashMap, VecDeque},
    rc::Rc,
};

pub use super::common::{
    parse_audio_message, physical_radius_px, Appearance, ContentSettings, ContentShared,
    ContentSpec, DataKinds, DownloadAction, ExtensionOrder, ExtensionPlan, ExtensionPopupSpec,
    Parent, StoredCookie, UiSpec, ViewSink, AUDIO_WATCH_SCRIPT, BACKGROUND, EXTENSION_BACKGROUND,
    LIGHT_BACKGROUND, WEBRTC_GUARD,
};
pub use super::common::{HostError, NetContext, Result};

#[path = "cef/extension_popup.rs"]
mod extension_popup;
pub use extension_popup::{create_extension_popup_view, ExtensionPopupView};

use super::{
    cef::{
        context::{Context, ContextSpec},
        view::{self as cef_view, Options, Owner, Pixels},
    },
    events::{ViewEvent, ViewId},
};
use crate::{
    browser::layout::Rect,
    navigation::{
        internal::{classify_origin, OriginKind, UrlFlavor},
        UI_PROTOCOL,
    },
    security::ipc::MAX_MESSAGE_BYTES,
};

thread_local! {
    /// CEF's request context of each network context of the browser's.
    static CONTEXTS: RefCell<HashMap<String, Rc<Context>>> = RefCell::default();
    /// Private tabs alive now: with the last one, the private contexts go,
    /// and the next private window starts with nothing.
    static PRIVATE_TABS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Counts a private tab for as long as it lives.
struct PrivateTab;

impl PrivateTab {
    fn new() -> PrivateTab {
        PRIVATE_TABS.set(PRIVATE_TABS.get() + 1);
        PrivateTab
    }
}

impl Drop for PrivateTab {
    fn drop(&mut self) {
        let left = PRIVATE_TABS.get().saturating_sub(1);
        PRIVATE_TABS.set(left);
        if left == 0 {
            CONTEXTS
                .with_borrow_mut(|contexts| contexts.retain(|key, _| !key.ends_with("#private")));
        }
    }
}

/// The native preference mirrors the validated arguments, and a guarded
/// context always keeps the strongest policy even if a switch is missing.
fn context_webrtc_policy(args: &str, guarded: bool) -> std::result::Result<String, String> {
    if guarded {
        return Ok("disable_non_proxied_udp".into());
    }
    let args = super::args::split_browser_args(args);
    let policy = args
        .iter()
        .find_map(|arg| arg.strip_prefix("--force-webrtc-ip-handling-policy="))
        .unwrap_or("default");
    match policy {
        "default"
        | "default_public_and_private_interfaces"
        | "default_public_interface_only"
        | "disable_non_proxied_udp" => Ok(policy.into()),
        _ => Err(format!("unsupported WebRTC policy: {policy}")),
    }
}

/// The addresses extensions opened as Chrome windows of the engine's own
/// (`cef::take_stray_urls`), each with the network context of the window it
/// was in. One whose context is not known, or is private, is dropped: a tab
/// in another context would reach the site through another proxy.
pub fn stray_pages() -> Vec<(String, String)> {
    super::cef::take_stray_urls()
        .into_iter()
        .filter_map(|(url, request)| {
            let request = request?;
            let name = CONTEXTS.with_borrow(|contexts| {
                contexts
                    .iter()
                    .find(|(_, context)| context.is(&request))
                    .map(|(name, context)| (name.clone(), context.private))
            });
            match name {
                Some((name, false)) => Some((url, name)),
                _ => {
                    tracing::info!(
                        "an extension's window of an unknown or private context was dropped"
                    );
                    None
                }
            }
        })
        .collect()
}

/// What a level of tracking prevention asks of Chromium itself, besides the
/// content filter's blocking of known trackers: Strict refuses third-party
/// cookies and asks pages not to track (`DNT` - only then: a header few
/// browsers send makes the user stand out).
fn apply_tracking(context: &Context, level: crate::settings::TrackingLevel) {
    use crate::settings::TrackingLevel;
    set_preferences(
        context,
        &[
            (
                "enable_do_not_track",
                serde_json::json!(level == TrackingLevel::Strict),
            ),
            (
                // Chromium's cookie controls: 0 allows, 1 blocks third-party
                // cookies.
                "profile.cookie_controls_mode",
                serde_json::json!(i32::from(level == TrackingLevel::Strict)),
            ),
        ],
    );
}

/// The engine's own form filling, as the settings say: addresses and cards
/// (`general_autofill`), and its own password manager
/// (`password_autosave`) - apart from Velocity's, which fills from its
/// vault whatever this says.
fn apply_autofill(context: &Context, autofill: bool, engine_passwords: bool) {
    set_preferences(
        context,
        &[
            ("autofill.profile_enabled", serde_json::json!(autofill)),
            ("autofill.credit_card_enabled", serde_json::json!(autofill)),
            (
                "credentials_enable_service",
                serde_json::json!(engine_passwords),
            ),
            (
                "credentials_enable_autosignin",
                serde_json::json!(engine_passwords),
            ),
        ],
    );
}

/// Sets preferences of a profile that are not already so; one the engine
/// does not have is left (it has none of the feature then either).
fn set_preferences(context: &Context, wanted: &[(&str, serde_json::Value)]) {
    for (name, value) in wanted {
        if context.preference(name).as_ref() == Some(value) {
            continue;
        }
        if let Err(err) = context.set_preference(name, value) {
            tracing::debug!(name, %err, "a preference of the engine could not be set");
        }
    }
}

/// What the engine saves without asking Velocity (an extension's downloads,
/// which no page of Velocity's has) goes to Velocity's download folder too.
fn downloads_go_to(context: &Rc<Context>, dir: &std::path::Path) {
    if dir.as_os_str().is_empty() {
        return;
    }
    let target = context.clone();
    let dir = dir.to_string_lossy().into_owned();
    context.when_ready(move |ready| {
        if ready.is_err() {
            return;
        }
        let value = serde_json::json!(dir);
        if target.preference("download.default_directory").as_ref() == Some(&value) {
            return;
        }
        if let Err(err) = target.set_preference("download.default_directory", &value) {
            tracing::debug!(%err, "the engine's download folder could not be set");
        }
    });
}

/// System `Accept-Language` header list derived from Windows' active locale.
fn default_accept_languages() -> String {
    use windows::Win32::Globalization::GetUserDefaultLocaleName;
    let mut buf = [0u16; 85];
    // SAFETY: `buf` is a writable UTF-16 buffer of length 85 (LOCALE_NAME_MAX_LENGTH).
    let len = unsafe { GetUserDefaultLocaleName(&mut buf) };
    if len > 1 {
        let locale = String::from_utf16_lossy(&buf[..(len as usize - 1)]);
        if !locale.is_empty() {
            if let Some((lang, _)) = locale.split_once('-') {
                return if lang.eq_ignore_ascii_case("en") {
                    format!("{locale},{lang}")
                } else {
                    format!("{locale},{lang},en-US,en")
                };
            }
            return format!("{locale},en-US,en");
        }
    }
    "en-US,en".to_string()
}

/// The CEF request context of a network context: its folder is the
/// context's own inside CEF's root folder. A private one is kept in memory
/// only, apart from the ordinary one: nothing of it is written, and it
/// shares no cookie or storage with it.
fn context_of(net: &NetContext, private: bool) -> Result<Rc<Context>> {
    let policy = context_webrtc_policy(&net.browser_args, net.webrtc_guarded)
        .map_err(HostError::Platform)?;
    let key = if private {
        format!("{}#private", net.name)
    } else {
        net.name.clone()
    };
    if let Some(context) = CONTEXTS.with_borrow(|contexts| contexts.get(&key).cloned()) {
        context
            .prepare_webrtc_policy(&policy)
            .map_err(HostError::Platform)?;
        return Ok(context);
    }
    let data_dir = if private {
        None
    } else {
        let folder = folder_of(net)?;
        std::fs::create_dir_all(&folder).map_err(|err| HostError::Platform(err.to_string()))?;
        Some(folder)
    };
    let context = Rc::new(
        Context::new(&ContextSpec {
            data_dir,
            languages: default_accept_languages(),
            webrtc_policy: policy,
        })
        .map_err(|err| HostError::Platform(err.to_string()))?,
    );
    CONTEXTS.with_borrow_mut(|contexts| contexts.insert(key.clone(), context.clone()));
    if !private {
        if let Ok(folder) = folder_of(net) {
            move_webview2_cookies(&net.data_dir, &folder, key);
        }
    }
    Ok(context)
}

/// Marks a CEF profile that has been given the cookies of the WebView2
/// profile before it (see [`move_webview2_cookies`]).
const COOKIES_MOVED: &str = "velocity-webview2-cookies-moved";

/// Once for each profile: the cookies of the WebView2 profile the browser
/// ran on before it had its own engine go into the CEF profile that takes
/// its place, so that the user stays signed in to sites. Read from a copy
/// on a thread of its own; put in once CEF's profile is ready. A profile
/// with no WebView2 profile before it is marked done as well; one whose
/// cookies could not be read (WebView2 still running, say) is tried again
/// at the next start.
fn move_webview2_cookies(webview2_dir: &std::path::Path, folder: &std::path::Path, key: String) {
    let marker = folder.join(COOKIES_MOVED);
    if marker.exists() {
        return;
    }
    let (from, copies) = (
        webview2_dir.to_path_buf(),
        folder.join("velocity-cookie-copies"),
    );
    let spawned = std::thread::Builder::new()
        .name("velocity-cookies-move".into())
        .spawn(move || {
            let _ = std::fs::create_dir_all(&copies);
            let read = crate::migration::read_webview2_cookies(&from, &copies);
            let _ = std::fs::remove_dir_all(&copies);
            let cookies = match read {
                Ok(cookies) => cookies,
                Err(crate::migration::ImportError::Missing(_)) => {
                    let _ = std::fs::write(&marker, b"");
                    return;
                }
                Err(err) => {
                    tracing::warn!(%err, "the cookies of the WebView2 profile could not be read");
                    return;
                }
            };
            super::cef::on_main_thread(move || {
                let Some(context) = CONTEXTS.with_borrow(|contexts| contexts.get(&key).cloned())
                else {
                    return;
                };
                let ready = context.clone();
                context.when_ready(move |outcome| {
                    if outcome.is_err() {
                        return;
                    }
                    let added = ready.add_cookies(&cookies);
                    ready.flush_cookies();
                    tracing::info!(
                        read = cookies.len(),
                        added,
                        "the cookies of the WebView2 profile went into CEF's"
                    );
                    let _ = std::fs::write(&marker, b"");
                });
            });
        });
    if let Err(err) = spawned {
        tracing::warn!(%err, "no thread to move the cookies of the WebView2 profile");
    }
}

/// The folder of a network context's ordinary profile in CEF: apart from
/// CEF's own `Default` (the global context's) - Windows does not tell
/// `default` from it, and two contexts may not share a folder - and directly
/// in CEF's root: Chromium makes profiles nowhere deeper.
fn folder_of(net: &NetContext) -> Result<std::path::PathBuf> {
    let root = super::cef::data_dir()
        .ok_or_else(|| HostError::Platform("the web engine is not started".into()))?;
    let name = net
        .data_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "default".into());
    Ok(root.join(format!("context-{name}")))
}

/// Carries out the extension plan waiting with `net`, if any, in its
/// ordinary profile, through a hidden page made in the window `parent`
/// (see `cef::extensions`).
fn carry_out_extension_plan(parent: isize, net: &mut NetContext) {
    let Ok(folder) = folder_of(net) else {
        // Not started yet: the plan waits for a view made later.
        return;
    };
    if let Err(err) = std::fs::create_dir_all(&folder) {
        tracing::warn!(%err, "the folder of a CEF profile could not be made");
        return;
    }
    // The record of what the browser gave the engine is where the browser
    // writes it once the engine has answered (`extensions_reported`): the
    // context's own folder. What the engine has is read from the engine
    // all the same, so a record of another engine's makes no difference.
    let record = net.data_dir.clone();
    let Some(order) = net.extension_order(&record) else {
        return;
    };
    match context_of(net, false) {
        Ok(context) => super::cef::extensions::carry_out(
            parent,
            context,
            order.wanted,
            order.renew,
            order.given_before,
            crate::proxy::front::login(&net.name),
            order.done,
        ),
        Err(err) => (order.done)(crate::extensions::EngineReport {
            unavailable: Some(err.to_string()),
            ..Default::default()
        }),
    }
}

/// A cookie of a view's profile, as far as the browser removes it again.
pub struct SiteCookie {
    pub name: String,
    pub domain: String,
    pub path: String,
}

impl SiteCookie {
    /// The domain it is sent to (as `cookie::Cookie` has it under WebView2).
    pub fn domain(&self) -> Option<&str> {
        Some(self.domain.as_str())
    }
}

impl NetContext {
    /// The roles of the engine's processes: CEF's are the browser's own,
    /// not one group per context, and are not told per context.
    pub fn process_kinds(&self) -> Vec<(u32, String)> {
        Vec::new()
    }

    /// Has CEF's profile of this context been made yet?
    pub fn is_started(&self) -> bool {
        CONTEXTS.with_borrow(|contexts| contexts.contains_key(&self.name))
    }
}

/// A layout rectangle (DIPs) of `parent` in its pixels.
fn pixels(parent: &tao::window::Window, rect: Rect) -> Pixels {
    Pixels::from_layout(rect, parent.scale_factor())
}

/// Pixels per DIP of a window now (it may have moved to another monitor).
fn scale_of(hwnd: isize) -> f64 {
    use windows::Win32::{Foundation::HWND, UI::HiDpi::GetDpiForWindow};
    // SAFETY: a plain query on a live window of this process.
    let dpi = unsafe { GetDpiForWindow(HWND(hwnd as *mut _)) };
    if dpi == 0 {
        1.0
    } else {
        f64::from(dpi) / 96.0
    }
}

fn hwnd_of(parent: &tao::window::Window) -> isize {
    use tao::platform::windows::WindowExtWindows;
    parent.hwnd()
}

/// Translate CEF key events into Velocity shortcuts.
fn shortcut_of(press: &cef_view::KeyPress) -> Option<crate::browser::shortcuts::KeyStroke> {
    // CEF's EVENTFLAG_SHIFT_DOWN, _CONTROL_DOWN and _ALT_DOWN.
    const SHIFT: u32 = 1 << 1;
    const CONTROL: u32 = 1 << 2;
    const ALT: u32 = 1 << 3;
    crate::browser::shortcuts::KeyStroke::from_vk(
        u32::try_from(press.key_code).ok()?,
        press.modifiers & CONTROL != 0,
        press.modifiers & SHIFT != 0,
        press.modifiers & ALT != 0,
    )
}

// ---------------------------------------------------------------------------
// UI views
// ---------------------------------------------------------------------------

/// A view showing the trusted browser UI, on CEF.
pub struct UiView {
    pub id: ViewId,
    view: cef_view::ContentView,
    parent: tao::window::WindowId,
    parent_hwnd: isize,
    cache_dir: Option<std::path::PathBuf>,
    /// Clipped to `POPUP_RADIUS_DIP`'s rounded corners (a floating popup).
    rounded: bool,
    /// Last `(width, height, scale_bits)` clipped with `SetWindowRgn`, avoiding
    /// redundant GDI allocations and full-popup redraws when only moving/relayouting.
    last_region: std::cell::Cell<Option<(i32, i32, u64)>>,
}

pub fn create_ui_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: UiSpec,
    sink: ViewSink,
) -> Result<UiView> {
    let flavor = spec.flavor;
    let url = format!("{}/{}", flavor.origin(UI_PROTOCOL), spec.document);
    let events_sink = sink.clone();
    let keys_sink = sink;
    let owner = Owner {
        events: Box::new(move |event| ui_event(flavor, &events_sink, event)),
        // The UI saves nothing.
        download_path: Box::new(|_| cef_view::DownloadDecision::Refuse),
        // The UI documents stay on their own origin, always.
        navigation: Box::new(move |request| {
            !request.main_frame || classify_origin(flavor, &request.url) == OriginKind::Ui
        }),
        shortcuts: Box::new(move |press| {
            let Some(stroke) = shortcut_of(press) else {
                return false;
            };
            if let Some(command) = crate::browser::shortcuts::resolve(stroke) {
                keys_sink.send(ViewEvent::Command(command));
                true
            } else {
                // The engine's own accelerators (find, print, reload...) do
                // nothing in the browser's UI.
                crate::browser::shortcuts::is_engine_accelerator(stroke)
            }
        }),
        net: Default::default(),
        adopt_popup: None,
    };
    let view = cef_view::ContentView::create_with(
        hwnd_of(parent.window),
        pixels(parent.window, spec.bounds),
        &url,
        &*context_of(context, false)?,
        owner,
        Options {
            chrome_style: false,
            visible: spec.visible,
            background: spec.appearance.background(),
            document_scripts: Vec::new(),
            player_exceptions: None,
        },
    );
    let _ = spec.devtools;
    let cache_dir = folder_of(context).ok();
    Ok(UiView {
        id: spec.id,
        view,
        parent: parent.window.id(),
        parent_hwnd: hwnd_of(parent.window),
        cache_dir,
        rounded: spec.rounded,
        last_region: std::cell::Cell::new(None),
    })
}

/// What the UI's page reports, as the browser takes it.
fn ui_event(flavor: UrlFlavor, sink: &ViewSink, event: cef_view::ViewEvent) {
    use cef_view::ViewEvent as Cef;
    match event {
        // Only the UI's own documents talk to the browser; the address is
        // the frame's as the browser process knows it.
        Cef::Ipc {
            source_url,
            main_frame: true,
            body,
        } if classify_origin(flavor, &source_url) == OriginKind::Ui
            && body.len() <= MAX_MESSAGE_BYTES =>
        {
            sink.send(ViewEvent::Ipc { source_url, body })
        }
        Cef::Title(title) => sink.send(ViewEvent::TitleChanged(title)),
        Cef::Created => tracing::debug!("a UI page of CEF's was made"),
        Cef::CreateFailed(err) => tracing::error!(%err, "a UI page could not be made"),
        // ERR_ABORTED: the load was ended on purpose - another document
        // asked for, or the view closed while it loaded (a window made
        // for a moved tab and closed again at once).
        Cef::LoadFailed { code: -3, .. } => {
            tracing::debug!("a UI document's load was ended before it was done")
        }
        Cef::LoadFailed { code, .. } => {
            tracing::error!(code, "a UI document did not load")
        }
        Cef::RendererGone { status, code, text } => {
            tracing::error!(status, code, %text, "the renderer of the browser's UI ended");
            sink.send(ViewEvent::ProcessFailed {
                kind: "renderer".into(),
            });
        }
        // No dialog, menu or permission of the engine's in the UI.
        _ => {}
    }
}

impl UiView {
    /// The window this view is in.
    pub fn parent(&self) -> tao::window::WindowId {
        self.parent
    }

    pub fn clear_browsing_data(
        &self,
        kinds: DataKinds,
        done: impl FnOnce(std::result::Result<(), String>) + 'static,
    ) {
        clear_data(&self.view, self.cache_dir.as_deref(), kinds, done);
    }

    /// Clears data and waits for it, at most `timeout` (on closing).
    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        let finished = Rc::new(std::cell::Cell::new(false));
        let flag = finished.clone();
        clear_data(
            &self.view,
            self.cache_dir.as_deref(),
            kinds,
            move |result| {
                if let Err(err) = result {
                    tracing::warn!(%err, "clearing browsing data failed");
                }
                flag.set(true);
            },
        );
        let deadline = std::time::Instant::now() + timeout;
        while !finished.get() && std::time::Instant::now() < deadline {
            super::cef::schedule(std::time::Duration::ZERO);
            let _ = super::cef::pump();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if !finished.get() {
            tracing::warn!("clearing browsing data did not finish in time");
        }
    }

    pub(crate) fn crash_renderer_for_selftest(&self) {
        self.view.devtools_call("Page.crash", "{}", |result| {
            if let Err(err) = result {
                tracing::debug!(%err, "toolbar renderer crash request ended");
            }
        });
    }

    pub fn eval(&self, script: &str) {
        self.view.eval(script);
    }

    /// Runs a script and passes its value as JSON to `done`.
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        self.view.eval_with_result(script, done);
    }

    /// Carries out the extension plan waiting with `context` through a
    /// hidden page in this view's window.
    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        carry_out_extension_plan(self.parent_hwnd, context);
    }

    /// Loads a document of the UI bundle (with its query) again.
    pub fn load_document(&self, flavor: UrlFlavor, document: &str) {
        self.view
            .load_url(&format!("{}/{document}", flavor.origin(UI_PROTOCOL)));
    }

    /// The background before a document renders follows the theme from the
    /// next view on; pages read the theme from the browser themselves.
    pub fn set_appearance(&self, _appearance: Appearance) {}

    pub fn set_bounds(&self, bounds: Rect) {
        let scale = scale_of(self.parent_hwnd);
        let px = Pixels::from_layout(bounds, scale);
        self.view.set_bounds(px);
        // A region fits one `(width, height, dpi)`: skip redundant GDI work
        // when the overlay merely moves or relayouts at the same size.
        if self.rounded {
            let key = (px.width, px.height, scale.to_bits());
            if self.last_region.get() != Some(key) {
                if let Some(hwnd) = self.view.hwnd() {
                    round_corners(hwnd, super::common::POPUP_RADIUS_DIP);
                    self.last_region.set(Some(key));
                }
            }
        }
    }

    pub fn set_visible(&self, visible: bool) {
        self.view.set_visible(visible);
    }

    pub fn focus(&self) {
        self.view.focus();
    }

    pub fn raise(&self) {
        self.view.raise();
    }

    pub fn open_devtools(&self) {
        self.view.open_devtools();
    }

    pub fn url(&self) -> String {
        self.view.url()
    }

    /// Outer rectangle of the view and the parent's client size, in pixels.
    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win_common::Geometry> {
        geometry(self.view.hwnd()?, parent)
    }

    /// The view's own window, once CEF has made it (for the self-test).
    pub fn native_window(&self) -> Option<isize> {
        self.view.hwnd()
    }

    pub fn is_shown(&self) -> bool {
        self.view.hwnd().is_some_and(is_shown)
    }
}

/// Clears data of the profile a view belongs to, by the DevTools protocol.
/// Site storage is cleared for origins derived from cookies, the active page,
/// and the profile's IndexedDB storage directory (covering cookie-less sites
/// and non-default ports); the cookies go after.
fn clear_data(
    view: &cef_view::ContentView,
    cache_dir: Option<&std::path::Path>,
    kinds: DataKinds,
    done: impl FnOnce(std::result::Result<(), String>) + 'static,
) {
    let mut calls: Vec<(&'static str, String)> = Vec::new();
    if kinds.cache {
        calls.push(("Network.clearBrowserCache", "{}".into()));
    }
    // Saved passwords and form data are the browser's own (its database),
    // cleared there: the engine keeps none of its own on CEF.
    if !kinds.site_storage {
        if kinds.cookies {
            calls.push(("Network.clearBrowserCookies", "{}".into()));
        }
        run_calls(view, calls, Box::new(done));
        return;
    }
    let view_for_sites = view.downgrade();
    let current_url = view.url();
    let extra_origins = indexeddb_origins(cache_dir);
    let cookies = kinds.cookies;
    view.devtools_call("Network.getAllCookies", "{}", move |answer| {
        let answer = match answer {
            Ok(answer) => answer,
            Err(err) => return done(Err(format!("Network.getAllCookies: {err}"))),
        };
        let Some(view_for_sites) = view_for_sites.upgrade() else {
            return done(Err("the page closed".into()));
        };
        let answer = zeroize::Zeroizing::new(answer);
        for origin in collect_clear_origins(&answer, &current_url, &extra_origins) {
            let params = serde_json::json!({"origin": origin, "storageTypes": "all"}).to_string();
            calls.push(("Storage.clearDataForOrigin", params));
        }
        if cookies {
            calls.push(("Network.clearBrowserCookies", "{}".into()));
        }
        run_calls(&view_for_sites, calls, Box::new(done));
    });
}

/// Parses a Chromium IndexedDB directory name (e.g.
/// `https_example.com_0.indexeddb.leveldb` or
/// `http_localhost_3000.indexeddb.leveldb`) back into its origin.
fn parse_indexeddb_origin(name: &str) -> Option<String> {
    let stem = name
        .strip_suffix(".indexeddb.leveldb")
        .or_else(|| name.strip_suffix(".indexeddb.blob"))?;
    let (scheme, rest) = stem.split_once('_')?;
    if !matches!(scheme, "http" | "https") {
        return None;
    }
    let (host, port) = rest.rsplit_once('_')?;
    if host.is_empty() || host.contains('_') {
        return None;
    }
    let port_num: u16 = (!port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()))
        .then(|| port.parse().ok())
        .flatten()?;
    let origin = if port_num == 0 {
        format!("{scheme}://{host}")
    } else {
        format!("{scheme}://{host}:{port_num}")
    };
    crate::navigation::origin_of(&origin)
}

fn indexeddb_origins(cache_dir: Option<&std::path::Path>) -> Vec<String> {
    let Some(dir) = cache_dir.map(|d| d.join("IndexedDB")) else {
        return Vec::new();
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| parse_indexeddb_origin(&entry.file_name().to_string_lossy()))
        .collect()
}

fn collect_clear_origins(
    cookie_answer: &str,
    current_url: &str,
    extra_origins: &[String],
) -> Vec<String> {
    let mut origins = cookie_origins(cookie_answer);
    if let Some(origin) = crate::navigation::origin_of(current_url) {
        origins.push(origin);
    }
    origins.extend(extra_origins.iter().cloned());
    origins.sort();
    origins.dedup();
    origins
}

/// The origins (both schemes) of the sites cookies are kept for.
fn cookie_origins(answer: &str) -> Vec<String> {
    let value: serde_json::Value = serde_json::from_str(answer).unwrap_or_default();
    let mut hosts: Vec<String> = value["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cookie| cookie["domain"].as_str())
        .map(|domain| domain.trim_start_matches('.').to_ascii_lowercase())
        .filter(|host| !host.is_empty())
        .collect();
    hosts.sort();
    hosts.dedup();
    hosts
        .into_iter()
        .flat_map(|host| {
            let formatted = if host.parse::<std::net::Ipv6Addr>().is_ok() {
                format!("[{host}]")
            } else {
                host
            };
            [
                format!("https://{formatted}"),
                format!("http://{formatted}"),
            ]
        })
        .collect()
}

/// Callback invoked when one batched DevTools call finishes.
type CallFinish = Box<dyn FnOnce(std::result::Result<(), String>)>;

/// What is done when data has been cleared (or could not be).
type Cleared = CallFinish;

const MAX_PENDING_MENUS: usize = 16;

fn insert_menu_target(
    menus: &mut HashMap<u64, cef_view::MenuTarget>,
    request: u64,
    target: cef_view::MenuTarget,
) {
    while menus.len() >= MAX_PENDING_MENUS {
        let Some(&oldest) = menus.keys().min() else {
            break;
        };
        menus.remove(&oldest);
    }
    menus.insert(request, target);
}

/// Maximum concurrent DevTools calls issued by `run_calls` so clearing data
/// for hundreds of cookie origins never overflows `cef_view`'s pending cap.
const MAX_CONCURRENT_CLEAR_CALLS: usize = 32;

/// Dispatches `items` through `start` with at most `max_in_flight` running at
/// once, invoking `done` once all complete with the first error if any failed.
fn dispatch_bounded<T: 'static>(
    items: Vec<T>,
    max_in_flight: usize,
    start: impl Fn(T, CallFinish) + 'static,
    done: Cleared,
) {
    if items.is_empty() {
        done(Ok(()));
        return;
    }
    let limit = max_in_flight.max(1);
    type StartCall<T> = Rc<dyn Fn(T, CallFinish)>;
    struct Batch<T> {
        queue: VecDeque<T>,
        in_flight: usize,
        dispatching: bool,
        error: Option<String>,
        done: Option<Cleared>,
        start: StartCall<T>,
    }
    fn pump<T: 'static>(batch_rc: &Rc<RefCell<Batch<T>>>, limit: usize) {
        // A missing host can finish synchronously. Let the active loop
        // drain the queue instead of recursing once per remaining origin.
        if batch_rc.borrow().dispatching {
            return;
        }
        batch_rc.borrow_mut().dispatching = true;
        loop {
            let (start, item) = {
                let mut batch = batch_rc.borrow_mut();
                if batch.in_flight >= limit || batch.queue.is_empty() {
                    batch.dispatching = false;
                    return;
                }
                let item = batch.queue.pop_front().expect("nonempty batch");
                batch.in_flight += 1;
                (batch.start.clone(), item)
            };
            let batch_for_cb = batch_rc.clone();
            start(
                item,
                Box::new(move |result| {
                    let finished = {
                        let mut batch = batch_for_cb.borrow_mut();
                        batch.in_flight -= 1;
                        if let Err(err) = result {
                            batch.error.get_or_insert(err);
                        }
                        if batch.in_flight == 0 && batch.queue.is_empty() {
                            batch.done.take().map(|done| (done, batch.error.take()))
                        } else {
                            None
                        }
                    };
                    if let Some((done, error)) = finished {
                        done(error.map_or(Ok(()), Err));
                    } else {
                        pump(&batch_for_cb, limit);
                    }
                }),
            );
        }
    }
    let batch = Rc::new(RefCell::new(Batch {
        queue: items.into(),
        in_flight: 0,
        dispatching: false,
        error: None,
        done: Some(done),
        start: Rc::new(start),
    }));
    pump(&batch, limit);
}

/// Makes the calls in bounded batches; `done` once all have answered, with
/// the first error if any failed.
fn run_calls(view: &cef_view::ContentView, calls: Vec<(&'static str, String)>, done: Cleared) {
    let view = view.downgrade();
    dispatch_bounded(
        calls,
        MAX_CONCURRENT_CLEAR_CALLS,
        move |(method, params), finish| {
            let Some(view) = view.upgrade() else {
                return finish(Err("the page closed".into()));
            };
            view.devtools_call(method, &params, move |result| {
                finish(result.map(|_| ()).map_err(|err| format!("{method}: {err}")));
            });
        },
        done,
    );
}

/// Outer rectangle of a view's window and the parent's client size.
fn geometry(
    hwnd: isize,
    parent: windows::Win32::Foundation::HWND,
) -> Option<super::win_common::Geometry> {
    use windows::Win32::{
        Foundation::{HWND, RECT},
        UI::WindowsAndMessaging::{GetClientRect, GetWindowRect},
    };
    let mut rect = RECT::default();
    let mut client = RECT::default();
    // SAFETY: both are live windows of this process.
    unsafe {
        GetWindowRect(HWND(hwnd as *mut _), &mut rect).ok()?;
        GetClientRect(parent, &mut client).ok()?;
    }
    Some((
        (
            rect.left,
            rect.top,
            rect.right - rect.left,
            rect.bottom - rect.top,
        ),
        (client.right - client.left, client.bottom - client.top),
    ))
}

fn is_shown(hwnd: isize) -> bool {
    use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::IsWindowVisible};
    // SAFETY: a plain query on a live window of this process.
    unsafe { IsWindowVisible(HWND(hwnd as *mut _)).as_bool() }
}

/// Clips a window to rounded corners, as its page draws them.
fn round_corners(hwnd: isize, radius_dip: f64) {
    use windows::Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, SetWindowRgn, HGDIOBJ},
        UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::GetClientRect},
    };
    let hwnd = HWND(hwnd as *mut _);
    // SAFETY: GDI calls on a live window of this process; a region the
    // window took is its own, one it refused is freed here.
    unsafe {
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_err() {
            return;
        }
        let ellipse = 2 * physical_radius_px(radius_dip, GetDpiForWindow(hwnd));
        let region = CreateRoundRectRgn(
            0,
            0,
            rect.right.max(1),
            rect.bottom.max(1),
            ellipse,
            ellipse,
        );
        if region.is_invalid() {
            return;
        }
        if SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ::from(region));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{cef_view, cookie_origins, TabState};
    use std::rc::Rc;

    #[test]
    fn cancellation_never_publishes_a_partial_file_as_complete() {
        use crate::webview::events::DownloadEvent;
        let mut item = cef_view::DownloadState {
            id: 8,
            url: String::new(),
            path: "video.mp4.crdownload".into(),
            mime: String::new(),
            received: 128,
            total: 512,
            complete: false,
            canceled: true,
            paused: false,
            interrupted: None,
        };
        assert_eq!(
            super::download_update(&item),
            DownloadEvent::Finished {
                key: 8,
                path: None,
                success: false,
                cancelled: true,
                error: None,
                received_bytes: 128,
                total_bytes: 512,
            }
        );
        item.canceled = false;
        item.interrupted = Some(21);
        assert!(matches!(
            super::download_update(&item),
            DownloadEvent::Progress { interrupted: Some(reason), .. } if reason == "timeout"
        ));
    }

    #[test]
    fn failed_creation_releases_tab_callbacks_without_a_close_event() {
        let state = Rc::new(TabState::default());
        let observer = Rc::downgrade(&state);
        let held = state.clone();
        let owner = cef_view::Owner {
            events: Box::new(move |_| assert!(held.page().is_some())),
            download_path: Box::new(|_| cef_view::DownloadDecision::Refuse),
            navigation: Box::new(|_| false),
            shortcuts: Box::new(|_| false),
            net: Default::default(),
            adopt_popup: None,
        };
        let page = cef_view::ContentView::prepare(owner, false);
        *state.page.borrow_mut() = page.downgrade();
        let weak = page.downgrade();
        drop(state);
        assert!(weak.upgrade().is_some());
        assert!(observer.upgrade().and_then(|state| state.page()).is_some());
        drop(page);
        assert!(weak.upgrade().is_none());
        assert!(observer.upgrade().is_none());
    }

    #[test]
    fn indexeddb_and_active_origins_extend_cookie_clearing() {
        assert_eq!(
            super::parse_indexeddb_origin("https_app.example_0.indexeddb.leveldb").as_deref(),
            Some("https://app.example")
        );
        assert_eq!(
            super::parse_indexeddb_origin("http_localhost_3000.indexeddb.leveldb").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            super::parse_indexeddb_origin("file__0.indexeddb.leveldb"),
            None
        );
        let merged = super::collect_clear_origins(
            r#"{"cookies":[{"domain":"a.test"}]}"#,
            "http://localhost:5173/app",
            &["https://cookieless.example".to_string()],
        );
        assert!(merged.contains(&"https://a.test".to_string()));
        assert!(merged.contains(&"http://localhost:5173".to_string()));
        assert!(merged.contains(&"https://cookieless.example".to_string()));
    }

    #[test]
    fn same_origin_spa_address_updates_even_while_loading() {
        assert!(super::should_emit_address_change(
            false,
            "https://a.example/1",
            "https://b.example/2"
        ));
        assert!(super::should_emit_address_change(
            true,
            "https://a.example/1",
            "https://a.example/2"
        ));
        assert!(!super::should_emit_address_change(
            true,
            "https://a.example/1",
            "https://b.example/2"
        ));
        assert!(!super::should_emit_address_change(
            false,
            "https://a.example/1",
            "https://a.example/1"
        ));
    }

    #[test]
    fn the_sites_of_cookies_are_their_origins_once() {
        let answer = r#"{"cookies":[{"domain":".Example.com"},{"domain":"example.com"},{"domain":"a.test"}]}"#;
        assert_eq!(
            cookie_origins(answer),
            vec![
                "https://a.test",
                "http://a.test",
                "https://example.com",
                "http://example.com"
            ]
        );
    }
}

// ---------------------------------------------------------------------------
// Tabs
// ---------------------------------------------------------------------------

/// What a tab's page has told so far that the browser asks about later.
#[derive(Default)]
struct TabState {
    /// Shared by layout and CEF callbacks. Dragging a tab changes its owner.
    parent_hwnd: std::cell::Cell<isize>,
    can_go_back: std::cell::Cell<bool>,
    can_go_forward: std::cell::Cell<bool>,
    muted: std::cell::Cell<bool>,
    /// Right clicks waiting for the browser's choice from its menu.
    menus: RefCell<HashMap<u64, cef_view::MenuTarget>>,
    /// Downloads reported as started.
    downloads: RefCell<std::collections::HashSet<u32>>,
    /// Requests the content filter stopped (from CEF's IO thread), for the
    /// browser's count; handed over with the page's next event.
    blocked: std::sync::Arc<std::sync::Mutex<Vec<String>>>,
    /// The view owns the event handler that holds this state. Creation
    /// failures have no on_before_close callback to break an ownership cycle.
    page: RefCell<cef_view::WeakContentView>,
    /// Only external web documents may receive a user-selected media override.
    web_document: std::cell::Cell<bool>,
    scheme: std::cell::Cell<Option<bool>>,
    applied_scheme: std::cell::Cell<Option<bool>>,
    /// Navigations the policy refused, as many as a failed load has been
    /// told about.
    denied_seen: std::cell::Cell<u64>,
    loading: std::cell::Cell<bool>,
    /// Frame URLs currently reporting active audio playback (bounded).
    audible_sources: RefCell<std::collections::HashSet<String>>,
    /// Whether a favicon fetch was already triggered for the current site.
    favicon_requested: std::cell::Cell<bool>,
    favicon_site: RefCell<Option<super::icons::IconSite>>,
    icon_requests: RefCell<super::icons::IconRequests>,
}

impl TabState {
    fn request_icons(&self, urls: &[String], sink: &ViewSink) {
        let Some(page) = self.page() else { return };
        if super::icons::pause_icon_requests(page.main_response().status()) {
            return;
        }
        let url = page.url();
        let candidates = super::icons::icon_candidates(&url, urls);
        let request = self.icon_requests.borrow_mut().begin(&url, &candidates);
        if let Some(request) = request {
            *self.favicon_site.borrow_mut() = super::icons::site_of(&url);
            self.favicon_requested.set(true);
            fetch_first_icon(page, candidates, Vec::new(), request, sink.clone());
        }
    }

    fn set_document(&self, url: &str) {
        self.web_document.set(crate::navigation::is_web_url(url));
        self.apply_scheme();
    }

    fn set_appearance(&self, appearance: Appearance) {
        self.scheme
            .set(appearance.website_theme.override_dark(appearance.dark));
        self.apply_scheme();
    }

    fn apply_scheme(&self) {
        let desired = self.scheme.get().filter(|_| self.web_document.get());
        // Native is the default. Do not send DevTools commands on normal
        // navigation or when a change to the toolbar leaves this setting alone.
        if self.applied_scheme.get() == desired {
            return;
        }
        if let Some(page) = self.page().filter(|p| p.is_created()) {
            self.applied_scheme.set(desired);
            page.set_color_scheme(desired);
        }
    }

    /// Release the borrow before a CEF call can re-enter the event handler.
    fn page(&self) -> Option<cef_view::ContentView> {
        self.page.borrow().upgrade()
    }

    /// Updates active audio playback for `source_url`; returns `Some(audible)`
    /// only when the tab's aggregate audible state flips.
    fn update_audible(&self, source_url: &str, playing: bool) -> Option<bool> {
        const MAX_AUDIBLE_SOURCES: usize = 16;
        let mut sources = self.audible_sources.borrow_mut();
        let was_audible = !sources.is_empty();
        if playing {
            if sources.len() < MAX_AUDIBLE_SOURCES {
                sources.insert(source_url.to_string());
            }
        } else {
            sources.remove(source_url);
        }
        let now_audible = !sources.is_empty();
        (now_audible != was_audible).then_some(now_audible)
    }

    /// Clears all frame audio state on top-level document commit; returns
    /// whether the tab was previously audible.
    fn clear_audible(&self) -> bool {
        let mut sources = self.audible_sources.borrow_mut();
        let was_audible = !sources.is_empty();
        sources.clear();
        was_audible
    }
}

/// A tab's page, on CEF.
pub struct ContentView {
    pub id: ViewId,
    view: cef_view::ContentView,
    pub shared: Rc<ContentShared>,
    _live: super::common::LiveView,
    state: Rc<TabState>,
    cache_dir: Option<std::path::PathBuf>,
    last_bounds: std::cell::Cell<Option<Pixels>>,
    visible: std::cell::Cell<bool>,
    layout_epoch: std::cell::Cell<u64>,
    _private: Option<PrivateTab>,
}

pub fn create_content_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: ContentSpec,
    sink: ViewSink,
) -> Result<ContentView> {
    create_page_view(parent, context, spec, sink, None, Vec::new())
}

const PENDING_POPUP_TTL: std::time::Duration = std::time::Duration::from_secs(30);

thread_local! {
    /// Popup views prepared synchronously inside CEF's `on_before_popup` and
    /// waiting for `BrowserWindow` to attach them on the very next event turn.
    static PENDING_POPUPS: RefCell<HashMap<u64, (ContentView, std::time::Instant)>> =
        RefCell::default();
    static NEXT_POPUP_TOKEN: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

fn prune_pending_popups(pending: &mut HashMap<u64, (ContentView, std::time::Instant)>) {
    let now = std::time::Instant::now();
    pending.retain(|_, (_, created)| now.saturating_duration_since(*created) < PENDING_POPUP_TTL);
}

/// Claims a popup view stashed during `on_before_popup`.
pub fn take_pending_popup(token: u64) -> Option<ContentView> {
    PENDING_POPUPS.with(|pending| {
        let mut pending = pending.borrow_mut();
        prune_pending_popups(&mut pending);
        pending.remove(&token).map(|(view, _)| view)
    })
}

/// Blueprint shared by a regular content tab so `window.open()` popups it
/// spawns inherit the exact same context, scripts, and runtime style.
#[derive(Clone)]
struct PopupBlueprint {
    context_name: String,
    cache_dir: Option<std::path::PathBuf>,
    settings: ContentSettings,
    flavor: UrlFlavor,
    private: bool,
    live: Rc<std::cell::Cell<usize>>,
    options: Options,
}

fn client_bounds_of(hwnd: isize) -> Pixels {
    use windows::Win32::{
        Foundation::{HWND, RECT},
        UI::WindowsAndMessaging::GetClientRect,
    };
    let mut rect = RECT::default();
    // SAFETY: `hwnd` is the parent window of the tab.
    let ok = unsafe { GetClientRect(HWND(hwnd as *mut _), &mut rect).is_ok() };
    if ok && rect.right > rect.left && rect.bottom > rect.top {
        Pixels {
            x: 0,
            y: 0,
            width: rect.right - rect.left,
            height: rect.bottom - rect.top,
        }
    } else {
        Pixels {
            x: 0,
            y: 0,
            width: 800,
            height: 600,
        }
    }
}

/// A popup shares tab downloads and network policy, but its main frame and
/// IPC are restricted to the extension whose toolbar button opened it.
/// Bind one document's navigation, downloads and network policy independently
/// of who initiates browser creation. A web-initiated view must not inherit
/// the opener's navigation attribution or pending callbacks.
#[allow(clippy::too_many_arguments)]
fn page_owner(
    parent_hwnd: isize,
    context_name: &str,
    settings: &ContentSettings,
    flavor: UrlFlavor,
    initial_url: Option<&str>,
    sink: ViewSink,
    extension: Option<&str>,
    popup: Option<PopupBlueprint>,
) -> (Owner, Rc<ContentShared>, Rc<TabState>) {
    use crate::security::attribution::Attribution;
    let shared = Rc::new(ContentShared {
        current_url: RefCell::new(String::new()),
        pending_url: RefCell::new(String::new()),
        frame_navigations: crate::privacy::FrameNavigations::default(),
        filter: settings.filter.clone(),
        attribution: Attribution::new(flavor, initial_url),
        focus_requested: std::cell::Cell::new(None),
        file_urls_enabled: std::cell::Cell::new(settings.file_urls),
        rejected_messages: std::cell::Cell::new(0),
        denied_navigations: std::cell::Cell::new(0),
        download_dir: Rc::new(RefCell::new(settings.download_dir.clone())),
        ask_download_location: Rc::new(std::cell::Cell::new(settings.ask_download_location)),
        active_downloads: std::cell::Cell::new(0),
        flavor,
    });
    // CEF tells how each navigation came about (`on_before_browse`): a
    // return to an internal page through the history is told from a page's
    // attempt to get there.
    shared.attribution.set_kind_reported();
    let state = Rc::new(TabState::default());
    state.parent_hwnd.set(parent_hwnd);
    state.set_appearance(settings.appearance);
    if let Some(url) = initial_url {
        state.set_document(url);
    }

    let owner = {
        let events_shared = shared.clone();
        let events_state = state.clone();
        let events_sink = sink.clone();
        let nav_shared = shared.clone();
        let nav_sink = sink.clone();
        let dl_shared = shared.clone();
        let dl_sink = sink.clone();
        let keys_sink = sink.clone();
        let popup_sink = sink;
        let popup_shared = shared.clone();
        let popup_state = state.clone();
        let blocked = state.blocked.clone();
        let ipc_extension = extension.map(str::to_owned);
        let nav_extension = ipc_extension.clone();
        let adopt_popup: Option<cef_view::AdoptPopup> = if extension.is_none() {
            popup.map(|bp| -> cef_view::AdoptPopup {
                Box::new(move |url, mode| {
                    // Never give an external page a `window.opener` reference
                    // back to an internal `velocity://` or local document.
                    if !crate::navigation::is_web_url(&popup_shared.current_url.borrow()) {
                        return None;
                    }
                    let parent_hwnd = popup_state.parent_hwnd.get();
                    if parent_hwnd == 0 {
                        return None;
                    }
                    if PENDING_POPUPS.with(|pending| {
                        let mut pending = pending.borrow_mut();
                        prune_pending_popups(&mut pending);
                        pending.len() >= 4
                    }) {
                        return None;
                    }
                    let child_id = crate::webview::events::next_view_id();
                    let child_sink = popup_sink.fork_for_view(child_id)?;
                    // Pass `initial_url: None` so the popup's navigation is
                    // always attributed as page-initiated, never browser-initiated.
                    let (child_owner, child_shared, child_state) = page_owner(
                        parent_hwnd,
                        &bp.context_name,
                        &bp.settings,
                        bp.flavor,
                        None,
                        child_sink,
                        None,
                        Some(bp.clone()),
                    );
                    // The popup blueprint predates live changes in settings.
                    child_state.scheme.set(popup_state.scheme.get());
                    child_state.set_document(url);
                    let child_view = cef_view::ContentView::prepare(child_owner, false);
                    *child_state.page.borrow_mut() = child_view.downgrade();
                    let host_view = ContentView {
                        id: child_id,
                        view: child_view.clone(),
                        shared: child_shared,
                        _live: super::common::LiveView::new(&bp.live),
                        state: child_state,
                        cache_dir: bp.cache_dir.clone(),
                        last_bounds: std::cell::Cell::new(None),
                        visible: std::cell::Cell::new(false),
                        layout_epoch: std::cell::Cell::new(0),
                        _private: bp.private.then(PrivateTab::new),
                    };
                    let token = NEXT_POPUP_TOKEN.with(|next| {
                        let current = next.get();
                        next.set(current.wrapping_add(1).max(1));
                        current
                    });
                    PENDING_POPUPS.with(|pending| {
                        pending
                            .borrow_mut()
                            .insert(token, (host_view, std::time::Instant::now()));
                    });
                    super::cef::on_main_thread_after(PENDING_POPUP_TTL, || {
                        PENDING_POPUPS.with(|pending| {
                            prune_pending_popups(&mut pending.borrow_mut());
                        });
                    });
                    popup_sink.send(ViewEvent::PopupAttached {
                        token,
                        url: if url.is_empty() {
                            "about:blank".to_string()
                        } else {
                            url.to_string()
                        },
                        mode,
                    });
                    let mut options = bp.options.clone();
                    options.visible = false;
                    Some(cef_view::AdoptedPopup {
                        view: child_view,
                        parent: parent_hwnd,
                        bounds: client_bounds_of(parent_hwnd),
                        options,
                    })
                })
            })
        } else {
            None
        };
        Owner {
            events: Box::new(move |event| {
                if let (
                    Some(extension),
                    cef_view::ViewEvent::Ipc {
                        source_url, body, ..
                    },
                ) = (&ipc_extension, &event)
                {
                    if let Some(event) = extension_popup::ipc_event(extension, source_url, body) {
                        events_sink.send(event);
                    }
                    return;
                }
                // The permission event carries no proof of a user gesture.
                // Deny the popup's request immediately so no callback hangs.
                if let (Some(_), cef_view::ViewEvent::Permission { id, kind, .. }) =
                    (&ipc_extension, &event)
                {
                    let allowed =
                        crate::browser::window::extension_popup::extension_window_permission(
                            kind, false,
                        );
                    if let Some(page) = events_state.page() {
                        page.resolve_permission(*id, Some(allowed));
                    }
                    return;
                }
                match &event {
                    cef_view::ViewEvent::FileDialog { .. } if ipc_extension.is_some() => {
                        events_sink.send(ViewEvent::FileDialogOpening)
                    }
                    cef_view::ViewEvent::Closed => {
                        let page = events_state.page();
                        if ipc_extension.is_some() || page.is_some_and(|p| p.closed_by_page()) {
                            events_sink.send(ViewEvent::CloseRequested);
                        }
                    }
                    _ => {}
                }
                tab_event(
                    &events_shared,
                    &events_state,
                    &events_sink,
                    events_state.parent_hwnd.get(),
                    event,
                )
            }),
            download_path: Box::new(move |offer| download_decision(&dl_shared, &dl_sink, offer)),
            navigation: Box::new(move |request| {
                if !request.main_frame {
                    return true;
                }
                if let Some(extension) = &nav_extension {
                    return extension_popup::navigate(extension, request, &nav_sink);
                }
                use crate::security::attribution::NavKind;
                if !nav_shared.on_navigation(&nav_sink, request.url.clone()) {
                    return false;
                }
                let kind = if request.back_forward {
                    NavKind::BackOrForward
                } else if request.reload {
                    NavKind::Reload
                } else {
                    NavKind::NewDocument
                };
                nav_shared.confirm(&nav_sink, &request.url, kind, request.redirect)
            }),
            shortcuts: Box::new(move |press| {
                let Some(stroke) = shortcut_of(press) else {
                    return false;
                };
                match crate::browser::shortcuts::resolve(stroke) {
                    Some(command) => {
                        keys_sink.send(ViewEvent::Command(command));
                        true
                    }
                    None => false,
                }
            }),
            net: std::sync::Arc::new(cef_view::NetPolicy {
                filter: Some(settings.filter.clone()),
                blocked: Some(Box::new(move |request| {
                    if let Ok(mut blocked) = blocked.lock() {
                        if blocked.len() < 1000 {
                            blocked.push(request.url);
                        }
                    }
                })),
                proxy_login: crate::proxy::front::login(context_name),
                // A tab bound to a proxy: CEF has one proxy, the profile's
                // gateway (see `start_engine`), so the tab's requests are
                // refused rather than sent around its proxy.
                refuse_network: context_name != crate::tabs::DEFAULT_CONTEXT
                    && !crate::proxy::front::is_started(),
                ..Default::default()
            }),
            adopt_popup,
        }
    };
    (owner, shared, state)
}

fn create_page_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: ContentSpec,
    sink: ViewSink,
    extension: Option<String>,
    // Scripts of the page beside the browser's own, from its documents'
    // start (an extension window's `chrome.windows`).
    extra_scripts: Vec<String>,
) -> Result<ContentView> {
    let options = Options {
        // Chrome's runtime for an extension's window, and for the tabs
        // of a profile where an extension runs: chrome.tabs, sendMessage
        // and the rest of what an extension asks about tabs know only
        // pages of Chrome's runtime. A private tab runs none. (What the
        // self-test once took for such tabs going around a proxy was an
        // ordinary tab's own icon request, counted with the proxy's, and
        // WebRTC before its policy was the profile's.)
        // Only where an extension runs: a tab of Chrome's runtime costs
        // the browser more while idle (services of Chrome's per tab).
        chrome_style: extension.is_some()
            || (context.extensions && spec.settings.extensions_run && !spec.private),
        visible: spec.visible,
        background: if extension.is_some() {
            EXTENSION_BACKGROUND
        } else {
            super::common::WEB_BACKGROUND
        },
        player_exceptions: if extension.is_none() {
            spec.settings.filter.player_exceptions()
        } else {
            None
        },
        document_scripts: {
            let mut scripts = Vec::new();
            if extension.is_some() {
                scripts.push(extension_popup::FOCUS_SCRIPT.to_string());
            }
            scripts.extend(extra_scripts);
            // WebRTC kept to the proxy where the context promises it
            // (the engine's switch is the profile's, one for all).
            if context.webrtc_guarded {
                scripts.push(WEBRTC_GUARD.to_string());
            }
            // The password helper, from the document's start: it checks
            // itself that it runs once, in a web page's top frame.
            if spec.settings.password_assist {
                scripts.push(crate::passwords::assist::page_script(!spec.private));
            }
            // Link Peek, Smart Selection, and passive audio playback reporting
            // for ordinary web tabs (never injected into extension windows).
            if extension.is_none() {
                scripts.push(AUDIO_WATCH_SCRIPT.to_string());
                if let Some(script) = &spec.settings.page_tools {
                    scripts.push(script.clone());
                }
            }
            scripts
        },
    };
    let cache_dir = (!spec.private).then(|| folder_of(context).ok()).flatten();
    let popup = extension.is_none().then(|| PopupBlueprint {
        context_name: context.name.clone(),
        cache_dir: cache_dir.clone(),
        settings: spec.settings.clone(),
        flavor: spec.flavor,
        private: spec.private,
        live: context.live.clone(),
        options: Options {
            visible: false,
            ..options.clone()
        },
    });
    let (owner, shared, state) = page_owner(
        hwnd_of(parent.window),
        &context.name,
        &spec.settings,
        spec.flavor,
        spec.url.as_deref(),
        sink,
        extension.as_deref(),
        popup,
    );
    let url = spec.url.clone().unwrap_or_else(|| "about:blank".into());
    let request_context = context_of(context, spec.private)?;
    downloads_go_to(&request_context, &spec.settings.download_dir);
    let target = request_context.clone();
    let (level, autofill, engine_passwords) = (
        spec.settings.tracking,
        spec.settings.general_autofill,
        spec.settings.password_autosave,
    );
    request_context.when_ready(move |ready| {
        if ready.is_ok() {
            apply_tracking(&target, level);
            apply_autofill(&target, autofill, engine_passwords);
        }
    });
    let view = cef_view::ContentView::create_with(
        hwnd_of(parent.window),
        pixels(parent.window, spec.bounds),
        &url,
        &request_context,
        owner,
        options,
    );
    *state.page.borrow_mut() = view.downgrade();
    // A plan left before the context had a view is carried out now. A
    // private tab's profile runs no extensions, and an extension's window
    // leaves plans to the others.
    if !spec.private && extension.is_none() {
        carry_out_extension_plan(hwnd_of(parent.window), context);
    }
    Ok(ContentView {
        id: spec.id,
        view,
        shared,
        _live: super::common::LiveView::new(&context.live),
        state,
        cache_dir,
        last_bounds: std::cell::Cell::new(None),
        visible: std::cell::Cell::new(spec.visible),
        layout_epoch: std::cell::Cell::new(0),
        _private: spec.private.then(PrivateTab::new),
    })
}

/// Where a download goes: a store's extension package goes to the
/// browser, otherwise the folder (or the user's choice) decides.
fn download_decision(
    shared: &ContentShared,
    sink: &ViewSink,
    offer: &cef_view::DownloadOffer,
) -> cef_view::DownloadDecision {
    use super::events::DownloadEvent;
    if offer.image_save {
        // Explicit Save As always asks, even with automatic downloads.
        // Never feed an image response into the extension installer.
        return cef_view::DownloadDecision::Ask;
    }
    let page = shared.current_url.borrow().clone();
    if let Some(package) =
        crate::extensions::webstore::store_package(&offer.url, &offer.suggested_name, &page)
    {
        sink.send(ViewEvent::Download(DownloadEvent::StorePackage {
            id: package.id,
            store: package.store,
        }));
        return cef_view::DownloadDecision::Refuse;
    }
    if shared.ask_download_location.get() {
        return cef_view::DownloadDecision::Ask;
    }
    let dir = shared.download_dir.borrow().clone();
    let _ = std::fs::create_dir_all(&dir);
    let name = if offer.suggested_name.is_empty() {
        "download".to_string()
    } else {
        offer.suggested_name.clone()
    };
    cef_view::DownloadDecision::Save(crate::downloads::DownloadTarget::reserve(&dir, &name))
}

fn download_update(download: &cef_view::DownloadState) -> super::events::DownloadEvent {
    use super::events::DownloadEvent;
    let key = u64::from(download.id);
    if download.complete || download.canceled {
        // CEF can report a partial file even on cancellation. Only a
        // completed transfer has a final path suitable for opening.
        return DownloadEvent::Finished {
            key,
            path: download
                .complete
                .then(|| download.path.to_string_lossy().into_owned()),
            success: download.complete,
            cancelled: download.canceled,
            error: None,
            received_bytes: download.received,
            total_bytes: download.total,
        };
    }
    let interrupted = download.interrupted.map(|reason| {
        // CEF uses Chromium's codes. Translate to the keys
        // shared by the downloads page and toolbar popup.
        match reason {
            1 | 10 | 13..=15 => "file",
            2 => "access_denied",
            3 => "disk_full",
            5 => "name_too_long",
            6 => "too_large",
            7 => "virus",
            11 => "policy",
            12 => "security_check",
            20 | 22 | 24 => "network",
            21 => "timeout",
            23 | 30 | 31 => "server",
            33 | 38 => "server_file",
            34 | 36 => "no_permission",
            35 => "certificate",
            _ => return format!("cef_interrupt_reason_{reason}"),
        }
        .to_owned()
    });
    DownloadEvent::Progress {
        key,
        received_bytes: download.received,
        total_bytes: download.total,
        paused: download.paused,
        interrupted,
    }
}

/// Allow address-bar updates when idle, or for same-origin SPA history
/// changes (`pushState`/`replaceState`) while subresources/beacons keep
/// `loading == true`. Cross-origin pre-commit navigations still wait for
/// `Committed`.
fn should_emit_address_change(loading: bool, current: &str, next: &str) -> bool {
    if current == next {
        return false;
    }
    if !loading {
        return true;
    }
    let cur_origin = crate::navigation::origin_of(current);
    cur_origin.is_some() && cur_origin == crate::navigation::origin_of(next)
}

/// What a tab's page reports, as the browser takes it.
fn tab_event(
    shared: &ContentShared,
    state: &TabState,
    sink: &ViewSink,
    parent_hwnd: isize,
    event: cef_view::ViewEvent,
) {
    use super::events::DownloadEvent;
    use cef_view::ViewEvent as Cef;
    // What the content filter stopped since the last event.
    let blocked: Vec<String> = state
        .blocked
        .lock()
        .map(|mut blocked| std::mem::take(&mut *blocked))
        .unwrap_or_default();
    for url in blocked {
        sink.send(ViewEvent::Blocked { url });
    }
    match event {
        Cef::Created => state.apply_scheme(),
        Cef::CreateFailed(err) => {
            tracing::error!(%err, "a tab's page could not be made");
            sink.send(ViewEvent::ProcessFailed {
                kind: "not made".into(),
            });
        }
        Cef::Ipc {
            source_url,
            main_frame,
            body,
        } => match classify_ipc_message(
            shared.flavor,
            &shared.attribution,
            &source_url,
            main_frame,
            &body,
        ) {
            IpcOutcome::Login(message) => {
                sink.send(ViewEvent::Login {
                    source_url,
                    message,
                });
                let mut body = body;
                zeroize::Zeroize::zeroize(&mut body);
            }
            IpcOutcome::Tool(tool) => sink.send(ViewEvent::PageTool(tool)),
            IpcOutcome::Audio(playing) => {
                if let Some(audible) = state.update_audible(&source_url, playing) {
                    sink.send(ViewEvent::Audio { audible });
                }
            }
            IpcOutcome::Trusted => {
                sink.send(ViewEvent::Ipc { source_url, body });
            }
            IpcOutcome::Rejected => {
                shared
                    .rejected_messages
                    .set(shared.rejected_messages.get().saturating_add(1));
            }
        },
        // The address is the browser's once a document is there (CEF tells
        // it before, for a navigation that may yet be refused): at a
        // commit, and within a page while nothing loads (its history API).
        Cef::Committed(url) => {
            state.set_document(&url);
            if state.clear_audible() {
                sink.send(ViewEvent::Audio { audible: false });
            }
            state.icon_requests.borrow_mut().reset();
            let new_site = super::icons::site_of(&url);
            if *state.favicon_site.borrow() != new_site {
                *state.favicon_site.borrow_mut() = new_site;
                state.favicon_requested.set(false);
            }
            *shared.current_url.borrow_mut() = url.clone();
            sink.send(ViewEvent::UrlChanged { url });
        }
        Cef::Address(url) => {
            let emit = {
                let current = shared.current_url.borrow();
                should_emit_address_change(state.loading.get(), &current, &url)
            };
            if emit {
                *shared.current_url.borrow_mut() = url.clone();
                sink.send(ViewEvent::UrlChanged { url });
            }
        }
        Cef::FaviconUrls(urls) => {
            if !urls.is_empty() || !state.favicon_requested.get() {
                state.request_icons(&urls, sink);
            }
        }
        Cef::Title(title) => sink.send(ViewEvent::TitleChanged(title)),
        Cef::Loading {
            loading,
            can_go_back,
            can_go_forward,
        } => {
            state.loading.set(loading);
            state.can_go_back.set(can_go_back);
            state.can_go_forward.set(can_go_forward);
            sink.send(ViewEvent::HistoryChanged {
                can_go_back,
                can_go_forward,
            });
            let url = shared.current_url.borrow().clone();
            if loading {
                sink.send(ViewEvent::LoadStarted { url });
            } else {
                // Pages without `<link rel="icon">` (or redirects where CEF
                // does not emit `on_favicon_urlchange`) still need `/favicon.ico`.
                if !state.favicon_requested.get() {
                    state.request_icons(&[], sink);
                }
                sink.send(ViewEvent::LoadFinished { url });
            }
        }
        Cef::Loaded(status) => {
            let url = shared.current_url.borrow().clone();
            // Even internal error pages can embed the full navigation URL.
            // Keep addresses and free-form engine errors out of the log.
            tracing::debug!(
                status,
                https = url.starts_with("https://"),
                "a tab's page loaded"
            );
            // Only a matching empty HTTP response calls for an error page.
            // Keep the site's own document when it supplied one.
            let empty_url = state
                .page()
                .and_then(|page| page.main_response().empty_error_url(status));
            let empty_error = empty_url.is_some();
            let url = if let Some(asked) = empty_url {
                *shared.current_url.borrow_mut() = asked.clone();
                sink.send(ViewEvent::UrlChanged { url: asked.clone() });
                asked
            } else {
                url
            };
            sink.send(ViewEvent::NavResult {
                url,
                success: !empty_error,
                error_status: 0,
                http_status: status,
                superseded: false,
                engine_error_page: empty_error,
            });
        }
        Cef::LoadFailed { code, url, .. } => {
            tracing::debug!(code, "a tab's page did not load");
            let http_status = state
                .page()
                .as_ref()
                .map_or(0, |page| page.main_response().failure_status(&url));
            // Treat a policy refusal as a cancellation so an error page
            // does not replace the current document.
            let denied = shared.denied_navigations.get();
            let refused = denied > state.denied_seen.replace(denied);
            const ERR_ABORTED: i32 = -3;
            const ERR_BLOCKED_BY_CLIENT: i32 = -20;
            let error_status = if refused && (code == ERR_BLOCKED_BY_CLIENT || code == ERR_ABORTED)
            {
                crate::navigation::errors::web_error_status::OPERATION_CANCELED
            } else {
                crate::navigation::errors::web_error_status_of_net_error(code)
            };
            // A cancelled navigation leaves the displayed address unchanged.
            let url = if error_status
                == crate::navigation::errors::web_error_status::OPERATION_CANCELED
            {
                shared.current_url.borrow().clone()
            } else {
                url
            };
            sink.send(ViewEvent::NavResult {
                url,
                success: false,
                error_status,
                http_status,
                superseded: false,
                engine_error_page: false,
            });
        }
        Cef::NewWindow {
            url,
            user_gesture,
            mode,
        } => {
            tracing::debug!(user_gesture, ?mode, "a tab's page asks for a window");
            sink.send(ViewEvent::NewWindow {
                url,
                user_gesture,
                mode,
            })
        }
        Cef::DownloadAsk {
            request,
            suggested_name,
            ..
        } => {
            let dir = shared.download_dir.borrow().clone();
            sink.send(ViewEvent::Download(DownloadEvent::ChoosePath {
                request,
                suggested: dir.join(crate::downloads::sanitize_filename(&suggested_name)),
            }));
        }
        Cef::DownloadRefused { .. } => {}
        Cef::Download(download) => {
            let key = u64::from(download.id);
            if state.downloads.borrow_mut().insert(download.id) {
                shared
                    .active_downloads
                    .set(shared.active_downloads.get().saturating_add(1));
                sink.send(ViewEvent::Download(DownloadEvent::Started {
                    key,
                    url: download.url.clone(),
                    path: download.path.to_string_lossy().into_owned(),
                    mime: download.mime.clone(),
                    total_bytes: download.total,
                }));
            }
            let update = download_update(&download);
            if matches!(update, DownloadEvent::Finished { .. }) {
                state.downloads.borrow_mut().remove(&download.id);
                shared
                    .active_downloads
                    .set(shared.active_downloads.get().saturating_sub(1));
            }
            sink.send(ViewEvent::Download(update));
        }
        Cef::Permission { id, origin, kind } => sink.send(ViewEvent::Permission {
            request: id,
            origin,
            kind: kind.into(),
            // CEF's `on_show_permission_prompt` and
            // `on_request_media_access_permission` do not report a user-gesture
            // flag. Passing `false` silently auto-denied every notification
            // prompt on every site; Chromium already gates abusive prompts and
            // Velocity enforces `block_notification_requests` separately.
            user_initiated: true,
        }),
        Cef::ContextMenu(target) => {
            // The overlay is shared across tabs. A late choice from one
            // tab must never match another tab's first menu.
            static NEXT_MENU: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
            let request = NEXT_MENU.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let scale = scale_of(parent_hwnd);
            let items = menu_items(&target, state);
            let context_target = crate::browser::context_menu::ContextTarget {
                document_url: (!target.selection.is_empty()
                    && !target.editable
                    && crate::browser::context_menu::is_web_url(&target.page_url))
                .then(|| target.page_url.clone()),
                link_url: (!target.link_url.is_empty()).then(|| target.link_url.clone()),
                link_text: None,
                source_url: (!target.source_url.is_empty()).then(|| target.source_url.clone()),
                is_image: target.image_serial.is_some(),
                image_actions: target.image_actions,
                selection: (!target.selection.is_empty()).then(|| target.selection.clone()),
                editable: target.editable,
            };
            let (x, y) = (f64::from(target.x) / scale, f64::from(target.y) / scale);
            // Superseded image menus can own large inline sources.
            state
                .menus
                .borrow_mut()
                .retain(|_, menu| menu.image_serial.is_none());
            insert_menu_target(&mut state.menus.borrow_mut(), request, target);
            sink.send(ViewEvent::ContextMenu {
                request,
                x,
                y,
                items,
                target: context_target,
            });
        }
        Cef::FindResult {
            matches, active, ..
        } => sink.send(ViewEvent::FindResult {
            active: u32::try_from(active).unwrap_or(0),
            matches: u32::try_from(matches).unwrap_or(0),
        }),
        Cef::CertificateError { url, .. } => sink.send(ViewEvent::CertificateError { url }),
        Cef::RendererGone { status, code, text } => {
            tracing::warn!(status, code, %text, "a tab's renderer ended");
            state.menus.borrow_mut().clear();
            state.icon_requests.borrow_mut().reset();
            if state.clear_audible() {
                sink.send(ViewEvent::Audio { audible: false });
            }
            sink.send(ViewEvent::ProcessFailed {
                kind: "renderer".into(),
            });
        }
        Cef::Fullscreen(on) => sink.send(ViewEvent::Fullscreen { on }),
        Cef::MediaCapture(active) => sink.send(ViewEvent::MediaCapture { active }),
        // Until the browser's own dialogs come (docs/CEF.md, stage 2): the
        // system's message box and file dialog, on a thread of their own,
        // the answer back on this one. A login is not asked for yet: the
        // site gets none.
        // The browser asks in a bar of the tab, in its own style.
        Cef::Dialog {
            id,
            kind,
            origin,
            message,
            default_text,
        } => sink.send(ViewEvent::Dialog {
            request: id,
            kind: match kind {
                cef_view::DialogKind::Alert => "alert",
                cef_view::DialogKind::Confirm => "confirm",
                cef_view::DialogKind::Prompt => "prompt",
                cef_view::DialogKind::BeforeUnload { .. } => "beforeunload",
            }
            .into(),
            origin,
            message,
            default_text,
        }),
        Cef::DialogGone { id } => sink.send(ViewEvent::DialogGone { request: id }),
        Cef::PermissionGone { id } => sink.send(ViewEvent::PermissionGone { request: id }),
        Cef::LoginGone { id } => sink.send(ViewEvent::LoginGone { request: id }),
        Cef::FileDialog {
            id,
            mode,
            title,
            accept,
            ..
        } => {
            if let Some(page) = state.page() {
                ask_for_files(parent_hwnd, page, id, mode, &title, accept);
            }
        }
        Cef::Status(text) => sink.send(ViewEvent::StatusText { text }),
        Cef::Login { id, origin, realm } => sink.send(ViewEvent::LoginRequired {
            request: id,
            origin,
            realm,
        }),
        Cef::Focused => {
            // The browser's doing if it asked for the focus a moment ago.
            let by_browser = shared
                .focus_requested
                .take()
                .is_some_and(|asked| asked.elapsed() < std::time::Duration::from_secs(2));
            sink.send(ViewEvent::Focused { by_browser });
        }
        Cef::Closed => {
            state.page.take();
            state.menus.borrow_mut().clear();
            state.icon_requests.borrow_mut().reset();
            if let Ok(mut blocked) = state.blocked.lock() {
                blocked.clear();
            }
            let leftover_downloads = {
                let mut downloads = state.downloads.borrow_mut();
                let count = downloads.len() as u32;
                downloads.clear();
                count
            };
            if leftover_downloads > 0 {
                shared.active_downloads.set(
                    shared
                        .active_downloads
                        .get()
                        .saturating_sub(leftover_downloads),
                );
            }
            if state.clear_audible() {
                sink.send(ViewEvent::Audio { audible: false });
            }
        }
    }
}

/// The browser's name of a permission CEF asks for.
/// The engine's part of a page's menu, by the stable names the browser's
/// menu knows (`browser::context_menu`).
fn menu_items(
    target: &cef_view::MenuTarget,
    state: &TabState,
) -> Vec<super::events::ContextMenuItem> {
    let item = |id: i32, name: &str, label: &str, enabled: bool| super::events::ContextMenuItem {
        id,
        name: name.into(),
        label: label.into(),
        kind: "command".into(),
        enabled,
        checked: false,
        shortcut: String::new(),
    };
    let mut items = Vec::new();
    if target.editable {
        use ::cef::sys::cef_context_menu_edit_state_flags_t as Flags;
        let can = |flag: Flags| target.edit_flags & flag.0 != 0;
        for (id, name, key, flag, shortcut) in [
            (
                MENU_UNDO,
                "undo",
                "page_menu.undo",
                Flags::CM_EDITFLAG_CAN_UNDO,
                "Ctrl+Z",
            ),
            (
                MENU_REDO,
                "redo",
                "page_menu.redo",
                Flags::CM_EDITFLAG_CAN_REDO,
                "Ctrl+Y",
            ),
            (
                MENU_CUT,
                "cut",
                "page_menu.cut",
                Flags::CM_EDITFLAG_CAN_CUT,
                "Ctrl+X",
            ),
            (
                MENU_COPY,
                "copy",
                "page_menu.copy",
                Flags::CM_EDITFLAG_CAN_COPY,
                "Ctrl+C",
            ),
            (
                MENU_PASTE,
                "paste",
                "page_menu.paste",
                Flags::CM_EDITFLAG_CAN_PASTE,
                "Ctrl+V",
            ),
            (
                MENU_PASTE_PLAIN,
                "pasteAndMatchStyle",
                "page_menu.paste_plain",
                Flags::CM_EDITFLAG_CAN_PASTE,
                "Ctrl+Shift+V",
            ),
            (
                MENU_DELETE,
                "delete",
                "page_menu.delete",
                Flags::CM_EDITFLAG_CAN_DELETE,
                "Del",
            ),
            (
                MENU_SELECT_ALL,
                "selectAll",
                "page_menu.select_all",
                Flags::CM_EDITFLAG_CAN_SELECT_ALL,
                "Ctrl+A",
            ),
        ] {
            if id == MENU_PASTE_PLAIN && !can(Flags::CM_EDITFLAG_CAN_EDIT_RICHLY) {
                continue;
            }
            let mut row = item(id, name, key, can(flag));
            row.shortcut = shortcut.into();
            items.push(row);
        }
    } else if !target.selection.is_empty() {
        items.push(item(MENU_COPY, "copy", "page_menu.copy", true));
    }
    if !target.link_url.is_empty() {
        items.push(item(
            MENU_COPY_LINK,
            "copyLinkLocation",
            "page_menu.copy_link_address",
            true,
        ));
    }
    if target.image_serial.is_some() {
        items.push(item(
            MENU_COPY_IMAGE_LINK,
            "copyImageLocation",
            "page_menu.copy_image_address",
            true,
        ));
    }
    if target.image_serial.is_none() && crate::browser::context_menu::is_web_url(&target.source_url)
    {
        items.push(item(
            MENU_COPY_IMAGE_LINK,
            "copyMediaLocation",
            "page_menu.copy_media_address",
            true,
        ));
    }
    if items.is_empty() {
        items.push(item(
            MENU_BACK,
            "back",
            "page_menu.back",
            state.can_go_back.get(),
        ));
        items.push(item(
            MENU_FORWARD,
            "forward",
            "page_menu.forward",
            state.can_go_forward.get(),
        ));
        items.push(item(MENU_RELOAD, "reload", "page_menu.reload", true));
        items.push(item(MENU_PRINT, "print", "page_menu.print", true));
    }
    items.push(item(
        MENU_INSPECT,
        "inspectElement",
        "page_menu.inspect",
        true,
    ));
    items
}

const MENU_BACK: i32 = 1;
const MENU_FORWARD: i32 = 2;
const MENU_RELOAD: i32 = 3;
const MENU_PRINT: i32 = 4;
const MENU_CUT: i32 = 10;
const MENU_COPY: i32 = 11;
const MENU_PASTE: i32 = 12;
const MENU_SELECT_ALL: i32 = 13;
const MENU_UNDO: i32 = 14;
const MENU_REDO: i32 = 15;
const MENU_DELETE: i32 = 16;
const MENU_PASTE_PLAIN: i32 = 17;
const MENU_COPY_LINK: i32 = 20;
const MENU_COPY_IMAGE_LINK: i32 = 21;
const MENU_INSPECT: i32 = 30;

/// Puts text on the system clipboard (the menu's "copy ... address", the
/// bar of a selection).
pub fn copy_text(text: &str) {
    if !try_copy_text(text) {
        tracing::warn!("could not write to clipboard");
    }
}

pub(crate) fn try_copy_text(text: &str) -> bool {
    use windows::Win32::{
        Foundation::{GlobalFree, HANDLE},
        System::{
            DataExchange::{CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData},
            Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE},
        },
        UI::Input::KeyboardAndMouse::GetActiveWindow,
    };
    const CF_UNICODETEXT: u32 = 13;
    let wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: prepare the entire block before opening or clearing the
    // clipboard. Ownership transfers only on successful SetClipboardData.
    unsafe {
        let owner = GetActiveWindow();
        let Ok(memory) = GlobalAlloc(GMEM_MOVEABLE, std::mem::size_of_val(wide.as_slice())) else {
            return false;
        };
        let target = GlobalLock(memory).cast::<u16>();
        if target.is_null() {
            let _ = GlobalFree(Some(memory));
            return false;
        }
        std::ptr::copy_nonoverlapping(wide.as_ptr(), target, wide.len());
        let _ = GlobalUnlock(memory);
        let owner = (!owner.is_invalid()).then_some(owner);
        let copied = if OpenClipboard(owner).is_ok() {
            let ok = EmptyClipboard().is_ok()
                && SetClipboardData(CF_UNICODETEXT, Some(HANDLE(memory.0))).is_ok();
            let _ = CloseClipboard();
            ok
        } else {
            false
        };
        if !copied {
            let _ = GlobalFree(Some(memory));
        }
        copied
    }
}

impl ContentView {
    /// Carries out the extension plan waiting with `context` through a
    /// hidden page in this view's window.
    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        carry_out_extension_plan(self.state.parent_hwnd.get(), context);
    }

    /// Navigates as the browser (address bar, bookmark, restore...).
    pub fn navigate(&self, platform_url: &str) {
        self.state.set_document(platform_url);
        self.shared.attribution.expect(platform_url);
        self.view.load_url(platform_url);
    }

    /// Navigates by replacing the current history entry.
    pub fn navigate_replacing(&self, platform_url: &str) {
        self.view.cancel_navigation_questions();
        self.state.set_document(platform_url);
        self.shared.attribution.expect(platform_url);
        match serde_json::to_string(platform_url) {
            Ok(literal) => self.eval(&format!("location.replace({literal})")),
            Err(_) => self.navigate(platform_url),
        }
    }

    /// Leaves the view with nothing but its downloads.
    pub fn park(&self) {
        self.set_muted(true);
        self.navigate("about:blank");
    }

    pub fn has_active_downloads(&self) -> bool {
        self.view.has_active_downloads()
    }

    pub fn reload(&self, bypass_cache: bool) {
        let url = self.shared.current_url.borrow().clone();
        self.shared.attribution.expect(&url);
        if bypass_cache {
            self.view.reload_ignoring_cache();
        } else {
            self.view.reload();
        }
    }

    pub fn stop(&self) {
        self.view.stop();
    }

    pub fn go_back(&self) {
        self.shared.attribution.expect_history_step();
        self.view.back();
    }

    pub fn go_forward(&self) {
        self.shared.attribution.expect_history_step();
        self.view.forward();
    }

    pub fn can_go_back(&self) -> bool {
        self.state.can_go_back.get()
    }

    pub fn can_go_forward(&self) -> bool {
        self.state.can_go_forward.get()
    }

    pub fn url(&self) -> String {
        self.view.url()
    }

    pub fn eval(&self, script: &str) {
        self.view.eval(script);
    }

    /// Runs a script in every frame of the page, the embedded ones too.
    pub fn eval_in_frames(&self, script: &str) {
        self.view.eval_in_frames(script);
    }

    /// Runs a script and passes its value as JSON to `done`.
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        self.view.eval_with_result(script, done);
    }

    /// Follows the theme: the color scheme offered to the page.
    pub fn set_appearance(&self, appearance: Appearance) {
        self.state.set_appearance(appearance);
    }

    pub fn set_bounds(&self, bounds: Rect) {
        let px = Pixels::from_layout(bounds, scale_of(self.state.parent_hwnd.get()));
        if self.last_bounds.replace(Some(px)) == Some(px) {
            return;
        }
        self.view.set_bounds(px);
    }

    pub fn set_visible(&self, visible: bool) {
        if self.visible.replace(visible) != visible {
            self.view.set_visible(visible);
        }
    }

    /// Places the view for the window layout numbered `epoch`, unless done.
    pub fn place(&self, bounds: Rect, epoch: u64) -> bool {
        if self.layout_epoch.replace(epoch) == epoch {
            return false;
        }
        self.set_bounds(bounds);
        true
    }

    pub fn raise(&self) {
        self.view.raise();
    }

    pub fn focus(&self) {
        self.shared
            .focus_requested
            .set(Some(std::time::Instant::now()));
        self.view.focus();
    }

    pub fn zoom(&self, factor: f64) {
        let factor = if factor.is_finite() {
            factor.clamp(0.25, 5.0)
        } else {
            1.0
        };
        self.view.set_zoom(factor);
    }

    pub fn print(&self) {
        self.view.print();
    }

    pub fn open_devtools(&self) {
        self.view.open_devtools();
    }

    pub fn set_file_urls_enabled(&self, enabled: bool) {
        self.shared.file_urls_enabled.set(enabled);
    }

    pub fn set_download_dir(&self, dir: std::path::PathBuf) {
        *self.shared.download_dir.borrow_mut() = dir;
    }

    pub fn set_ask_download_location(&self, ask: bool) {
        self.shared.ask_download_location.set(ask);
    }

    pub(crate) fn is_image_save(&self, request: u64) -> bool {
        self.view.is_image_save(request)
    }

    /// Settles a download that waits for the user's choice of where.
    pub fn resolve_download_path(
        &self,
        request: u64,
        path: Option<crate::downloads::DownloadTarget>,
    ) {
        self.view.save_download(request, path);
    }

    pub fn rejected_messages(&self) -> u64 {
        self.shared.rejected_messages.get()
    }

    pub fn denied_navigations(&self) -> u64 {
        self.shared.denied_navigations.get()
    }

    pub fn set_muted(&self, muted: bool) -> bool {
        if self.state.muted.replace(muted) != muted {
            self.view.set_muted(muted);
        }
        true
    }

    /// Freezes a background tab's page, as Chrome freezes its background
    /// tabs: its timers, tasks and scripts stop, the page stays as it was
    /// (Chromium's page lifecycle, through DevTools). `answered` hears
    /// whether the engine froze it.
    pub fn suspend(&self, answered: impl FnOnce(bool) + 'static) -> bool {
        // First, while it still runs, the page's process is told memory is
        // short, as Chromium tells it when the system is: it drops what it
        // can make again (decoded images, font and style caches) and
        // collects its garbage. Unlike a forced purge of its JavaScript
        // memory, nothing the page holds is taken from it.
        self.view.devtools_call(
            "Memory.simulatePressureNotification",
            r#"{"level":"critical"}"#,
            |result| {
                if let Err(err) = result {
                    tracing::debug!(%err, "the engine was not told of short memory");
                }
            },
        );
        self.view.devtools_call(
            "Page.setWebLifecycleState",
            r#"{"state":"frozen"}"#,
            move |result| {
                if let Err(err) = &result {
                    tracing::debug!(%err, "the engine did not freeze a page");
                }
                answered(result.is_ok())
            },
        );
        true
    }

    /// A frozen page runs again.
    pub fn resume(&self) {
        self.view.devtools_call(
            "Page.setWebLifecycleState",
            r#"{"state":"active"}"#,
            |result| {
                if let Err(err) = result {
                    tracing::debug!(%err, "a frozen page could not be woken");
                }
            },
        );
    }

    /// A frozen page keeps its memory: Chromium's forced purge of a page's
    /// JavaScript memory (`Memory.forciblyPurgeJavaScriptMemory`) brought
    /// its renderer down once the page ran on again.
    pub fn set_low_memory(&self, _low: bool) {}

    /// The content filter of CEF's tabs reads the whole list on every
    /// request (on CEF's network thread): nothing to register.
    pub fn watch_domains(&self, _domains: &[String]) {}

    pub fn refresh_cosmetics(&self) {
        self.view.refresh_cosmetics();
    }

    pub fn start_filters(&self) {}

    pub fn pump_filters(&self, _budget: usize) -> usize {
        0
    }

    pub fn filters_settled(&self) -> bool {
        true
    }

    pub(crate) fn document_ready(&self) -> bool {
        self.view.document_ready()
    }

    /// Known trackers are the content filter's to block; the level also
    /// sets what Chromium does itself (see [`apply_tracking`]).
    pub fn set_tracking_prevention(&self, level: crate::settings::TrackingLevel) {
        if let Some(context) = self.view.context() {
            apply_tracking(&context, level);
        }
    }

    /// Every cookie of this view's profile (read through DevTools, CEF
    /// pumped while it answers).
    pub fn cookies(&self) -> Vec<SiteCookie> {
        let answer = self.devtools_blocking("Network.getAllCookies", "{}");
        let value: serde_json::Value = answer
            .ok()
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default();
        value["cookies"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|cookie| {
                Some(SiteCookie {
                    name: cookie["name"].as_str()?.to_string(),
                    domain: cookie["domain"].as_str().unwrap_or_default().to_string(),
                    path: cookie["path"].as_str().unwrap_or("/").to_string(),
                })
            })
            .collect()
    }

    pub fn delete_cookie(&self, cookie: &SiteCookie) {
        let params = serde_json::json!({
            "name": cookie.name,
            "domain": cookie.domain,
            "path": cookie.path,
        })
        .to_string();
        let _ = self.devtools_blocking("Network.deleteCookies", &params);
    }

    /// A DevTools call answered before returning (CEF is pumped meanwhile).
    fn devtools_blocking(&self, method: &str, params: &str) -> std::result::Result<String, String> {
        let answer: Rc<RefCell<Option<std::result::Result<String, String>>>> = Rc::default();
        let slot = answer.clone();
        self.view.devtools_call(method, params, move |result| {
            *slot.borrow_mut() = Some(result)
        });
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while answer.borrow().is_none() && std::time::Instant::now() < deadline {
            super::cef::schedule(std::time::Duration::ZERO);
            let _ = super::cef::pump();
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        let result = answer.borrow_mut().take();
        result.unwrap_or_else(|| Err(format!("{method}: no answer in time")))
    }

    pub fn clear_browsing_data(
        &self,
        kinds: DataKinds,
        done: impl FnOnce(std::result::Result<(), String>) + 'static,
    ) {
        clear_data(&self.view, self.cache_dir.as_deref(), kinds, done);
    }

    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        let finished = Rc::new(std::cell::Cell::new(false));
        let flag = finished.clone();
        clear_data(
            &self.view,
            self.cache_dir.as_deref(),
            kinds,
            move |result| {
                if let Err(err) = result {
                    tracing::warn!(%err, "clearing browsing data failed");
                }
                flag.set(true);
            },
        );
        let deadline = std::time::Instant::now() + timeout;
        while !finished.get() && std::time::Instant::now() < deadline {
            super::cef::schedule(std::time::Duration::ZERO);
            let _ = super::cef::pump();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    pub fn synthetic_right_click(&self, x: f64, y: f64) -> bool {
        self.synthetic_click(x, y, "right")
    }

    pub fn synthetic_left_click(&self, x: f64, y: f64) -> bool {
        self.synthetic_click(x, y, "left")
    }

    /// Sent to the page's input through DevTools, not waited for: the
    /// window thread does not stop for it.
    fn synthetic_click(&self, x: f64, y: f64, button: &str) -> bool {
        for kind in ["mousePressed", "mouseReleased"] {
            // `buttons`: which are held - without it Chromium takes a right
            // press for no button at all, and opens no menu.
            let held = match (kind, button) {
                ("mousePressed", "right") => 2,
                ("mousePressed", _) => 1,
                _ => 0,
            };
            let params = serde_json::json!({
                "type": kind, "x": x, "y": y, "button": button, "buttons": held, "clickCount": 1,
            })
            .to_string();
            self.view
                .devtools_call("Input.dispatchMouseEvent", &params, |result| {
                    if let Err(err) = result {
                        tracing::warn!(%err, "a synthetic click was not taken");
                    }
                });
        }
        self.view.is_created()
    }

    pub fn clear_origin_storage(&self, origin: &str) -> bool {
        let params = serde_json::json!({"origin": origin, "storageTypes": "all"}).to_string();
        self.view
            .devtools_call("Storage.clearDataForOrigin", &params, |result| {
                if let Err(err) = result {
                    tracing::warn!(%err, "a site's storage could not be cleared");
                }
            });
        true
    }

    pub fn clear_all_browsing_data(&self) {
        clear_data(
            &self.view,
            self.cache_dir.as_deref(),
            DataKinds {
                cookies: true,
                cache: true,
                site_storage: true,
                saved_passwords: false,
                autofill: false,
            },
            |_| {},
        );
    }

    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::win_common::Geometry> {
        geometry(self.view.hwnd()?, parent)
    }

    /// The view's own window, once CEF has made it (for the self-test).
    pub fn native_window(&self) -> Option<isize> {
        self.view.hwnd()
    }

    pub fn is_shown(&self) -> bool {
        self.view.hwnd().is_some_and(is_shown)
    }

    /// Searches the page (the browser's own search, `cef/find.js`).
    pub fn find(&self, text: &str, backwards: bool) {
        self.view.find(text, backwards, true);
    }

    /// A new document: the next search starts afresh.
    pub fn find_forget(&self) {}

    pub fn find_stop(&self) {
        self.view.find_stop();
    }

    /// Puts cookies another browser had into this view's profile.
    pub fn add_cookies(&self, cookies: &[crate::migration::Cookie]) -> Option<(usize, usize)> {
        let context = self.view.context()?;
        let added = context.add_cookies(cookies);
        Some((added, cookies.len().saturating_sub(added)))
    }

    /// The cookies this view's profile would send to `uri` (or all of them).
    pub fn read_cookies(
        &self,
        uri: &str,
        done: impl FnOnce(std::result::Result<Vec<StoredCookie>, String>) + 'static,
    ) {
        let params = if uri.is_empty() {
            "{}".to_string()
        } else {
            serde_json::json!({"urls": [uri]}).to_string()
        };
        let method = if uri.is_empty() {
            "Network.getAllCookies"
        } else {
            "Network.getCookies"
        };
        self.view.devtools_call(method, &params, move |answer| {
            done(answer.map(|text| stored_cookies(&text)));
        });
    }

    pub fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        self.view.resolve_permission(request, allow);
    }

    /// Answers a site's request for a login: `None` cancels.
    pub fn answer_login(&self, request: u64, login: Option<(&str, &str)>) {
        self.view.answer_login(request, login);
    }

    /// Answers a page's dialog (`ViewEvent::Dialog`).
    pub fn answer_dialog(&self, request: u64, ok: bool, text: Option<&str>) {
        self.view.answer_dialog(request, ok, text);
    }

    /// Does what the user chose from the browser's menu for a right click.
    pub fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        self.answer_context_menu(request, item, Box::new(|| {}));
    }

    pub(crate) fn answer_context_menu(
        &self,
        request: u64,
        item: Option<i32>,
        failed: Box<dyn FnOnce()>,
    ) {
        let target = self.state.menus.borrow_mut().remove(&request);
        let Some(mut target) = target else {
            failed();
            return;
        };
        if let Some(serial) = target.image_serial {
            let source = if item == Some(crate::browser::context_menu::SAVE_IMAGE) {
                std::mem::take(&mut target.source_url)
            } else {
                String::new()
            };
            self.view.answer_image_menu(serial, source, item, failed);
        }
        let Some(item) = item else {
            return;
        };
        use cef_view::EditCommand;
        match item {
            MENU_BACK => self.go_back(),
            MENU_FORWARD => self.go_forward(),
            MENU_RELOAD => self.reload(false),
            MENU_PRINT => self.print(),
            MENU_UNDO => self.view.edit(EditCommand::Undo),
            MENU_REDO => self.view.edit(EditCommand::Redo),
            MENU_DELETE => self.view.edit(EditCommand::Delete),
            MENU_PASTE_PLAIN => self.view.edit(EditCommand::PastePlain),
            MENU_CUT => self.view.edit(EditCommand::Cut),
            MENU_COPY => self.view.edit(EditCommand::Copy),
            MENU_PASTE => self.view.edit(EditCommand::Paste),
            MENU_SELECT_ALL => self.view.edit(EditCommand::SelectAll),
            MENU_COPY_LINK => copy_text(&target.link_url),
            MENU_COPY_IMAGE_LINK => copy_text(&target.source_url),
            MENU_INSPECT => self.open_devtools(),
            _ => {}
        }
    }

    /// Check both Win32 placement and the owner used for menus and dialogs.
    pub(crate) fn belongs_to_window(&self, window: &tao::window::Window) -> bool {
        use windows::Win32::{Foundation::HWND, UI::WindowsAndMessaging::GetParent};
        let Some(child) = self.view.hwnd() else {
            return false;
        };
        let expected = hwnd_of(window);
        // SAFETY: query the live CEF child on its UI thread.
        let parent = unsafe { GetParent(HWND(child as *mut _)) };
        self.state.parent_hwnd.get() == expected && parent.is_ok_and(|p| p.0 as isize == expected)
    }

    /// Gives the view to another window of the browser.
    pub fn reparent(&self, parent: &Parent<'_>) -> bool {
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{GetParent, SetParent},
        };
        let Some(hwnd) = self.view.hwnd() else {
            return false;
        };
        let new_parent = hwnd_of(parent.window);
        // SAFETY: both are live windows of this process.
        if self.state.parent_hwnd.get() == new_parent
            && unsafe { GetParent(HWND(hwnd as *mut _)) }.is_ok_and(|p| p.0 as isize == new_parent)
        {
            return true;
        }
        // SAFETY: both are live windows of this process.
        let moved =
            unsafe { SetParent(HWND(hwnd as *mut _), Some(HWND(new_parent as *mut _))).is_ok() };
        if moved {
            self.state.parent_hwnd.set(new_parent);
            self.view.dismiss_image_menu();
            self.state.menus.borrow_mut().clear();
            self.last_bounds.set(None);
            self.layout_epoch.set(0);
            self.view.reset_placed();
        }
        moved
    }

    /// A DevTools method in this view; `done` gets its JSON result.
    pub fn devtools_call(
        &self,
        method: &str,
        params: &str,
        done: impl FnOnce(std::result::Result<String, String>) + 'static,
    ) {
        self.view.devtools_call(method, params, done);
    }

    /// A picture of what this view shows, as PNG.
    pub fn capture_png(&self, done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static) {
        self.view.devtools_call(
            "Page.captureScreenshot",
            r#"{"format":"png"}"#,
            move |answer| {
                done(answer.and_then(|text| decode_devtools_base64_data(&text, "no picture")))
            },
        );
    }

    /// The page as a PDF document, as it would be printed (with its
    /// backgrounds, on the page size its style asks for).
    pub fn print_pdf(&self, done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static) {
        self.view.devtools_call(
            "Page.printToPDF",
            r#"{"printBackground":true,"preferCSSPageSize":true}"#,
            move |answer| {
                done(answer.and_then(|text| decode_devtools_base64_data(&text, "no document")))
            },
        );
    }

    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        let Ok(id) = u32::try_from(key) else {
            return false;
        };
        let control = match action {
            DownloadAction::Pause => cef_view::DownloadControl::Pause,
            DownloadAction::Resume => cef_view::DownloadControl::Resume,
            DownloadAction::Cancel => cef_view::DownloadControl::Cancel,
        };
        self.view.control_download(id, control)
    }
}

impl Drop for ContentView {
    /// Dropping the native view need not close its logical tab.
    fn drop(&mut self) {
        self.state.icon_requests.borrow_mut().reset();
        self.view.close();
    }
}

impl Drop for UiView {
    fn drop(&mut self) {
        self.view.close();
    }
}

fn decode_devtools_base64_data(
    answer: &str,
    missing_msg: &str,
) -> std::result::Result<Vec<u8>, String> {
    let value: serde_json::Value = serde_json::from_str(answer).map_err(|err| err.to_string())?;
    let data = value["data"]
        .as_str()
        .ok_or_else(|| missing_msg.to_string())?;
    use base64::Engine;
    base64::engine::general_purpose::STANDARD
        .decode(data)
        .map_err(|err| err.to_string())
}

/// Cookies as DevTools gives them, as the browser keeps them.
fn stored_cookies(answer: &str) -> Vec<StoredCookie> {
    let value: serde_json::Value = serde_json::from_str(answer).unwrap_or_default();
    value["cookies"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|cookie| {
            let session = cookie["session"].as_bool().unwrap_or(false);
            let same_site = match cookie["sameSite"].as_str() {
                Some("Strict") => crate::migration::SameSite::Strict,
                Some("Lax") => crate::migration::SameSite::Lax,
                Some("None") => crate::migration::SameSite::None,
                _ => crate::migration::SameSite::Unspecified,
            };
            Some(StoredCookie {
                name: cookie["name"].as_str()?.to_string(),
                value: cookie["value"].as_str().unwrap_or_default().to_string(),
                domain: cookie["domain"].as_str().unwrap_or_default().to_string(),
                path: cookie["path"].as_str().unwrap_or("/").to_string(),
                expires_unix_s: (!session)
                    .then(|| cookie["expires"].as_f64())
                    .flatten()
                    .filter(|expires| expires.is_finite() && *expires >= 0.0)
                    .map(|expires| expires as i64),
                is_session: session,
                secure: cookie["secure"].as_bool().unwrap_or(false),
                http_only: cookie["httpOnly"].as_bool().unwrap_or(false),
                same_site,
            })
        })
        .collect()
}

thread_local! {
    /// Pages waiting for an answer from a system dialog on another thread.
    static ASKING: RefCell<HashMap<u64, cef_view::ContentView>> = RefCell::default();
    static NEXT_ASK: std::cell::Cell<u64> = const { std::cell::Cell::new(1) };
}

/// Keeps a page until its dialog is answered; the key to find it by.
fn keep_asking(page: cef_view::ContentView) -> u64 {
    let key = NEXT_ASK.get();
    NEXT_ASK.set(key.wrapping_add(1).max(1));
    ASKING.with_borrow_mut(|asking| asking.insert(key, page));
    key
}

fn take_asking(key: u64) -> Option<cef_view::ContentView> {
    ASKING.with_borrow_mut(|asking| asking.remove(&key))
}

/// The page asks for files: the system's dialog, on a thread of its own.
fn ask_for_files(
    owner: isize,
    page: cef_view::ContentView,
    id: u64,
    mode: cef_view::FileDialogKind,
    title: &str,
    accept: Vec<(String, String)>,
) {
    let key = keep_asking(page);
    let title = title.to_string();
    let spawned = std::thread::Builder::new()
        .name("velocity-file-dialog".into())
        .spawn(move || {
            use windows::Win32::System::Com::{
                CoInitializeEx, CoUninitialize, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE,
            };
            // SAFETY: COM is prepared for this thread and released by it.
            let prepared =
                unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) }
                    .is_ok();
            let chosen = pick_files(owner, mode, &title, &accept).unwrap_or_else(|err| {
                tracing::warn!(%err, "the file dialog failed");
                None
            });
            if prepared {
                // SAFETY: pairs the successful CoInitializeEx above.
                unsafe { CoUninitialize() };
            }
            super::cef::on_main_thread(move || {
                if let Some(page) = take_asking(key) {
                    page.choose_files(id, chosen);
                }
            });
        });
    if spawned.is_err() {
        if let Some(page) = take_asking(key) {
            page.choose_files(id, None);
        }
    }
}

/// The system's open (or save) dialog; the files chosen, `None` if none.
fn pick_files(
    owner: isize,
    mode: cef_view::FileDialogKind,
    title: &str,
    accept: &[(String, String)],
) -> windows::core::Result<Option<Vec<std::path::PathBuf>>> {
    use cef_view::FileDialogKind;
    use std::os::windows::ffi::OsStringExt;
    use windows::{
        core::HSTRING,
        Win32::{
            Foundation::{ERROR_CANCELLED, HWND},
            System::Com::{CoCreateInstance, CoTaskMemFree, CLSCTX_INPROC_SERVER},
            UI::Shell::{
                FileOpenDialog, FileSaveDialog, IFileDialog, IFileOpenDialog, IFileSaveDialog,
                IShellItem, FOS_ALLOWMULTISELECT, FOS_FORCEFILESYSTEM, FOS_PICKFOLDERS,
                SIGDN_FILESYSPATH,
            },
        },
    };
    let path_of = |item: &IShellItem| -> windows::core::Result<std::path::PathBuf> {
        // SAFETY: the string the shell allocates is freed once copied.
        unsafe {
            let name = item.GetDisplayName(SIGDN_FILESYSPATH)?;
            let path = std::ffi::OsString::from_wide(name.as_wide());
            CoTaskMemFree(Some(name.0 as *const _));
            Ok(std::path::PathBuf::from(path))
        }
    };
    let owner = (owner != 0).then_some(HWND(owner as *mut _));
    // SAFETY: COM objects used on the thread that made them (COM prepared).
    unsafe {
        if mode == FileDialogKind::Save {
            let dialog: IFileSaveDialog =
                CoCreateInstance(&FileSaveDialog, None, CLSCTX_INPROC_SERVER)?;
            if !title.is_empty() {
                dialog.SetTitle(&HSTRING::from(title))?;
            }
            match dialog.Show(owner) {
                Ok(()) => {}
                Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
                Err(err) => return Err(err),
            }
            return Ok(Some(vec![path_of(&dialog.GetResult()?)?]));
        }
        let dialog: IFileOpenDialog =
            CoCreateInstance(&FileOpenDialog, None, CLSCTX_INPROC_SERVER)?;
        let mut options = dialog.GetOptions()? | FOS_FORCEFILESYSTEM;
        match mode {
            FileDialogKind::OpenMultiple => options |= FOS_ALLOWMULTISELECT,
            FileDialogKind::OpenFolder => options |= FOS_PICKFOLDERS,
            _ => {}
        }
        dialog.SetOptions(options)?;
        if !title.is_empty() {
            IFileDialog::SetTitle(&dialog, &HSTRING::from(title))?;
        }
        // The types the page accepts first, then every file (the page only
        // says what it prefers: a user may pick another file on purpose).
        if !accept.is_empty() && mode != FileDialogKind::OpenFolder {
            let mut texts: Vec<(HSTRING, HSTRING)> = accept
                .iter()
                .map(|(label, spec)| (HSTRING::from(label.as_str()), HSTRING::from(spec.as_str())))
                .collect();
            texts.push((HSTRING::from("*.*"), HSTRING::from("*.*")));
            let specs: Vec<windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC> = texts
                .iter()
                .map(
                    |(label, spec)| windows::Win32::UI::Shell::Common::COMDLG_FILTERSPEC {
                        pszName: windows::core::PCWSTR(label.as_ptr()),
                        pszSpec: windows::core::PCWSTR(spec.as_ptr()),
                    },
                )
                .collect();
            IFileDialog::SetFileTypes(&dialog, &specs)?;
        }
        match dialog.Show(owner) {
            Ok(()) => {}
            Err(err) if err.code() == ERROR_CANCELLED.to_hresult() => return Ok(None),
            Err(err) => return Err(err),
        }
        let items = dialog.GetResults()?;
        let mut paths = Vec::new();
        for index in 0..items.GetCount()? {
            paths.push(path_of(&items.GetItemAt(index)?)?);
        }
        Ok(Some(paths))
    }
}

enum IpcOutcome {
    Login(crate::passwords::assist::LoginMessage),
    Tool(crate::browser::page_tools::PageTool),
    Audio(bool),
    Trusted,
    Rejected,
}

/// Classifies an incoming renderer IPC message: internal pages in the main
/// frame that the browser opened are trusted; web pages in the main frame
/// may report password-assist and page-tools events; any web frame (including
/// embedded video/music iframes) may report boolean media-playback state.
fn classify_ipc_message(
    flavor: UrlFlavor,
    attribution: &crate::security::attribution::Attribution,
    source_url: &str,
    main_frame: bool,
    body: &str,
) -> IpcOutcome {
    let trusted = main_frame
        && matches!(
            classify_origin(flavor, source_url),
            OriginKind::Internal(Some(_))
        )
        && attribution.opened_by_browser(source_url);
    if trusted {
        return if body.len() <= MAX_MESSAGE_BYTES {
            IpcOutcome::Trusted
        } else {
            IpcOutcome::Rejected
        };
    }
    if main_frame
        && crate::passwords::assist::is_login_message(body)
        && crate::navigation::is_web_url(source_url)
    {
        return match crate::passwords::assist::parse(body) {
            Some(message) => IpcOutcome::Login(message),
            None => IpcOutcome::Rejected,
        };
    }
    if main_frame
        && crate::browser::page_tools::is_tool_message(body)
        && crate::navigation::is_web_url(source_url)
    {
        return match crate::browser::page_tools::parse(body) {
            Some(tool) => IpcOutcome::Tool(tool),
            None => IpcOutcome::Rejected,
        };
    }
    if let Some(playing) = parse_audio_message(body) {
        if crate::navigation::is_web_url(source_url) {
            return IpcOutcome::Audio(playing);
        }
    }
    IpcOutcome::Rejected
}

/// Fetches the first of `candidates` that gives an icon, one after the
/// other (an icon the engine cannot draw, or one that is gone, is followed
/// by the next), and tells the tab. Inline `data:image/…` URLs (including
/// `data:image/svg+xml`) are validated directly; remote `.svg` URLs (and any
/// remote candidates CEF's raster decoder could not decode) are passed via
/// `ViewEvent::FaviconFallback` so the browser can fetch them through the
/// tab's own proxy context when no raster icon succeeds.
fn fetch_first_icon(
    page: cef_view::ContentView,
    mut candidates: Vec<String>,
    mut fallback_urls: Vec<String>,
    request: super::icons::IconRequest,
    sink: ViewSink,
) {
    use super::icons::{
        icon_data_url, inline_icon_data_url, is_svg_url, site_favicon_url, ICON_PIXELS,
    };
    const MAX_FALLBACK_URLS: usize = 4;

    if super::icons::pause_icon_requests(page.main_response().status()) {
        return;
    }

    loop {
        let current_url = page.url();
        if !request.applies_to(&current_url) {
            return;
        }
        if candidates.is_empty() {
            if !fallback_urls.is_empty() {
                sink.send(ViewEvent::FaviconFallback {
                    request,
                    urls: fallback_urls,
                });
            }
            return;
        }
        let url = candidates.remove(0);
        // Inline `data:image/…` (especially `data:image/svg+xml`): decode and
        // validate immediately instead of sending to CEF's raster decoder.
        if url
            .get(..11)
            .is_some_and(|s| s.eq_ignore_ascii_case("data:image/"))
        {
            if let Some(data_url) = inline_icon_data_url(&url) {
                sink.send(ViewEvent::Favicon { request, data_url });
                return;
            }
            continue;
        }
        // Remote `.svg`: CEF's `DownloadImage` cannot decode SVG into a
        // `CefImage` bitmap; remember it at the front of `fallback_urls` so
        // an explicit `<link rel="icon" href="…svg">` is preferred over a
        // generic `/favicon.ico` when no named raster icon succeeded.
        if is_svg_url(&url) {
            if fallback_urls.len() < MAX_FALLBACK_URLS && !fallback_urls.contains(&url) {
                fallback_urls.push(url);
            }
            // If only `/favicon.ico` remains after a named `.svg` icon, let
            // the explicit `.svg` run first in the fallback chain (with
            // `/favicon.ico` right behind it) instead of letting a generic
            // host `/favicon.ico` override the page's declared SVG icon.
            if candidates.len() == 1
                && site_favicon_url(&current_url).as_deref() == Some(candidates[0].as_str())
            {
                let ico = candidates.remove(0);
                if fallback_urls.len() < MAX_FALLBACK_URLS && !fallback_urls.contains(&ico) {
                    fallback_urls.push(ico);
                }
            }
            continue;
        }
        let still = page.downgrade();
        let failed_url = url.clone();
        page.fetch_icon(&url, ICON_PIXELS, move |status, png| {
            let Some(still) = still.upgrade() else {
                return;
            };
            if !request.accept_status(status)
                || super::icons::pause_icon_requests(still.main_response().status())
                || !request.applies_to(&still.url())
            {
                return;
            }
            match png.and_then(|png| icon_data_url(&png)) {
                Some(data_url) => sink.send(ViewEvent::Favicon { request, data_url }),
                None => {
                    if super::icons::retry_icon_decode(status)
                        && (failed_url.starts_with("https://") || failed_url.starts_with("http://"))
                        && fallback_urls.len() < MAX_FALLBACK_URLS
                        && !fallback_urls.contains(&failed_url)
                    {
                        fallback_urls.push(failed_url);
                    }
                    fetch_first_icon(still, candidates, fallback_urls, request, sink);
                }
            }
        });
        return;
    }
}

#[cfg(test)]
mod policy_tests {
    use super::{classify_ipc_message, context_webrtc_policy, IpcOutcome};
    use crate::{
        navigation::internal::UrlFlavor, passwords::assist::LoginMessage,
        security::attribution::Attribution,
    };

    #[test]
    fn guarded_contexts_keep_native_protection_even_without_a_switch() {
        assert_eq!(
            context_webrtc_policy("--no-proxy-server", true).unwrap(),
            "disable_non_proxied_udp"
        );
    }

    #[test]
    fn unguarded_contexts_preserve_the_users_explicit_policy() {
        assert_eq!(
            context_webrtc_policy(
                "--force-webrtc-ip-handling-policy=default_public_interface_only",
                false
            )
            .unwrap(),
            "default_public_interface_only"
        );
        assert_eq!(
            context_webrtc_policy("--no-proxy-server", false).unwrap(),
            "default"
        );
        assert!(context_webrtc_policy("--force-webrtc-ip-handling-policy=invalid", false).is_err());
    }

    #[test]
    fn password_assist_ipc_is_ignored_from_subframes() {
        let attribution = Attribution::new(UrlFlavor::CustomScheme, None);
        let body = r#"{"velocity_login":{"kind":"form"}}"#;
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                "https://example.com/login",
                true,
                body,
            ),
            IpcOutcome::Login(LoginMessage::Form)
        ));
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                "https://evil-frame.example/embed",
                false,
                body,
            ),
            IpcOutcome::Rejected
        ));
    }

    #[test]
    fn audio_watch_ipc_accepts_web_frames_and_tracks_multi_frame_playback() {
        let attribution = Attribution::new(UrlFlavor::CustomScheme, None);
        let on = r#"{"velocity_audio":{"playing":true}}"#;
        let off = r#"{"velocity_audio":{"playing":false}}"#;
        // Main frame and embedded player iframe are both accepted on web origins.
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                "https://www.ivi.ru/watch/123",
                true,
                on,
            ),
            IpcOutcome::Audio(true)
        ));
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                "https://rutube.ru/play/embed/abc",
                false,
                off,
            ),
            IpcOutcome::Audio(false)
        ));
        // Non-web origins and malformed payloads are rejected.
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                "file:///C:/test.html",
                true,
                on,
            ),
            IpcOutcome::Rejected
        ));
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                "https://example.com/",
                true,
                r#"{"velocity_audio":{"playing":"yes"}}"#,
            ),
            IpcOutcome::Rejected
        ));

        let state = super::TabState::default();
        assert_eq!(
            state.update_audible("https://site.example/", true),
            Some(true)
        );
        // Duplicate true from same frame does not re-emit.
        assert_eq!(state.update_audible("https://site.example/", true), None);
        // Embedded iframe also plays: tab stays audible (no duplicate event).
        assert_eq!(
            state.update_audible("https://player.example/embed", true),
            None
        );
        // Main frame pauses while iframe is still playing: tab stays audible.
        assert_eq!(state.update_audible("https://site.example/", false), None);
        // Iframe stops: tab transitions to silent.
        assert_eq!(
            state.update_audible("https://player.example/embed", false),
            Some(false)
        );
        // Navigation commit or renderer termination clears remaining audible sources.
        assert_eq!(
            state.update_audible("https://site.example/", true),
            Some(true)
        );
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        let sink = super::ViewSink::new(move |event| seen.borrow_mut().push(event));
        let shared = super::ContentShared {
            current_url: std::cell::RefCell::new(String::new()),
            pending_url: std::cell::RefCell::new(String::new()),
            frame_navigations: crate::privacy::FrameNavigations::default(),
            filter: std::sync::Arc::default(),
            attribution: crate::security::attribution::Attribution::new(
                UrlFlavor::CustomScheme,
                None,
            ),
            focus_requested: std::cell::Cell::new(None),
            file_urls_enabled: std::cell::Cell::new(false),
            rejected_messages: std::cell::Cell::new(0),
            denied_navigations: std::cell::Cell::new(0),
            download_dir: std::rc::Rc::new(std::cell::RefCell::new(std::path::PathBuf::new())),
            ask_download_location: std::rc::Rc::new(std::cell::Cell::new(false)),
            active_downloads: std::cell::Cell::new(0),
            flavor: UrlFlavor::CustomScheme,
        };
        super::tab_event(
            &shared,
            &state,
            &sink,
            0,
            super::cef_view::ViewEvent::RendererGone {
                status: 1,
                code: -1,
                text: "crashed".into(),
            },
        );
        assert!(events
            .borrow()
            .iter()
            .any(|event| matches!(event, super::ViewEvent::Audio { audible: false })));
        assert!(events
            .borrow()
            .iter()
            .any(|event| matches!(event, super::ViewEvent::ProcessFailed { .. })));
        assert!(!state.clear_audible());
    }

    #[test]
    fn closed_tab_clears_stale_state_and_emits_silence() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        let sink = super::ViewSink::new(move |event| seen.borrow_mut().push(event));
        let shared = super::ContentShared {
            current_url: std::cell::RefCell::new(String::new()),
            pending_url: std::cell::RefCell::new(String::new()),
            frame_navigations: crate::privacy::FrameNavigations::default(),
            filter: std::sync::Arc::default(),
            attribution: crate::security::attribution::Attribution::new(
                UrlFlavor::CustomScheme,
                None,
            ),
            focus_requested: std::cell::Cell::new(None),
            file_urls_enabled: std::cell::Cell::new(false),
            rejected_messages: std::cell::Cell::new(0),
            denied_navigations: std::cell::Cell::new(0),
            download_dir: std::rc::Rc::new(std::cell::RefCell::new(std::path::PathBuf::new())),
            ask_download_location: std::rc::Rc::new(std::cell::Cell::new(false)),
            active_downloads: std::cell::Cell::new(2),
            flavor: UrlFlavor::CustomScheme,
        };
        let state = super::TabState::default();
        state.downloads.borrow_mut().insert(1);
        state.downloads.borrow_mut().insert(2);
        assert_eq!(
            state.update_audible("https://site.example/", true),
            Some(true)
        );
        state.menus.borrow_mut().insert(
            7,
            super::cef_view::MenuTarget {
                x: 1,
                y: 2,
                page_url: String::new(),
                edit_flags: 0,
                link_url: String::new(),
                source_url: String::new(),
                image_serial: None,
                image_actions: Default::default(),
                selection: String::new(),
                editable: false,
            },
        );
        super::tab_event(
            &shared,
            &state,
            &sink,
            0,
            super::cef_view::ViewEvent::Closed,
        );
        assert!(state.menus.borrow().is_empty());
        assert!(state.downloads.borrow().is_empty());
        assert_eq!(shared.active_downloads.get(), 0);
        assert!(!state.clear_audible());
        assert!(events
            .borrow()
            .iter()
            .any(|event| matches!(event, super::ViewEvent::Audio { audible: false })));
    }

    #[test]
    fn immediate_devtools_failures_do_not_reenter_dispatch() {
        let depth = std::rc::Rc::new(std::cell::Cell::new(false));
        let done = std::rc::Rc::new(std::cell::Cell::new(false));
        let finished = done.clone();
        super::dispatch_bounded(
            (0..4096).collect(),
            32,
            move |_, cb| {
                assert!(!depth.replace(true));
                cb(Err("closed".into()));
                depth.set(false);
            },
            Box::new(move |result| finished.set(result.is_err())),
        );
        assert!(done.get());
    }

    #[test]
    fn dispatch_bounded_limits_in_flight_and_reports_first_error() {
        let in_flight = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let max_seen = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let waiting = std::rc::Rc::new(std::cell::RefCell::new(
            Vec::<(usize, super::CallFinish)>::new(),
        ));
        let done_result = std::rc::Rc::new(std::cell::RefCell::new(None));

        let in_flight_s = in_flight.clone();
        let max_seen_s = max_seen.clone();
        let waiting_s = waiting.clone();
        let done_r = done_result.clone();
        super::dispatch_bounded(
            (0..10).collect(),
            3,
            move |item, cb| {
                let now = in_flight_s.get() + 1;
                in_flight_s.set(now);
                max_seen_s.set(max_seen_s.get().max(now));
                waiting_s.borrow_mut().push((item, cb));
            },
            Box::new(move |res| *done_r.borrow_mut() = Some(res)),
        );

        assert_eq!(max_seen.get(), 3);
        let mut completed = 0;
        while let Some((item, cb)) = {
            let mut list = waiting.borrow_mut();
            (!list.is_empty()).then(|| list.remove(0))
        } {
            in_flight.set(in_flight.get() - 1);
            completed += 1;
            let res = match item {
                2 => Err("first failure".into()),
                7 => Err("second failure".into()),
                _ => Ok(()),
            };
            cb(res);
        }
        assert_eq!(completed, 10);
        assert_eq!(max_seen.get(), 3);
        assert_eq!(
            *done_result.borrow(),
            Some(Err("first failure".to_string()))
        );

        let empty_done = std::rc::Rc::new(std::cell::Cell::new(false));
        let empty_flag = empty_done.clone();
        super::dispatch_bounded(
            Vec::<usize>::new(),
            3,
            |_, cb| cb(Ok(())),
            Box::new(move |res| empty_flag.set(res.is_ok())),
        );
        assert!(empty_done.get());
    }

    #[test]
    fn cookie_origins_wraps_bare_ipv6_and_dedups() {
        let answer = r#"{"cookies":[
            {"domain":".Example.COM"},
            {"domain":"example.com"},
            {"domain":"::1"},
            {"domain":""}
        ]}"#;
        let origins = super::cookie_origins(answer);
        assert_eq!(
            origins,
            vec![
                "https://[::1]",
                "http://[::1]",
                "https://example.com",
                "http://example.com",
            ]
        );
    }

    #[test]
    fn parse_indexeddb_origin_rejects_signed_port_and_bad_scheme() {
        assert_eq!(
            super::parse_indexeddb_origin("https_example.com_0.indexeddb.leveldb").as_deref(),
            Some("https://example.com")
        );
        assert_eq!(
            super::parse_indexeddb_origin("http_localhost_3000.indexeddb.leveldb").as_deref(),
            Some("http://localhost:3000")
        );
        assert_eq!(
            super::parse_indexeddb_origin("https_example.com_+443.indexeddb.leveldb"),
            None
        );
        assert_eq!(
            super::parse_indexeddb_origin("ftp_example.com_0.indexeddb.leveldb"),
            None
        );
    }

    #[test]
    fn stored_cookies_filters_non_finite_expiry_and_maps_same_site() {
        let answer = r#"{"cookies":[
            {"name":"a","value":"1","domain":"example.com","session":false,"expires":1700000000.5,"sameSite":"Lax","secure":true,"httpOnly":true},
            {"name":"b","value":"2","domain":"example.com","session":false,"expires":-1,"sameSite":"Strict"},
            {"name":"c","value":"3","domain":"example.com","session":true,"expires":1700000000,"sameSite":"None"}
        ]}"#;
        let cookies = super::stored_cookies(answer);
        assert_eq!(cookies.len(), 3);
        assert_eq!(cookies[0].expires_unix_s, Some(1_700_000_000));
        assert_eq!(cookies[0].same_site, crate::migration::SameSite::Lax);
        assert_eq!(cookies[1].expires_unix_s, None);
        assert_eq!(cookies[1].same_site, crate::migration::SameSite::Strict);
        assert_eq!(cookies[2].expires_unix_s, None);
        assert!(cookies[2].is_session);
        assert_eq!(cookies[2].same_site, crate::migration::SameSite::None);
    }

    #[test]
    fn decode_devtools_base64_data_validates_json_and_base64() {
        assert_eq!(
            super::decode_devtools_base64_data(r#"{"data":"aGVsbG8="}"#, "missing"),
            Ok(b"hello".to_vec())
        );
        assert_eq!(
            super::decode_devtools_base64_data(r#"{}"#, "no picture"),
            Err("no picture".into())
        );
        assert!(super::decode_devtools_base64_data("not json", "missing").is_err());
        assert!(super::decode_devtools_base64_data(r#"{"data":"***"}"#, "missing").is_err());
    }

    #[test]
    fn editable_menu_respects_cef_capabilities_and_localizes_commands() {
        use ::cef::sys::cef_context_menu_edit_state_flags_t as Flags;
        let mut target = super::cef_view::MenuTarget {
            editable: true,
            edit_flags: Flags::CM_EDITFLAG_CAN_UNDO.0 | Flags::CM_EDITFLAG_CAN_PASTE.0,
            ..Default::default()
        };
        let state = super::TabState::default();
        let rows = super::menu_items(&target, &state);
        assert!(rows.iter().all(|row| row.label.starts_with("page_menu.")));
        assert!(rows
            .iter()
            .any(|row| row.id == super::MENU_UNDO && row.enabled));
        assert!(rows
            .iter()
            .any(|row| row.id == super::MENU_CUT && !row.enabled));
        assert!(!rows.iter().any(|row| row.id == super::MENU_PASTE_PLAIN));
        target.edit_flags |= Flags::CM_EDITFLAG_CAN_EDIT_RICHLY.0;
        assert!(super::menu_items(&target, &state)
            .iter()
            .any(|row| row.id == super::MENU_PASTE_PLAIN && row.enabled));
    }

    #[test]
    fn insert_menu_target_caps_pending_menus() {
        let mut menus = std::collections::HashMap::new();
        for id in 1..=(super::MAX_PENDING_MENUS as u64 + 5) {
            super::insert_menu_target(
                &mut menus,
                id,
                super::cef_view::MenuTarget {
                    x: id as i32,
                    y: 0,
                    page_url: String::new(),
                    edit_flags: 0,
                    link_url: String::new(),
                    source_url: String::new(),
                    image_serial: None,
                    image_actions: Default::default(),
                    selection: String::new(),
                    editable: false,
                },
            );
        }
        assert_eq!(menus.len(), super::MAX_PENDING_MENUS);
        assert!(!menus.contains_key(&1));
        assert!(!menus.contains_key(&5));
        assert!(menus.contains_key(&6));
        assert!(menus.contains_key(&(super::MAX_PENDING_MENUS as u64 + 5)));
    }

    #[test]
    fn classify_ipc_message_enforces_size_and_origin_rules() {
        let internal = "velocity-internal://localhost/pages/settings.html";
        let attribution = Attribution::new(UrlFlavor::CustomScheme, None);
        attribution.expect(internal);
        assert!(matches!(
            classify_ipc_message(UrlFlavor::CustomScheme, &attribution, internal, true, "{}"),
            IpcOutcome::Trusted
        ));
        let oversized = "x".repeat(super::MAX_MESSAGE_BYTES + 1);
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                internal,
                true,
                &oversized,
            ),
            IpcOutcome::Rejected
        ));
        assert!(matches!(
            classify_ipc_message(UrlFlavor::CustomScheme, &attribution, internal, false, "{}"),
            IpcOutcome::Rejected
        ));
        assert!(matches!(
            classify_ipc_message(
                UrlFlavor::CustomScheme,
                &attribution,
                "https://example.com/",
                true,
                "{}",
            ),
            IpcOutcome::Rejected
        ));
    }

    #[test]
    fn should_emit_address_change_allows_idle_and_same_origin_spa_only() {
        assert!(!super::should_emit_address_change(
            false,
            "https://a.example/1",
            "https://a.example/1"
        ));
        assert!(super::should_emit_address_change(
            false,
            "https://a.example/1",
            "https://b.example/2"
        ));
        assert!(super::should_emit_address_change(
            true,
            "https://a.example/1",
            "https://a.example/2"
        ));
        assert!(!super::should_emit_address_change(
            true,
            "https://a.example/1",
            "https://b.example/1"
        ));
        assert!(!super::should_emit_address_change(
            true,
            "about:blank",
            "https://a.example/"
        ));
    }

    #[test]
    fn collect_clear_origins_merges_dedups_and_ignores_non_web_current_url() {
        let cookie_answer = r#"{"cookies":[{"domain":".example.com"},{"domain":"::1"}]}"#;
        let extra = vec![
            "https://example.com".to_string(),
            "http://localhost:3000".to_string(),
        ];
        assert_eq!(
            super::collect_clear_origins(cookie_answer, "https://active.example/page", &extra),
            vec![
                "http://[::1]",
                "http://example.com",
                "http://localhost:3000",
                "https://[::1]",
                "https://active.example",
                "https://example.com",
            ]
        );
        assert_eq!(
            super::collect_clear_origins("{}", "about:blank", &[]),
            Vec::<String>::new()
        );
    }

    #[test]
    fn renderer_gone_clears_stale_menus_and_icon_state() {
        let events = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let seen = events.clone();
        let sink = super::ViewSink::new(move |event| seen.borrow_mut().push(event));
        let shared = super::ContentShared {
            current_url: std::cell::RefCell::new(String::new()),
            pending_url: std::cell::RefCell::new(String::new()),
            frame_navigations: crate::privacy::FrameNavigations::default(),
            filter: std::sync::Arc::default(),
            attribution: crate::security::attribution::Attribution::new(
                UrlFlavor::CustomScheme,
                None,
            ),
            focus_requested: std::cell::Cell::new(None),
            file_urls_enabled: std::cell::Cell::new(false),
            rejected_messages: std::cell::Cell::new(0),
            denied_navigations: std::cell::Cell::new(0),
            download_dir: std::rc::Rc::new(std::cell::RefCell::new(std::path::PathBuf::new())),
            ask_download_location: std::rc::Rc::new(std::cell::Cell::new(false)),
            active_downloads: std::cell::Cell::new(0),
            flavor: UrlFlavor::CustomScheme,
        };
        let state = super::TabState::default();
        let target = |x| super::cef_view::MenuTarget {
            x,
            y: 0,
            page_url: String::new(),
            edit_flags: 0,
            link_url: String::new(),
            source_url: String::new(),
            image_serial: None,
            image_actions: Default::default(),
            selection: String::new(),
            editable: false,
        };
        for i in 0..=(super::MAX_PENDING_MENUS as i32 + 3) {
            super::tab_event(
                &shared,
                &state,
                &sink,
                0,
                super::cef_view::ViewEvent::ContextMenu(target(i)),
            );
        }
        assert_eq!(state.menus.borrow().len(), super::MAX_PENDING_MENUS);
        let req = state
            .icon_requests
            .borrow_mut()
            .begin(
                "https://a.example/",
                &["https://a.example/favicon.ico".into()],
            )
            .expect("icon request active");
        assert!(req.applies_to("https://a.example/"));

        super::tab_event(
            &shared,
            &state,
            &sink,
            0,
            super::cef_view::ViewEvent::RendererGone {
                status: 1,
                code: -1,
                text: "crash".into(),
            },
        );
        assert!(state.menus.borrow().is_empty());
        assert!(!req.applies_to("https://a.example/"));
    }
}
