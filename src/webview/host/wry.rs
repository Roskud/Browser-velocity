//! The engine of [`super`] through wry: WebView2 on Windows, WebKitGTK in
//! the Linux development shell. Everything WebView2-specific that wry does
//! not expose lives in `win.rs`.

#[cfg(not(windows))]
use std::borrow::Cow;
#[cfg(not(windows))]
use std::cell::{Cell, RefCell};
use std::{path::PathBuf, rc::Rc};

#[cfg(not(windows))]
use wry::http::Response;
use wry::{
    dpi::{LogicalPosition, LogicalSize},
    http::Request,
    NewWindowResponse, PageLoadEvent, WebView, WebViewBuilder,
};

use super::{
    Appearance, Backend, ContentBackend, ContentShared, ContentSpec, DataKinds, Done,
    DownloadAction, ExtensionPopupSpec, NetContext, Parent, PopupBackend, Result, StoredCookie,
    UiBackend, UiSpec, ViewSink, EXTENSION_BACKGROUND, WEBRTC_GUARD,
};
#[cfg(windows)]
use super::{ExtensionOrder, ExtensionPlan, HostError, POPUP_RADIUS_DIP};
use crate::{
    browser::layout::Rect,
    navigation::{
        internal::{classify_origin, OriginKind},
        UI_PROTOCOL,
    },
    security::ipc::MAX_MESSAGE_BYTES,
    ui::Bundle,
    webview::{engine::Engine, events::ViewEvent},
};

/// The engine of wry, the browser's own.
pub struct WryBackend;

/// What wry's engine keeps of a network context: on Windows its WebView2
/// environment, made with the context's first view; in the development
/// shell its WebKit context.
pub struct WryContext {
    #[cfg(windows)]
    pub(in crate::webview) environment:
        Option<webview2_com::Microsoft::Web::WebView2::Win32::ICoreWebView2Environment>,
    #[cfg(not(windows))]
    web_context: Option<wry::WebContext>,
}

impl WryContext {
    pub(super) fn new() -> WryContext {
        WryContext {
            #[cfg(windows)]
            environment: None,
            #[cfg(not(windows))]
            web_context: None,
        }
    }
}

impl Backend for WryBackend {
    fn engine(&self) -> Engine {
        if cfg!(windows) {
            Engine::WebView2
        } else {
            Engine::WebKitGtk
        }
    }

    fn version(&self) -> Option<String> {
        wry::webview_version().ok().filter(|v| !v.is_empty())
    }

    fn create_ui_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &UiSpec,
        sink: ViewSink,
    ) -> Result<Box<dyn UiBackend>> {
        Ok(Box::new(create_ui_view(parent, context, spec, sink)?))
    }

    fn create_extension_popup_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &ExtensionPopupSpec,
        extension: &str,
        sink: ViewSink,
    ) -> Result<Box<dyn PopupBackend>> {
        Ok(Box::new(create_extension_popup_view(
            parent, context, spec, extension, sink,
        )?))
    }

    fn create_content_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &ContentSpec,
        shared: Rc<ContentShared>,
        sink: ViewSink,
    ) -> Result<Box<dyn ContentBackend>> {
        Ok(Box::new(create_content_view(
            parent, context, spec, shared, sink,
        )?))
    }

    fn process_kinds(&self, context: &NetContext) -> Vec<(u32, String)> {
        #[cfg(windows)]
        {
            context
                .wry
                .environment
                .as_ref()
                .map(crate::webview::win::process_kinds)
                .unwrap_or_default()
        }
        #[cfg(not(windows))]
        {
            let _ = context;
            Vec::new()
        }
    }

    fn is_started(&self, context: &NetContext) -> bool {
        #[cfg(windows)]
        {
            context.wry.environment.is_some()
        }
        #[cfg(not(windows))]
        {
            let _ = context;
            true
        }
    }
}

#[cfg(windows)]
fn engine_theme(theme: crate::settings::Theme) -> wry::Theme {
    match theme {
        crate::settings::Theme::Dark => wry::Theme::Dark,
        crate::settings::Theme::Light => wry::Theme::Light,
        crate::settings::Theme::System => wry::Theme::Auto,
    }
}

/// Gives a view its background and tells the engine which color scheme
/// pages are to be offered. On Windows the scheme belongs to the engine
/// profile, so telling it through any view of a profile reaches all of them;
/// WebKitGTK takes it from GTK's preference of a dark theme, which is the
/// whole process's - and which the browser's own documents see as well.
fn apply_appearance(webview: &WebView, appearance: Appearance) {
    let _ = webview.set_background_color(appearance.background());
    #[cfg(windows)]
    {
        use wry::WebViewExtWindows;
        if let Err(err) = webview.set_theme(engine_theme(appearance.theme)) {
            tracing::debug!(%err, "the engine did not take the color scheme");
        }
    }
    #[cfg(not(windows))]
    {
        use gtk::prelude::*;
        if let Some(settings) = gtk::Settings::default() {
            if settings.is_gtk_application_prefer_dark_theme() != appearance.dark {
                settings.set_gtk_application_prefer_dark_theme(appearance.dark);
            }
        }
    }
}

fn to_wry_rect(rect: Rect) -> wry::Rect {
    wry::Rect {
        position: LogicalPosition::new(rect.x, rect.y).into(),
        size: LogicalSize::new(rect.width.max(0.0), rect.height.max(0.0)).into(),
    }
}

#[cfg(not(windows))]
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

/// Carries out the waiting plan through `webview`, if there is one and
/// the engine is not busy with another (the caller comes back when that
/// one has been answered).
fn apply_extension_plan(context: &mut NetContext, webview: &WebView) {
    // An answer that does not come - the view it was asked through is
    // gone, say - must not keep every later plan waiting.
    const GIVEN_UP_AFTER: std::time::Duration = std::time::Duration::from_secs(30);
    if context
        .extension_plan_told
        .get()
        .is_some_and(|told| told.elapsed() < GIVEN_UP_AFTER)
    {
        return;
    }
    let Some(plan) = context.extension_plan.take() else {
        return;
    };
    #[cfg(windows)]
    {
        if context.extensions {
            use crate::extensions::store;
            let ExtensionPlan { wanted, done } = plan;
            let synced = store::read_synced(&context.data_dir);
            // A version the engine was not given yet is installed over
            // the one it has.
            let renew = wanted
                .iter()
                .filter(|extension| synced.get(&extension.id) != Some(&extension.directory))
                .map(|extension| extension.id.clone())
                .collect();
            // Written down before the engine has them: should its answer
            // never come, they are still known as the browser's.
            let ahead = store::synced_ahead(
                &synced,
                wanted.iter().map(|extension| extension.id.as_str()),
            );
            if ahead != synced {
                store::write_synced(&context.data_dir, &ahead);
            }
            let given_before: Vec<String> = synced.into_keys().collect();
            let told = context.extension_plan_told.clone();
            let asked = std::time::Instant::now();
            told.set(Some(asked));
            return crate::webview::win::sync_extensions(
                webview,
                ExtensionOrder {
                    wanted,
                    renew,
                    given_before: given_before.clone(),
                    done: Box::new(move |mut report| {
                        report.given_before = given_before;
                        // An answer after this plan was given up on: a
                        // later plan may have been told since, and what
                        // this one saw is not written down.
                        report.late = told.get() != Some(asked);
                        if !report.late {
                            told.set(None);
                        }
                        done(report)
                    }),
                },
            );
        }
    }
    let _ = webview;
    (plan.done)(crate::extensions::EngineReport {
        unavailable: Some(if cfg!(windows) {
            "extensions are not allowed in this run of the engine".into()
        } else {
            "extensions need the WebView2 engine".into()
        }),
        ..Default::default()
    });
}

/// Which protocols a view serves (Windows registers them per WebView).
#[derive(Clone, Copy, PartialEq, Eq)]
enum ViewClass {
    Ui,
    Content,
    /// An extension's window: it serves none of the browser's documents.
    Extension,
}

#[cfg(not(windows))]
fn with_protocol(builder: WebViewBuilder<'_>, bundle: Bundle) -> WebViewBuilder<'_> {
    builder.with_custom_protocol(bundle.protocol().to_string(), move |_id, request| {
        protocol_response(bundle, &request)
    })
}

/// How long the web engine gets to start before it is reported as broken.
#[cfg(windows)]
const ENVIRONMENT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(45);

/// The guard first, before anything the caller adds, in every view of a
/// guarded context: tabs, popups and extension windows alike.
fn guarded(builder: WebViewBuilder<'_>, guard: bool) -> WebViewBuilder<'_> {
    if guard {
        builder.with_initialization_script(WEBRTC_GUARD)
    } else {
        builder
    }
}

/// Creates a WebView in `context`, applying `configure` to the builder.
fn create_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    class: ViewClass,
    private: bool,
    configure: impl for<'a> Fn(WebViewBuilder<'a>) -> WebViewBuilder<'a>,
) -> Result<WebView> {
    let guard = context.webrtc_guarded;
    #[cfg(windows)]
    {
        use wry::WebViewBuilderExtWindows;
        // The browser's own documents are served by a handler of this
        // module's (`win::attach_bundle`) under their own schemes, not by
        // wry, which can only offer them as `https://<name>.localhost`.
        // The view is given no address to load here: its first document is
        // asked for by the caller, once the handler is in place.
        let build = |environment| -> Result<WebView> {
            let builder = WebViewBuilder::new().with_environment(environment);
            let webview = configure(guarded(builder, guard))
                .with_incognito(private)
                .build_as_child(parent.window)?;
            match class {
                ViewClass::Ui => crate::webview::win::attach_bundle(&webview, Bundle::Ui),
                ViewClass::Content => {
                    crate::webview::win::attach_bundle(&webview, Bundle::Internal)
                }
                ViewClass::Extension => {}
            }
            Ok(webview)
        };
        // A private view has a profile of its own, in which extensions do
        // not run: the plan is for the context's ordinary profile. An
        // extension's window lives a moment and leaves plans to the others.
        let carries_plans = !private && class != ViewClass::Extension;
        if let Some(environment) = context.wry.environment.clone() {
            let webview = build(environment)?;
            if carries_plans {
                apply_extension_plan(context, &webview);
            }
            return Ok(webview);
        }
        std::fs::create_dir_all(&context.data_dir)
            .map_err(|e| HostError::Platform(e.to_string()))?;
        // First WebView of the context: create its environment. If a browser
        // process from a previous run (started with different arguments) is
        // still shutting down, creation fails until it is gone, so retry
        // for as long as ENVIRONMENT_TIMEOUT allows.
        let mut last_error = String::new();
        let deadline = std::time::Instant::now() + ENVIRONMENT_TIMEOUT;
        // Bounded by the deadline alone, not by a fixed attempt count: a
        // previous run's browser process that is still shutting down can
        // make every attempt fail fast, and the point of ENVIRONMENT_TIMEOUT
        // is to keep trying for its whole duration regardless of how many
        // quick failures that takes.
        let mut attempt = 0u32;
        while let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) {
            attempt += 1;
            match crate::webview::win::create_environment(
                &context.data_dir,
                &context.browser_args,
                context.extensions,
                remaining,
            ) {
                Ok(environment) => {
                    context.wry.environment = Some(environment.clone());
                    let webview = build(environment)?;
                    if carries_plans {
                        apply_extension_plan(context, &webview);
                    }
                    return Ok(webview);
                }
                Err(err) => {
                    tracing::warn!(attempt, %err, context = %context.name, "WebView2 environment not ready");
                    last_error = err;
                    // The window's messages keep being handled while it waits.
                    let (_never, nothing) = std::sync::mpsc::channel::<()>();
                    let _ = crate::webview::win::pump_until(
                        &nothing,
                        std::time::Duration::from_millis(250),
                    );
                }
            }
        }
        Err(HostError::Platform(last_error))
    }
    #[cfg(not(windows))]
    {
        use wry::WebViewBuilderExtUnix;
        let _ = class;
        if private {
            // wry gives incognito views their own ephemeral context, so the
            // protocols have to be registered on the view itself.
            let builder = WebViewBuilder::new().with_incognito(true);
            let builder = with_protocol(with_protocol(builder, Bundle::Ui), Bundle::Internal);
            return Ok(configure(guarded(builder, guard)).build_gtk(parent.fixed)?);
        }
        // WebKit registers custom protocols per context, once.
        let gateway_port = context.gateway_port;
        let data_dir = context.data_dir.clone();
        let web_context = context
            .wry
            .web_context
            .get_or_insert_with(|| wry::WebContext::new(Some(data_dir)));
        let need_ui = !web_context.is_custom_protocol_registered(UI_PROTOCOL);
        let need_internal =
            !web_context.is_custom_protocol_registered(crate::navigation::INTERNAL_PROTOCOL);
        let mut builder = WebViewBuilder::new_with_web_context(web_context);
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
}

// ---------------------------------------------------------------------------
// UI views
// ---------------------------------------------------------------------------

/// A WebView of wry showing the trusted browser UI.
struct WryUi {
    webview: WebView,
    #[cfg_attr(not(windows), allow(dead_code))]
    rounded: bool,
}

fn create_ui_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: &UiSpec,
    sink: ViewSink,
) -> Result<WryUi> {
    let origin = spec.flavor.origin(UI_PROTOCOL);
    let url = format!("{origin}/{}", spec.document);
    let flavor = spec.flavor;
    let webview = create_view(parent, context, ViewClass::Ui, false, |builder| {
        let ipc_sink = sink.clone();
        // On Windows the document is asked for below, once it can be served.
        #[cfg(not(windows))]
        let builder = builder.with_url(url.clone());
        let builder = builder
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
                // The navigation handler below already keeps this view from
                // ever loading anything but a UI document, but an IPC
                // callback is not guaranteed to report that top document's
                // own URL rather than some frame inside it - checked here
                // too, the same as the content view's handler does for its
                // own trust decision.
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
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny);
        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows;
            builder
                .with_browser_accelerator_keys(false)
                .with_default_context_menus(true)
                .with_theme(engine_theme(spec.appearance.theme))
        };
        builder
    })?;
    let view = WryUi {
        webview,
        rounded: spec.rounded,
    };
    #[cfg(windows)]
    {
        crate::webview::win::attach_ui(&view.webview, sink);
        if spec.rounded {
            crate::webview::win::round_window_corners(&view.webview, POPUP_RADIUS_DIP);
        }
        if let Err(err) = view.webview.load_url(&url) {
            tracing::error!(%err, "the UI document could not be loaded");
        }
    }
    Ok(view)
}

/// Clears browsing data of the engine profile `webview` belongs to. `done`
/// runs on the UI thread, possibly before this returns.
fn clear_profile_data(
    webview: &WebView,
    kinds: DataKinds,
    done: impl FnOnce(std::result::Result<(), String>) + 'static,
) {
    #[cfg(windows)]
    crate::webview::win::clear_browsing_data(webview, kinds, done);
    #[cfg(not(windows))]
    {
        // The development shell's engine only offers "everything".
        if kinds.cookies && kinds.cache && kinds.site_storage {
            done(
                webview
                    .clear_all_browsing_data()
                    .map_err(|err| err.to_string()),
            );
        } else {
            done(Err(
                "selective clearing is only available with WebView2".to_string()
            ));
        }
    }
}

/// Clears data of the engine profile `webview` belongs to and waits for it,
/// at most `timeout`.
fn clear_profile_data_blocking(webview: &WebView, kinds: DataKinds, timeout: std::time::Duration) {
    #[cfg(windows)]
    {
        let (tx, rx) = std::sync::mpsc::channel();
        crate::webview::win::clear_browsing_data(webview, kinds, move |result| {
            let _ = tx.send(result);
        });
        match crate::webview::win::pump_until(&rx, timeout) {
            Some(Ok(())) => {}
            Some(Err(err)) => tracing::warn!(%err, "clearing browsing data failed"),
            None => tracing::warn!("clearing browsing data did not finish in time"),
        }
    }
    #[cfg(not(windows))]
    {
        let _ = timeout;
        if kinds.cookies && kinds.cache {
            let _ = webview.clear_all_browsing_data();
        }
    }
}

fn raise(webview: &WebView) {
    #[cfg(windows)]
    crate::webview::win::raise(webview);
    #[cfg(not(windows))]
    {
        use gtk::prelude::WidgetExt;
        use wry::WebViewExtUnix;
        if let Some(window) = webview.webview().window() {
            window.raise();
        }
    }
}

impl UiBackend for WryUi {
    fn clear_browsing_data(&self, kinds: DataKinds, done: Done<()>) {
        clear_profile_data(&self.webview, kinds, done);
    }

    fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        clear_profile_data_blocking(&self.webview, kinds, timeout);
    }

    fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "UI script evaluation failed");
        }
    }

    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) -> bool {
        match self.webview.evaluate_script_with_callback(script, done) {
            Ok(()) => true,
            Err(err) => {
                tracing::debug!(%err, "UI script evaluation failed");
                false
            }
        }
    }

    fn apply_extension_plan(&self, context: &mut NetContext) {
        apply_extension_plan(context, &self.webview);
    }

    fn load_url(&self, url: &str) {
        if let Err(err) = self.webview.load_url(url) {
            tracing::warn!(%err, "a UI document could not be loaded again");
        }
    }

    fn set_appearance(&self, appearance: Appearance) {
        apply_appearance(&self.webview, appearance);
    }

    fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
        // A region fits one size: a popup resized as its page is measured
        // needs it clipped again, or the old one fits the wrong rectangle.
        #[cfg(windows)]
        if self.rounded {
            crate::webview::win::round_window_corners(&self.webview, POPUP_RADIUS_DIP);
        }
    }

    fn set_visible(&self, visible: bool) {
        let _ = self.webview.set_visible(visible);
    }

    fn focus(&self) {
        let _ = self.webview.focus();
    }

    fn raise(&self) {
        raise(&self.webview);
    }

    fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    #[cfg(windows)]
    fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<crate::webview::win::Geometry> {
        crate::webview::win::geometry(&self.webview, parent)
    }

    #[cfg(windows)]
    fn is_shown(&self) -> bool {
        crate::webview::win::is_shown(&self.webview)
    }
}

// ---------------------------------------------------------------------------
// Extension windows
// ---------------------------------------------------------------------------

/// A WebView of wry showing an extension's window.
struct WryPopup {
    webview: WebView,
    /// What only Windows needs of the window: its downloads, same as a
    /// tab's, kept between the browser's own download commands and the
    /// engine (opaque to this module, as `WryContent::win` is).
    #[cfg(windows)]
    win: crate::webview::win::PopupExtras,
}

fn create_extension_popup_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: &ExtensionPopupSpec,
    extension: &str,
    sink: ViewSink,
) -> Result<WryPopup> {
    let extension = extension.to_string();
    let url = spec.url.clone();
    let webview = create_view(parent, context, ViewClass::Extension, false, |builder| {
        #[cfg(not(windows))]
        let builder = builder.with_url(url.clone());
        let nav_extension = extension.clone();
        let ipc_extension = extension.clone();
        let ipc_sink = sink.clone();
        let title_sink = sink.clone();
        let builder = if spec.windows {
            builder.with_initialization_script(crate::extensions::windows::SHIM)
        } else {
            builder
        };
        let builder = builder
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
            // Pages of its own extension only; anything else goes nowhere
            // here. A site it was to go to is reported by a handler that
            // runs after this one and knows whether the user asked for it
            // (`win::attach_extension_popup`).
            .with_navigation_handler(move |target: String| {
                crate::extensions::id::extension_of_url(&target) == Some(nav_extension.as_str())
            })
            // The window's only channel to the host: its own page reporting
            // a click that may open a native file dialog (`FILE_CLICK_SCRIPT`).
            // Checked here too, not just by `is_file_click_signal` - a page
            // that got onto this origin some other way still has no say.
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
            .with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny);
        #[cfg(windows)]
        let builder = {
            use wry::WebViewBuilderExtWindows;
            builder
                .with_browser_accelerator_keys(false)
                .with_default_context_menus(true)
                .with_theme(engine_theme(spec.appearance.theme))
        };
        builder
    })?;
    #[cfg(windows)]
    let win = {
        let win = crate::webview::win::attach_extension_popup(&webview, sink, spec);
        if let Err(err) = webview.load_url(&url) {
            tracing::warn!(%err, "an extension's window failed to start loading");
        }
        win
    };
    #[cfg(not(windows))]
    let _ = sink;
    Ok(WryPopup {
        webview,
        #[cfg(windows)]
        win,
    })
}

impl PopupBackend for WryPopup {
    fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "a script in an extension's window failed");
        }
    }

    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) -> bool {
        match self.webview.evaluate_script_with_callback(script, done) {
            Ok(()) => true,
            Err(err) => {
                tracing::debug!(%err, "a script in an extension's window failed");
                false
            }
        }
    }

    fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    #[cfg(windows)]
    fn engine_settings(&self) -> Option<crate::webview::win::PopupSettings> {
        crate::webview::win::popup_settings(&self.webview)
    }

    #[cfg(windows)]
    fn placement(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<crate::webview::win::Placement> {
        crate::webview::win::placement(&self.webview, parent)
    }

    fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
    }

    fn set_visible(&self, visible: bool) {
        let _ = self.webview.set_visible(visible);
    }

    fn focus(&self) {
        let _ = self.webview.focus();
    }

    fn raise(&self) {
        raise(&self.webview);
    }

    fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    #[cfg(windows)]
    fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<crate::webview::win::Geometry> {
        crate::webview::win::geometry(&self.webview, parent)
    }

    fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        #[cfg(windows)]
        {
            use crate::webview::win::DownloadControl;
            if action == DownloadAction::Review {
                return crate::webview::win::open_download_dialog(&self.webview)
                    && self.win.control_download(key, DownloadControl::Check);
            }
            self.win.control_download(
                key,
                match action {
                    DownloadAction::Pause => DownloadControl::Pause,
                    DownloadAction::Resume => DownloadControl::Resume,
                    _ => DownloadControl::Cancel,
                },
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (key, action);
            false
        }
    }

    /// Does the window's page own a download that is still running? A
    /// window this is true for is kept alive, hidden, until it is false
    /// again, instead of being closed outright (see
    /// `BrowserWindow::close_extension_popup`).
    fn has_active_downloads(&self) -> bool {
        #[cfg(windows)]
        {
            self.win.has_active_downloads()
        }
        #[cfg(not(windows))]
        {
            false
        }
    }
}

// ---------------------------------------------------------------------------
// Content views
// ---------------------------------------------------------------------------

/// A WebView of wry showing a tab.
struct WryContent {
    webview: WebView,
    shared: Rc<ContentShared>,
    /// What only Windows needs of the view (its downloads, filters, find,
    /// permissions...): opaque to this module.
    #[cfg(windows)]
    win: crate::webview::win::ContentExtras,
}

fn create_content_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: &ContentSpec,
    shared: Rc<ContentShared>,
    sink: ViewSink,
) -> Result<WryContent> {
    let webview = create_view(
        parent,
        context,
        ViewClass::Content,
        spec.private,
        |builder| {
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
                // Into the top frame of web pages only: the script checks
                // both itself (on Windows the engine runs it in every frame).
                builder = builder.with_initialization_script(
                    crate::passwords::assist::page_script(!spec.private),
                );
            }
            // On Windows the first address is loaded below, once every
            // handler of the view is in place.
            #[cfg(not(windows))]
            if let Some(url) = &spec.url {
                builder = builder.with_url(url.clone());
            }

            // Messages: only internal pages may talk to the host. Anything else
            // is counted and dropped right here.
            let ipc_shared = shared.clone();
            let ipc_sink = sink.clone();
            builder = builder.with_ipc_handler(move |request: Request<String>| {
                let source_url = request.uri().to_string();
                ipc_shared.deliver_message(&ipc_sink, source_url, request.into_body());
            });

            // Navigation policy.
            let nav_shared = shared.clone();
            let nav_sink = sink.clone();
            builder = builder.with_navigation_handler(move |target: String| {
                nav_shared.on_navigation(&nav_sink, target)
            });

            // A page never gets a window of the engine's: what it asks to
            // open becomes a tab, if anything. On Windows the request is
            // reported by a handler of our own (`win::attach_new_window`),
            // which also knows whether a user gesture is behind it; this
            // engine does not tell, so every request counts as wanted.
            #[cfg(windows)]
            {
                builder =
                    builder.with_new_window_req_handler(|_url, _features| NewWindowResponse::Deny);
            }
            #[cfg(not(windows))]
            {
                let new_window_sink = sink.clone();
                builder = builder.with_new_window_req_handler(move |url, _features| {
                    new_window_sink.send(ViewEvent::NewWindow {
                        url,
                        user_gesture: true,
                    });
                    NewWindowResponse::Deny
                });
            }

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

            #[cfg(windows)]
            {
                use wry::WebViewBuilderExtWindows;
                builder = builder
                    .with_browser_accelerator_keys(true)
                    .with_default_context_menus(true)
                    .with_theme(engine_theme(spec.settings.appearance.theme));
            }
            #[cfg(not(windows))]
            {
                builder = attach_basic_downloads(builder, shared.clone(), sink.clone());
            }
            builder
        },
    )?;

    #[cfg(windows)]
    let win = crate::webview::win::attach_content(&webview, shared.clone(), sink, &spec.settings);
    #[cfg(windows)]
    if let Some(url) = &spec.url {
        if let Err(err) = webview.load_url(url) {
            tracing::warn!(%err, "the first navigation of a view failed to start");
        }
    }

    Ok(WryContent {
        webview,
        shared,
        #[cfg(windows)]
        win,
    })
}

/// Download handling for the development shell (no progress reporting).
#[cfg(not(windows))]
fn attach_basic_downloads<'a>(
    builder: WebViewBuilder<'a>,
    shared: Rc<ContentShared>,
    sink: ViewSink,
) -> WebViewBuilder<'a> {
    use crate::webview::events::DownloadEvent;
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

impl ContentBackend for WryContent {
    fn apply_extension_plan(&self, context: &mut NetContext) {
        apply_extension_plan(context, &self.webview);
    }

    fn load_url(&self, url: &str) {
        if let Err(err) = self.webview.load_url(url) {
            tracing::warn!(%err, "navigation failed to start");
        }
    }

    fn has_active_downloads(&self) -> bool {
        #[cfg(windows)]
        {
            self.win.has_active_downloads()
        }
        #[cfg(not(windows))]
        {
            self.shared.active_downloads.get() > 0
        }
    }

    fn reload(&self, bypass_cache: bool) {
        #[cfg(windows)]
        if bypass_cache && crate::webview::win::hard_reload(&self.webview) {
            return;
        }
        let _ = bypass_cache;
        let _ = self.webview.reload();
    }

    fn stop(&self) {
        #[cfg(windows)]
        crate::webview::win::stop(&self.webview);
        #[cfg(not(windows))]
        let _ = self.webview.evaluate_script("window.stop()");
    }

    fn go_back(&self) {
        let _ = self.webview.go_back();
    }

    fn go_forward(&self) {
        let _ = self.webview.go_forward();
    }

    fn can_go_back(&self) -> bool {
        self.webview.can_go_back().unwrap_or(false)
    }

    fn can_go_forward(&self) -> bool {
        self.webview.can_go_forward().unwrap_or(false)
    }

    fn url(&self) -> String {
        self.webview.url().unwrap_or_default()
    }

    fn eval(&self, script: &str) {
        if let Err(err) = self.webview.evaluate_script(script) {
            tracing::debug!(%err, "script evaluation failed");
        }
    }

    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) {
        if let Err(err) = self.webview.evaluate_script_with_callback(script, done) {
            tracing::debug!(%err, "script evaluation failed");
        }
    }

    fn set_appearance(&self, appearance: Appearance) {
        apply_appearance(&self.webview, appearance);
    }

    fn set_bounds(&self, bounds: Rect) {
        let _ = self.webview.set_bounds(to_wry_rect(bounds));
    }

    fn set_visible(&self, visible: bool) {
        let _ = self.webview.set_visible(visible);
    }

    fn raise(&self) {
        raise(&self.webview);
    }

    fn focus(&self) {
        let _ = self.webview.focus();
    }

    fn zoom(&self, factor: f64) {
        let _ = self.webview.zoom(factor);
    }

    fn print(&self) {
        let _ = self.webview.print();
    }

    fn open_devtools(&self) {
        self.webview.open_devtools();
    }

    fn resolve_download_path(&self, request: u64, path: Option<PathBuf>) {
        #[cfg(windows)]
        self.win.resolve_download_path(request, path);
        #[cfg(not(windows))]
        let _ = (request, path);
    }

    fn set_muted(&self, muted: bool) -> bool {
        #[cfg(windows)]
        {
            crate::webview::win::set_muted(&self.webview, muted)
        }
        #[cfg(not(windows))]
        {
            let _ = muted;
            false
        }
    }

    fn suspend(&self, answered: Box<dyn FnOnce(bool)>) -> bool {
        #[cfg(windows)]
        {
            crate::webview::win::suspend(&self.webview, answered)
        }
        #[cfg(not(windows))]
        {
            let _ = answered;
            false
        }
    }

    fn resume(&self) {
        #[cfg(windows)]
        crate::webview::win::resume(&self.webview);
    }

    fn set_low_memory(&self, low: bool) {
        #[cfg(windows)]
        crate::webview::win::set_low_memory(&self.webview, low);
        #[cfg(not(windows))]
        let _ = low;
    }

    fn watch_domains(&self, domains: &[String]) {
        #[cfg(windows)]
        self.win.filters.watch(domains);
        #[cfg(not(windows))]
        let _ = domains;
    }

    fn start_filters(&self) {
        #[cfg(windows)]
        self.win.filters.start(&self.shared.filter);
    }

    fn pump_filters(&self, budget: usize) -> usize {
        #[cfg(windows)]
        {
            self.win.filters.pump(budget)
        }
        #[cfg(not(windows))]
        {
            let _ = budget;
            0
        }
    }

    fn filters_settled(&self) -> bool {
        #[cfg(windows)]
        {
            self.win.filters.is_settled()
        }
        #[cfg(not(windows))]
        {
            true
        }
    }

    fn set_tracking_prevention(&self, level: crate::settings::TrackingLevel) {
        #[cfg(windows)]
        if let Err(err) = crate::webview::win::set_tracking_prevention(&self.webview, level) {
            tracing::debug!(%err, "cannot set the tracking prevention level");
        }
        #[cfg(not(windows))]
        let _ = level;
    }

    fn cookies(&self) -> Vec<wry::cookie::Cookie<'static>> {
        self.webview.cookies().unwrap_or_default()
    }

    fn delete_cookie(&self, cookie: &wry::cookie::Cookie<'_>) {
        let _ = self.webview.delete_cookie(cookie);
    }

    fn clear_browsing_data(&self, kinds: DataKinds, done: Done<()>) {
        clear_profile_data(&self.webview, kinds, done);
    }

    fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        clear_profile_data_blocking(&self.webview, kinds, timeout);
    }

    fn synthetic_click(&self, x: f64, y: f64, button: &str) -> bool {
        #[cfg(windows)]
        {
            ["mousePressed", "mouseReleased"].iter().all(|kind| {
                crate::webview::win::devtools_command(
                    &self.webview,
                    "Input.dispatchMouseEvent",
                    &serde_json::json!({
                        "type": kind, "x": x, "y": y, "button": button, "clickCount": 1,
                    }),
                )
            })
        }
        #[cfg(not(windows))]
        {
            let _ = (x, y, button);
            false
        }
    }

    fn clear_origin_storage(&self, origin: &str) -> bool {
        #[cfg(windows)]
        {
            crate::webview::win::clear_origin_storage(&self.webview, origin)
        }
        #[cfg(not(windows))]
        {
            let _ = origin;
            false
        }
    }

    fn clear_all_browsing_data(&self) {
        let _ = self.webview.clear_all_browsing_data();
    }

    #[cfg(windows)]
    fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<crate::webview::win::Geometry> {
        crate::webview::win::geometry(&self.webview, parent)
    }

    #[cfg(windows)]
    fn is_shown(&self) -> bool {
        crate::webview::win::is_shown(&self.webview)
    }

    fn find(&self, text: &str, backwards: bool) {
        #[cfg(windows)]
        if self.win.find(&self.webview, text, backwards) {
            return;
        }
        let Ok(literal) = serde_json::to_string(text) else {
            return;
        };
        // window.find(text, caseSensitive, backwards, wrap, wholeWord, inFrames, dialog)
        self.eval(&format!(
            "(function(){{try{{window.find({literal},false,{backwards},true,false,true,false)}}catch(e){{}}}})()"
        ));
    }

    fn find_forget(&self) {
        #[cfg(windows)]
        self.win.find_forget();
    }

    fn find_stop(&self) {
        #[cfg(windows)]
        if self.win.find_stop(&self.webview) {
            return;
        }
        self.eval("(function(){try{window.getSelection().removeAllRanges()}catch(e){}})()");
    }

    fn add_cookies(&self, cookies: &[crate::migration::Cookie]) -> Option<(usize, usize)> {
        #[cfg(windows)]
        {
            let added = crate::webview::win::add_cookies(&self.webview, cookies);
            Some((added.added, added.refused))
        }
        #[cfg(not(windows))]
        {
            let _ = cookies;
            None
        }
    }

    fn read_cookies(&self, uri: &str, done: Done<Vec<StoredCookie>>) {
        #[cfg(windows)]
        crate::webview::win::read_cookies(&self.webview, uri, done);
        #[cfg(not(windows))]
        {
            let _ = uri;
            done(Err("the engine offers no cookie store here".into()));
        }
    }

    fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        #[cfg(windows)]
        self.win.resolve_permission(request, allow);
        #[cfg(not(windows))]
        let _ = (request, allow);
    }

    fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        #[cfg(windows)]
        self.win.select_context_menu_item(request, item);
        #[cfg(not(windows))]
        let _ = (request, item);
    }

    fn reparent(&self, parent: &Parent<'_>) -> bool {
        #[cfg(windows)]
        let moved = {
            use tao::platform::windows::WindowExtWindows;
            use wry::WebViewExtWindows;
            self.webview.reparent(parent.window.hwnd())
        };
        #[cfg(not(windows))]
        let moved = {
            use wry::WebViewExtUnix;
            self.webview.reparent(parent.fixed)
        };
        match moved {
            Ok(()) => true,
            Err(err) => {
                tracing::warn!(%err, "a view could not be moved to another window");
                false
            }
        }
    }

    fn devtools_call(&self, method: &str, params: &str, done: Done<String>) {
        #[cfg(windows)]
        crate::webview::win::devtools_call(&self.webview, method, params, done);
        #[cfg(not(windows))]
        {
            let _ = (method, params);
            done(Err("only WebView2 is asked".into()));
        }
    }

    fn capture_png(&self, done: Done<Vec<u8>>) {
        #[cfg(windows)]
        crate::webview::win::capture_png(&self.webview, done);
        #[cfg(not(windows))]
        done(Err("pictures of a page are taken by WebView2 only".into()));
    }

    fn close_download_dialog(&self) {
        #[cfg(windows)]
        crate::webview::win::close_download_dialog(&self.webview);
    }

    fn download_dialog_open(&self) -> Option<bool> {
        #[cfg(windows)]
        {
            crate::webview::win::download_dialog_open(&self.webview)
        }
        #[cfg(not(windows))]
        {
            None
        }
    }

    fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        #[cfg(windows)]
        {
            use crate::webview::win::DownloadControl;
            if action == DownloadAction::Review {
                return crate::webview::win::open_download_dialog(&self.webview)
                    && self.win.control_download(key, DownloadControl::Check);
            }
            self.win.control_download(
                key,
                match action {
                    DownloadAction::Pause => DownloadControl::Pause,
                    DownloadAction::Resume => DownloadControl::Resume,
                    _ => DownloadControl::Cancel,
                },
            )
        }
        #[cfg(not(windows))]
        {
            let _ = (key, action);
            false
        }
    }
}
