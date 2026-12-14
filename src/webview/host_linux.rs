//! Creation and control of WebViews for the Linux development shell (WebKitGTK through wry).
//!
//! Two kinds of WebView exist:
//!
//! * **UI views** show the trusted browser UI (`velocity-ui` bundle). They can
//!   never navigate anywhere else.
//! * **Content views** show tabs: web pages and the `velocity://` pages. Their
//!   navigations are checked against the navigation policy, and messages from
//!   documents that are not internal pages are dropped before they reach the
//!   browser.

use std::{
    borrow::Cow,
    cell::{Cell, RefCell},
    path::PathBuf,
    rc::Rc,
};

use wry::{
    dpi::{LogicalPosition, LogicalSize},
    http::{Request, Response},
    NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder,
};

use super::events::{ViewEvent, ViewId};
use crate::{
    browser::layout::Rect,
    navigation::{
        internal::{classify_origin, OriginKind, UrlFlavor},
        UI_PROTOCOL,
    },
    security::{attribution::Attribution, ipc::MAX_MESSAGE_BYTES},
    ui::Bundle,
};

pub(crate) use super::common::LiveView;
pub use super::common::{
    physical_radius_px, Appearance, ContentSettings, ContentShared, ContentSpec, DataKinds,
    DownloadAction, ExtensionOrder, ExtensionPlan, ExtensionPopupSpec, HostError, NetContext,
    Parent, Result, StoredCookie, UiSpec, ViewSink, BACKGROUND, EXTENSION_BACKGROUND,
    LIGHT_BACKGROUND, POPUP_RADIUS_DIP, WEBRTC_GUARD,
};

/// Gives a view its background and tells WebKitGTK whether to prefer a dark
/// color scheme via GTK's application setting.
fn apply_appearance(webview: &WebView, appearance: Appearance) {
    let _ = webview.set_background_color(appearance.background());
    use gtk::prelude::*;
    if let Some(settings) = gtk::Settings::default() {
        if settings.is_gtk_application_prefer_dark_theme() != appearance.dark {
            settings.set_gtk_application_prefer_dark_theme(appearance.dark);
        }
    }
}

impl NetContext {
    /// Roles of this context's engine processes, when the engine reports them.
    pub fn process_kinds(&self) -> Vec<(u32, String)> {
        Vec::new()
    }

    /// Has a WebView been created in this context yet?
    pub fn is_started(&self) -> bool {
        true
    }

    /// Carries out the waiting plan through `webview` (see
    /// [`NetContext::extension_order`]).
    fn apply_extension_plan(&mut self, webview: &WebView) {
        let data_dir = self.data_dir.clone();
        let Some(order) = self.extension_order(&data_dir) else {
            return;
        };
        let _ = webview;
        (order.done)(crate::extensions::EngineReport {
            unavailable: Some("extensions are not supported in the Linux development shell".into()),
            ..Default::default()
        });
    }
}

fn to_wry_rect(rect: Rect) -> wry::Rect {
    wry::Rect {
        position: LogicalPosition::new(rect.x, rect.y).into(),
        size: LogicalSize::new(rect.width.max(0.0), rect.height.max(0.0)).into(),
    }
}

fn protocol_response(bundle: Bundle, request: &Request<Vec<u8>>) -> Response<Cow<'static, [u8]>> {
    let fetch_dest = request
        .headers()
        .get("sec-fetch-dest")
        .and_then(|value| value.to_str().ok());
    let asset = crate::ui::serve(
        bundle,
        &request.uri().to_string(),
        request.method().as_str(),
        fetch_dest,
    );
    let mut builder = Response::builder()
        .status(asset.status)
        .header("Content-Type", asset.content_type);
    for (name, value) in &asset.headers {
        builder = builder.header(*name, value.as_str());
    }
    builder.body(asset.body).unwrap_or_else(|_| {
        Response::builder()
            .status(500)
            .body(Cow::Borrowed(&b""[..]))
            .expect("static response")
    })
}

fn with_protocol(builder: WebViewBuilder<'_>, bundle: Bundle) -> WebViewBuilder<'_> {
    builder.with_custom_protocol(bundle.protocol().to_string(), move |_id, request| {
        protocol_response(bundle, &request)
    })
}

fn guarded(builder: WebViewBuilder<'_>, guard: bool) -> WebViewBuilder<'_> {
    if guard {
        builder.with_initialization_script(WEBRTC_GUARD)
    } else {
        builder
    }
}

fn create_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    private: bool,
    configure: impl for<'a> Fn(WebViewBuilder<'a>) -> WebViewBuilder<'a>,
) -> Result<WebView> {
    use wry::WebViewBuilderExtUnix;
    let guard = context.webrtc_guarded;
    if private {
        // wry gives incognito views their own ephemeral context, so the
        // protocols have to be registered on the view itself.
        let builder = WebViewBuilder::new().with_incognito(true);
        let builder = with_protocol(with_protocol(builder, Bundle::Ui), Bundle::Internal);
        return Ok(configure(guarded(builder, guard)).build_gtk(parent.fixed)?);
    }
    // WebKit registers custom protocols per context, once.
    let need_ui = !context
        .web_context
        .is_custom_protocol_registered(UI_PROTOCOL);
    let need_internal = !context
        .web_context
        .is_custom_protocol_registered(crate::navigation::INTERNAL_PROTOCOL);
    let gateway_port = context.gateway_port;
    let mut builder = WebViewBuilder::new_with_web_context(&mut context.web_context);
    if need_ui {
        builder = with_protocol(builder, Bundle::Ui);
    }
    if need_internal {
        builder = with_protocol(builder, Bundle::Internal);
    }
    if let Some(port) = gateway_port {
        builder = builder.with_proxy_config(wry::ProxyConfig::Http(wry::ProxyEndpoint {
            host: "127.0.0.1".into(),
            port: port.to_string(),
        }));
    }
    Ok(configure(guarded(builder, guard)).build_gtk(parent.fixed)?)
}

// ---------------------------------------------------------------------------
// UI views
// ---------------------------------------------------------------------------

/// A WebView showing the trusted browser UI.
pub struct UiView {
    pub id: ViewId,
    webview: WebView,
    /// Whether it was last asked to show (the self-test reads it).
    shown: Cell<bool>,
}

pub fn create_ui_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: UiSpec,
    sink: ViewSink,
) -> Result<UiView> {
    let origin = spec.flavor.origin(UI_PROTOCOL);
    let url = format!("{origin}/{}", spec.document);
    let flavor = spec.flavor;
    let webview = create_view(parent, context, false, |builder| {
        let ipc_sink = sink.clone();
        builder
            .with_url(url.clone())
            .with_bounds(to_wry_rect(spec.bounds))
            .with_visible(spec.visible)
            .with_focused(false)
            .with_background_color(spec.appearance.background())
            .with_devtools(spec.devtools)
            .with_hotkeys_zoom(false)
            .with_back_forward_navigation_gestures(false)
            .with_ipc_handler(move |request: Request<String>| {
                let source_url = request.uri().to_string();
                let body = request.into_body();
                if classify_origin(flavor, &source_url) == OriginKind::Ui
                    && body.len() <= MAX_MESSAGE_BYTES
                {
                    ipc_sink.send(ViewEvent::Ipc { source_url, body });
                }
            })
            // The UI documents stay on their own origin, always.
            .with_navigation_handler(move |target: String| {
                classify_origin(flavor, &target) == OriginKind::Ui
            })
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny)
    })?;
    Ok(UiView {
        id: spec.id,
        webview,
        shown: Cell::new(spec.visible),
    })
}

fn clear_profile_data(
    webview: &WebView,
    kinds: DataKinds,
    done: impl FnOnce(std::result::Result<(), String>) + 'static,
) {
    // The development shell's engine only offers "everything".
    if kinds.cookies && kinds.cache && kinds.site_storage {
        done(
            webview
                .clear_all_browsing_data()
                .map_err(|err| err.to_string()),
        );
    } else {
        done(Err(
            "selective clearing is only available on Windows (CEF)".to_string()
        ));
    }
}

fn clear_profile_data_blocking(webview: &WebView, kinds: DataKinds, _timeout: std::time::Duration) {
    if kinds.cookies && kinds.cache {
        let _ = webview.clear_all_browsing_data();
    }
}

impl UiView {
    pub fn clear_browsing_data(
        &self,
        kinds: DataKinds,
        done: impl FnOnce(std::result::Result<(), String>) + 'static,
    ) {
        clear_profile_data(&self.webview, kinds, done);
    }

    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        clear_profile_data_blocking(&self.webview, kinds, timeout);
    }

    pub fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "UI script evaluation failed");
        }
    }

    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        if let Err(err) = self.webview.evaluate_script_with_callback(script, done) {
            tracing::debug!(%err, "UI script evaluation failed");
        }
    }

    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        context.apply_extension_plan(&self.webview);
    }

    pub fn load_document(&self, flavor: UrlFlavor, document: &str) {
        let url = format!("{}/{document}", flavor.origin(UI_PROTOCOL));
        if let Err(err) = self.webview.load_url(&url) {
            tracing::warn!(%err, "a UI document could not be loaded again");
        }
    }

    pub fn set_appearance(&self, appearance: Appearance) {
        apply_appearance(&self.webview, appearance);
    }

    pub fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
    }

    pub fn set_visible(&self, visible: bool) {
        self.shown.set(visible);
        let _ = self.webview.set_visible(visible);
    }

    pub fn is_shown(&self) -> bool {
        self.shown.get()
    }

    pub fn focus(&self) {
        let _ = self.webview.focus();
    }

    pub fn raise(&self) {
        raise(&self.webview);
    }

    pub fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    pub fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }
}

fn raise(webview: &WebView) {
    use gtk::prelude::WidgetExt;
    use wry::WebViewExtUnix;
    if let Some(window) = webview.webview().window() {
        window.raise();
    }
}

// ---------------------------------------------------------------------------
// Extension windows
// ---------------------------------------------------------------------------

/// Stub extension popup view for the Linux development shell (extensions only
/// run on Windows/CEF).
pub struct ExtensionPopupView {
    pub id: ViewId,
    webview: WebView,
    _live: LiveView,
}

pub fn create_extension_popup_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: ExtensionPopupSpec,
    sink: ViewSink,
) -> Result<ExtensionPopupView> {
    let Some(extension) = crate::extensions::id::extension_of_url(&spec.url).map(str::to_string)
    else {
        return Err(HostError::Platform("not a page of an extension".into()));
    };
    let url = spec.url.clone();
    let webview = create_view(parent, context, false, |builder| {
        let nav_extension = extension.clone();
        let ipc_extension = extension.clone();
        let ipc_sink = sink.clone();
        let title_sink = sink.clone();
        let builder = if spec.windows {
            builder.with_initialization_script(crate::extensions::windows::SHIM)
        } else {
            builder
        };
        builder
            .with_url(url.clone())
            .with_document_title_changed_handler(move |title| {
                title_sink.send(ViewEvent::TitleChanged(title));
            })
            .with_bounds(to_wry_rect(spec.bounds))
            .with_visible(false)
            .with_focused(false)
            .with_background_color(EXTENSION_BACKGROUND)
            .with_devtools(spec.devtools)
            .with_hotkeys_zoom(false)
            .with_back_forward_navigation_gestures(false)
            .with_general_autofill_enabled(spec.general_autofill)
            .with_navigation_handler(move |target: String| {
                crate::extensions::id::extension_of_url(&target) == Some(nav_extension.as_str())
            })
            .with_ipc_handler(move |request: Request<String>| {
                let source_url = request.uri().to_string();
                let body = request.into_body();
                if body.len() <= MAX_MESSAGE_BYTES
                    && crate::extensions::id::extension_of_url(&source_url)
                        == Some(ipc_extension.as_str())
                {
                    ipc_sink.send(ViewEvent::Ipc { source_url, body });
                }
            })
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny)
    })?;
    Ok(ExtensionPopupView {
        id: spec.id,
        webview,
        _live: LiveView::new(&context.live),
    })
}

impl ExtensionPopupView {
    pub fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "a script in an extension's window failed");
        }
    }

    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) -> bool {
        match self.webview.evaluate_script_with_callback(script, done) {
            Ok(()) => true,
            Err(err) => {
                tracing::debug!(%err, "a script in an extension's window failed");
                false
            }
        }
    }

    pub fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    pub fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
    }

    pub fn set_visible(&self, visible: bool) {
        let _ = self.webview.set_visible(visible);
    }

    pub fn focus(&self) {
        let _ = self.webview.focus();
    }

    pub fn raise(&self) {
        raise(&self.webview);
    }

    pub fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        let _ = (key, action);
        false
    }

    pub fn has_active_downloads(&self) -> bool {
        false
    }
}

// ---------------------------------------------------------------------------
// Content views
// ---------------------------------------------------------------------------

/// A WebView showing a tab.
pub struct ContentView {
    pub id: ViewId,
    webview: WebView,
    pub shared: Rc<ContentShared>,
    _live: LiveView,
    /// Last visibility given to the engine (each change is a call into it).
    visible: Cell<bool>,
    /// The window layout this view's bounds were last set for.
    layout_epoch: Cell<u64>,
}

pub fn create_content_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: ContentSpec,
    sink: ViewSink,
) -> Result<ContentView> {
    let flavor = spec.flavor;
    let shared = Rc::new(ContentShared {
        current_url: RefCell::new(String::new()),
        pending_url: RefCell::new(String::new()),
        frame_navigations: crate::privacy::FrameNavigations::default(),
        filter: spec.settings.filter.clone(),
        attribution: Attribution::new(flavor, spec.url.as_deref()),
        focus_requested: Cell::new(None),
        file_urls_enabled: Cell::new(spec.settings.file_urls),
        rejected_messages: Cell::new(0),
        denied_navigations: Cell::new(0),
        download_dir: Rc::new(RefCell::new(spec.settings.download_dir.clone())),
        ask_download_location: Rc::new(Cell::new(spec.settings.ask_download_location)),
        active_downloads: Cell::new(0),
        flavor,
    });

    let webview = create_view(parent, context, spec.private, |builder| {
        let mut builder = builder
            .with_bounds(to_wry_rect(spec.bounds))
            .with_visible(spec.visible)
            .with_focused(false)
            .with_background_color(spec.settings.appearance.background())
            .with_devtools(spec.settings.devtools)
            .with_hotkeys_zoom(true)
            .with_back_forward_navigation_gestures(true)
            .with_general_autofill_enabled(spec.settings.general_autofill);
        if spec.settings.password_assist {
            builder = builder
                .with_initialization_script(crate::passwords::assist::page_script(!spec.private));
        }
        if let Some(script) = &spec.settings.page_tools {
            builder = builder.with_initialization_script(script.clone());
        }
        if let Some(url) = &spec.url {
            builder = builder.with_url(url.clone());
        }

        let ipc_shared = shared.clone();
        let ipc_sink = sink.clone();
        builder = builder.with_ipc_handler(move |request: Request<String>| {
            let source_url = request.uri().to_string();
            let trusted = matches!(
                classify_origin(ipc_shared.flavor, &source_url),
                OriginKind::Internal(Some(_))
            ) && ipc_shared.attribution.opened_by_browser(&source_url);
            let body = request.into_body();
            if !trusted
                && crate::passwords::assist::is_login_message(&body)
                && crate::navigation::is_web_url(&source_url)
            {
                if let Some(message) = crate::passwords::assist::parse(&body) {
                    ipc_sink.send(ViewEvent::Login {
                        source_url,
                        message,
                    });
                }
                let mut body = body;
                zeroize::Zeroize::zeroize(&mut body);
                return;
            }
            if !trusted
                && crate::browser::page_tools::is_tool_message(&body)
                && crate::navigation::is_web_url(&source_url)
            {
                if let Some(tool) = crate::browser::page_tools::parse(&body) {
                    ipc_sink.send(ViewEvent::PageTool(tool));
                }
                return;
            }
            if !trusted || body.len() > MAX_MESSAGE_BYTES {
                ipc_shared
                    .rejected_messages
                    .set(ipc_shared.rejected_messages.get() + 1);
                return;
            }
            ipc_sink.send(ViewEvent::Ipc { source_url, body });
        });

        let nav_shared = shared.clone();
        let nav_sink = sink.clone();
        builder = builder.with_navigation_handler(move |target: String| {
            nav_shared.on_navigation(&nav_sink, target)
        });

        let new_window_sink = sink.clone();
        builder = builder.with_new_window_req_handler(move |url, _features| {
            new_window_sink.send(ViewEvent::NewWindow {
                url,
                user_gesture: true,
                mode: super::events::OpenMode::Foreground,
            });
            NewWindowResponse::Deny
        });

        let title_sink = sink.clone();
        builder = builder.with_document_title_changed_handler(move |title| {
            title_sink.send(ViewEvent::TitleChanged(title));
        });

        let load_shared = shared.clone();
        let load_sink = sink.clone();
        builder = builder.with_on_page_load_handler(move |event, url| {
            *load_shared.current_url.borrow_mut() = url.clone();
            load_sink.send(match event {
                PageLoadEvent::Started => ViewEvent::LoadStarted { url },
                PageLoadEvent::Finished => ViewEvent::LoadFinished { url },
            });
        });

        attach_basic_downloads(builder, shared.clone(), sink.clone())
    })?;

    Ok(ContentView {
        id: spec.id,
        webview,
        shared,
        _live: LiveView::new(&context.live),
        visible: Cell::new(spec.visible),
        layout_epoch: Cell::new(0),
    })
}

/// Download handling for the development shell (no progress reporting).
fn attach_basic_downloads<'a>(
    builder: WebViewBuilder<'a>,
    shared: Rc<ContentShared>,
    sink: ViewSink,
) -> WebViewBuilder<'a> {
    use super::events::DownloadEvent;
    let keys: Rc<RefCell<Vec<(u64, String, PathBuf)>>> = Rc::new(RefCell::new(Vec::new()));
    let next_key = Rc::new(Cell::new(1u64));
    let started_keys = keys.clone();
    let started_sink = sink.clone();
    let finished_shared = shared.clone();
    builder
        .with_download_started_handler(move |url, path| {
            let suggested = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| "download".into());
            if let Some(package) = crate::extensions::webstore::store_package(&url, &suggested, "")
            {
                started_sink.send(ViewEvent::Download(DownloadEvent::StorePackage {
                    id: package.id,
                    store: package.store,
                }));
                return false;
            }
            let dir = shared.download_dir.borrow().clone();
            let _ = std::fs::create_dir_all(&dir);
            *path = crate::downloads::reserve_unique_path(&dir, &suggested);
            let key = next_key.get();
            next_key.set(key + 1);
            shared
                .active_downloads
                .set(shared.active_downloads.get() + 1);
            started_keys
                .borrow_mut()
                .push((key, url.clone(), path.clone()));
            started_sink.send(ViewEvent::Download(DownloadEvent::Started {
                key,
                url,
                path: path.to_string_lossy().into_owned(),
                mime: String::new(),
                total_bytes: -1,
            }));
            true
        })
        .with_download_completed_handler(move |url, path, success| {
            let key = {
                let mut keys = keys.borrow_mut();
                match keys.iter().position(|(_, u, _)| *u == url) {
                    Some(index) => {
                        let (key, _, reserved) = keys.remove(index);
                        crate::downloads::release_path(&reserved);
                        key
                    }
                    None => return,
                }
            };
            finished_shared
                .active_downloads
                .set(finished_shared.active_downloads.get().saturating_sub(1));
            sink.send(ViewEvent::Download(DownloadEvent::Finished {
                key,
                path: path.map(|p| p.to_string_lossy().into_owned()),
                success,
                cancelled: false,
                error: (!success).then(|| "failed".to_string()),
                // WebKitGTK does not report sizes to this handler.
                received_bytes: -1,
                total_bytes: -1,
            }));
        })
}

impl ContentView {
    pub fn apply_extension_plan(&self, context: &mut NetContext) {
        context.apply_extension_plan(&self.webview);
    }

    pub fn navigate(&self, platform_url: &str) {
        self.shared.attribution.expect(platform_url);
        if let Err(err) = self.webview.load_url(platform_url) {
            tracing::warn!(%err, "navigation failed to start");
        }
    }

    pub fn navigate_replacing(&self, platform_url: &str) {
        self.shared.attribution.expect(platform_url);
        match serde_json::to_string(platform_url) {
            Ok(literal) => self.eval(&format!("location.replace({literal})")),
            Err(_) => self.navigate(platform_url),
        }
    }

    pub fn park(&self) {
        self.set_muted(true);
        self.navigate("about:blank");
    }

    pub fn has_active_downloads(&self) -> bool {
        self.shared.active_downloads.get() > 0
    }

    pub fn reload(&self, bypass_cache: bool) {
        let url = self.shared.current_url.borrow().clone();
        self.shared.attribution.expect(&url);
        let _ = bypass_cache;
        let _ = self.webview.reload();
    }

    pub fn stop(&self) {
        let _ = self.webview.evaluate_script("window.stop()");
    }

    pub fn go_back(&self) {
        self.shared.attribution.expect_history_step();
        let _ = self.webview.go_back();
    }

    pub fn go_forward(&self) {
        self.shared.attribution.expect_history_step();
        let _ = self.webview.go_forward();
    }

    pub fn can_go_back(&self) -> bool {
        self.webview.can_go_back().unwrap_or(false)
    }

    pub fn can_go_forward(&self) -> bool {
        self.webview.can_go_forward().unwrap_or(false)
    }

    pub fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    pub fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "script evaluation failed");
        }
    }

    /// The dev shell's engine reaches the main frame only.
    pub fn eval_in_frames(&self, script: &str) {
        self.eval(script);
    }

    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        if let Err(err) = self.webview.evaluate_script_with_callback(script, done) {
            tracing::debug!(%err, "script evaluation failed");
        }
    }

    pub fn set_appearance(&self, appearance: Appearance) {
        apply_appearance(&self.webview, appearance);
    }

    pub fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
    }

    pub fn set_visible(&self, visible: bool) {
        if self.visible.replace(visible) != visible {
            let _ = self.webview.set_visible(visible);
        }
    }

    pub fn place(&self, bounds: Rect, epoch: u64) -> bool {
        if self.layout_epoch.replace(epoch) == epoch {
            return false;
        }
        self.set_bounds(bounds);
        true
    }

    pub fn raise(&self) {
        raise(&self.webview);
    }

    pub fn focus(&self) {
        self.shared
            .focus_requested
            .set(Some(std::time::Instant::now()));
        let _ = self.webview.focus();
    }

    pub fn zoom(&self, factor: f64) {
        let _ = self.webview.zoom(factor.clamp(0.25, 5.0));
    }

    pub fn print(&self) {
        let _ = self.webview.print();
    }

    pub fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    pub fn set_file_urls_enabled(&self, enabled: bool) {
        self.shared.file_urls_enabled.set(enabled);
    }

    pub fn set_download_dir(&self, dir: PathBuf) {
        *self.shared.download_dir.borrow_mut() = dir;
    }

    pub fn set_ask_download_location(&self, ask: bool) {
        self.shared.ask_download_location.set(ask);
    }

    pub fn resolve_download_path(
        &self,
        request: u64,
        path: Option<crate::downloads::DownloadTarget>,
    ) {
        let _ = (request, path);
    }

    pub fn rejected_messages(&self) -> u64 {
        self.shared.rejected_messages.get()
    }

    pub fn denied_navigations(&self) -> u64 {
        self.shared.denied_navigations.get()
    }

    pub fn set_muted(&self, muted: bool) -> bool {
        let _ = muted;
        false
    }

    pub fn suspend(&self, answered: impl FnOnce(bool) + 'static) -> bool {
        let _ = answered;
        false
    }

    pub fn resume(&self) {}

    pub fn set_low_memory(&self, low: bool) {
        let _ = low;
    }

    pub fn watch_domains(&self, domains: &[String]) {
        let _ = domains;
    }

    pub fn start_filters(&self) {}

    pub fn pump_filters(&self, budget: usize) -> usize {
        let _ = budget;
        0
    }

    pub fn filters_settled(&self) -> bool {
        true
    }

    pub fn set_tracking_prevention(&self, level: crate::settings::TrackingLevel) {
        let _ = level;
    }

    pub fn cookies(&self) -> Vec<wry::cookie::Cookie<'static>> {
        self.webview.cookies().unwrap_or_default()
    }

    pub fn delete_cookie(&self, cookie: &wry::cookie::Cookie<'_>) {
        let _ = self.webview.delete_cookie(cookie);
    }

    pub fn clear_browsing_data(
        &self,
        kinds: DataKinds,
        done: impl FnOnce(std::result::Result<(), String>) + 'static,
    ) {
        clear_profile_data(&self.webview, kinds, done);
    }

    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        clear_profile_data_blocking(&self.webview, kinds, timeout);
    }

    pub fn synthetic_right_click(&self, x: f64, y: f64) -> bool {
        let _ = (x, y);
        false
    }

    pub fn synthetic_left_click(&self, x: f64, y: f64) -> bool {
        let _ = (x, y);
        false
    }

    pub fn clear_origin_storage(&self, origin: &str) -> bool {
        let _ = origin;
        false
    }

    pub fn clear_all_browsing_data(&self) {
        let _ = self.webview.clear_all_browsing_data();
    }

    pub fn find(&self, text: &str, backwards: bool) {
        let Ok(literal) = serde_json::to_string(text) else {
            return;
        };
        self.eval(&format!(
            "(function(){{try{{window.find({literal},false,{backwards},true,false,true,false)}}catch(e){{}}}})()"
        ));
    }

    pub fn find_forget(&self) {}

    pub fn find_stop(&self) {
        self.eval("(function(){try{window.getSelection().removeAllRanges()}catch(e){}})()");
    }

    pub fn add_cookies(&self, cookies: &[crate::migration::Cookie]) -> Option<(usize, usize)> {
        let _ = cookies;
        None
    }

    pub fn read_cookies(
        &self,
        uri: &str,
        done: impl FnOnce(std::result::Result<Vec<StoredCookie>, String>) + 'static,
    ) {
        let _ = uri;
        done(Err("the engine offers no cookie store here".into()));
    }

    pub fn answer_login(&self, _request: u64, _login: Option<(&str, &str)>) {}

    pub fn answer_dialog(&self, _request: u64, _ok: bool, _text: Option<&str>) {}

    pub fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        let _ = (request, allow);
    }

    pub fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        let _ = (request, item);
    }

    pub fn reparent(&self, parent: &Parent<'_>) -> bool {
        use wry::WebViewExtUnix;
        match self.webview.reparent(parent.fixed) {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(%err, "a view could not be moved to another window");
                false
            }
        }
    }

    pub fn devtools_call(
        &self,
        method: &str,
        params: &str,
        done: impl FnOnce(std::result::Result<String, String>) + 'static,
    ) {
        let _ = (method, params);
        done(Err("only CEF is asked".into()));
    }

    pub fn print_pdf(&self, done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static) {
        done(Err(
            "PDF documents of a page are made on Windows (CEF) only".into(),
        ));
    }

    pub fn capture_png(&self, done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static) {
        done(Err(
            "pictures of a page are taken on Windows (CEF) only".into()
        ));
    }

    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        let _ = (key, action);
        false
    }
}

/// WebKitGTK does not adopt CEF-style `on_before_popup` views.
pub fn take_pending_popup(_token: u64) -> Option<ContentView> {
    None
}

/// Puts text on the system clipboard (the bar of a selection).
pub fn copy_text(text: &str) {
    let clipboard = gtk::Clipboard::get(&gtk::gdk::SELECTION_CLIPBOARD);
    clipboard.set_text(text);
}
