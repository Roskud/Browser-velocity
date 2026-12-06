//! Servo as the engine of the browser's views (`webview::host::Backend`).
//!
//! One Servo for the program, made with the first view. Its threads ask for
//! a turn on the UI thread through the waker the browser's event loop gives
//! (`Backend::start`); the turn is `spin`. Servo draws into the browser's
//! windows itself (`surface`), so the windows' input comes here and goes to
//! the view under the pointer, or the view with the keyboard focus.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use euclid::Scale;
use servo::{
    EventLoopWaker, ImeEvent, InputEvent, Preferences, RenderingContext, Servo, ServoBuilder,
    StorageType, UserContentManager, UserScript, WebViewBuilder,
};
use tao::event::{ElementState, WindowEvent};
use tao::keyboard::ModifiersState;
use tao::window::WindowId;
use url::Url;
use velocity_browser::extensions::runtime::{host::Host, shared};
use velocity_browser::webview::args::EngineRoute;
use velocity_browser::webview::events::DownloadEvent;
use velocity_browser::{
    browser::layout::Rect,
    navigation::internal::{UI_PROTOCOL, UrlFlavor},
    webview::{
        engine::Engine,
        events::ViewEvent,
        host::{
            Backend, ContentBackend, ContentShared, ContentSpec, DataKinds, Done,
            ExtensionPopupSpec, HostError, NetContext, Parent, PopupBackend, Result, UiBackend,
            UiSpec, ViewSink,
        },
    },
};

use crate::bridge;
use crate::input;
use crate::surface::{Layer, Surface};
use crate::views::{Kind, ServoContent, ServoPopup, ServoUi, ViewCore};

/// The browser's own icons drawn as its CSS asks (`icons.js`).
const ICONS_SCRIPT: &str = include_str!("icons.js");

/// The version of Servo this program is built with.
pub const SERVO_VERSION: &str = "0.8.0";

/// Where the pointer and the keyboard are in a window.
#[derive(Default)]
struct WindowInput {
    /// The pointer, in the window's physical pixels.
    x: f64,
    y: f64,
    modifiers: ModifiersState,
    /// The view a held button went down in: it gets the moves and the
    /// release, wherever the pointer goes.
    captured: Option<Weak<Layer>>,
    /// The view with the keyboard focus.
    focused: Option<Weak<Layer>>,
}

pub struct EngineState {
    pub(crate) servo: RefCell<Option<Servo>>,
    wake: RefCell<Option<Arc<dyn Fn() + Send + Sync>>>,
    surfaces: RefCell<HashMap<WindowId, Rc<Surface>>>,
    views: RefCell<Vec<Weak<ViewCore>>>,
    input: RefCell<HashMap<WindowId, WindowInput>>,
    /// WebViews done with, closed on Servo's next turn (not from inside
    /// one of their own callbacks).
    finished: RefCell<Vec<servo::WebView>>,
    /// A private view was made since private browsing was last forgotten.
    private_used: Cell<bool>,
    /// The browser closed its last private window: private browsing is
    /// forgotten once Servo has let go of its views (`spin`).
    forget_private: Cell<bool>,
    /// The views a page asked to open, until their address is known
    /// (`views::NewWindowCatcher`).
    pub(crate) catchers: RefCell<Vec<(std::time::Instant, Rc<crate::views::NewWindowCatcher>)>>,
    /// The browser's downloads, taken from Servo's network once it is made.
    pub(crate) downloads: RefCell<Option<crate::downloads::Downloads>>,
    /// Scripts other threads have for views (a WebAuthn ceremony's answer),
    /// run on the browser's thread at Servo's next turn.
    pub(crate) later: std::sync::mpsc::Sender<(servo::WebViewId, String)>,
    later_received: std::sync::mpsc::Receiver<(servo::WebViewId, String)>,
    /// Responses the network layer saw, for the extensions' `webRequest`
    /// events, taken on the browser's thread at Servo's next turn.
    responses: std::sync::mpsc::Sender<net::velocity_responses::Seen>,
    responses_received: std::sync::mpsc::Receiver<net::velocity_responses::Seen>,
    /// Events other threads have for views (printing's end), handed to
    /// them on the browser's thread at Servo's next turn.
    pub(crate) later_events: std::sync::mpsc::Sender<(servo::WebViewId, ViewEvent)>,
    later_events_received: std::sync::mpsc::Receiver<(servo::WebViewId, ViewEvent)>,
    /// Pages to print, once the user chose the printer (on another
    /// thread: the system's dialog), taken on the browser's thread.
    pub(crate) to_print: std::sync::mpsc::Sender<(servo::WebViewId, crate::print::Output)>,
    to_print_received: std::sync::mpsc::Receiver<(servo::WebViewId, crate::print::Output)>,
    /// What waits on the browser's thread for another thread's answer:
    /// each is asked at Servo's turns until it says it is done.
    pub(crate) waiting: RefCell<Vec<Box<dyn FnMut() -> bool>>>,
    /// What the extensions' host asked of the engine (`ext.rs`).
    pub(crate) ext_asked: Rc<RefCell<crate::ext::Asked>>,
    /// Answers pages that ask where the device is.
    locator: std::cell::OnceCell<Rc<crate::geolocation::Locator>>,
    /// The extensions' backgrounds, by extension.
    pub(crate) backgrounds: RefCell<HashMap<String, Rc<ViewCore>>>,
    /// The extensions' offscreen documents (`chrome.offscreen`), by
    /// extension: pages of theirs, shown nowhere.
    pub(crate) offscreens: RefCell<HashMap<String, Rc<ViewCore>>>,
    /// The route of the default context's views, for views in no context
    /// of the browser's (an extension's background).
    default_route: RefCell<Option<EngineRoute>>,
    /// The extensions whose files chrome-extension:// serves.
    pub(crate) extensions: crate::extension_scheme::Installed,
    /// What the downloads tell, for the views they are of.
    download_events: RefCell<
        Option<
            std::sync::mpsc::Receiver<(
                servo::WebViewId,
                velocity_browser::webview::events::DownloadEvent,
            )>,
        >,
    >,
}

/// Wakes the browser's event loop for Servo's turn.
#[derive(Clone)]
struct Waker(Option<Arc<dyn Fn() + Send + Sync>>);

impl EventLoopWaker for Waker {
    fn clone_box(&self) -> Box<dyn EventLoopWaker> {
        Box::new(self.clone())
    }

    fn wake(&self) {
        if let Some(wake) = &self.0 {
            wake();
        }
    }
}

impl EngineState {
    /// Servo, made the first time a view needs it. Its network has no
    /// route of its own: each view is given its context's (`route`).
    fn servo(&self, context: &NetContext) -> std::cell::Ref<'_, Servo> {
        if self.servo.borrow().is_none() {
            // No proxy of Servo's own: each view is given its route
            // (`route`), and a request of none is refused.
            let preferences = Preferences {
                // WebRTC would send UDP from the computer's own address,
                // around the proxy: off, whatever Servo's defaults become.
                dom_webrtc_enabled: false,
                dom_webrtc_transceiver_enabled: false,
                // Where the device is, when a site is allowed to ask
                // (`geolocation`: the system's location service).
                dom_geolocation_enabled: true,
                ..Preferences::default()
            };
            // What sites keep - cookies, storage, caches - lives in the
            // profile's folder for the engine, as WebView2's does.
            let config_dir = context.data_dir.join("servo");
            if let Err(err) = std::fs::create_dir_all(&config_dir) {
                tracing::warn!(%err, "the engine's folder of the profile cannot be made");
            }
            let opts = servo::Opts {
                config_dir: Some(config_dir),
                // A page that brings its engine down gets a page saying so,
                // not the end of the browser.
                hard_fail: false,
                ..Default::default()
            };
            // Extensions' files at chrome-extension://<id>/ (agent B's
            // handler), for the extensions the browser keeps enabled.
            let mut protocols = servo::protocol_handler::ProtocolRegistry::default();
            if let Err(err) = protocols.register(
                crate::extension_scheme::SCHEME,
                crate::extension_scheme::ExtensionScheme(self.extensions.clone()),
            ) {
                tracing::error!(?err, "extensions' pages cannot be served");
            }
            let servo = ServoBuilder::default()
                .protocol_registry(protocols)
                .opts(opts)
                .preferences(preferences)
                .event_loop_waker(Box::new(Waker(self.wake.borrow().clone())))
                .build();
            // Servo's own log, to the console, for whoever looks into the
            // engine (RUST_LOG says how much).
            if std::env::var_os("VELOCITY_SERVO_LOG").is_some() {
                servo.setup_logging();
            }
            *self.servo.borrow_mut() = Some(servo);
            // Downloads, before the first navigation can give one.
            let (events, received) = std::sync::mpsc::channel();
            let wake = self.wake.borrow().clone();
            // PDFs' pages are drawn off this thread, and handed out here.
            if let Some(wake) = &wake {
                crate::pdf::set_wake(wake.clone());
            }
            // The responses extensions' `webRequest` listeners hear of.
            let seen_wake = wake.clone();
            let seen_to = self.responses.clone();
            if !net::velocity_responses::set_observer(move |seen| {
                if seen_to.send(seen).is_ok() {
                    if let Some(wake) = &seen_wake {
                        wake();
                    }
                }
            }) {
                tracing::error!("Servo's response observer was taken already");
            }
            let downloads = crate::downloads::Downloads::install(events, move || {
                if let Some(wake) = &wake {
                    wake();
                }
            });
            if downloads.is_none() {
                tracing::error!("Servo's downloads were taken already: none are saved");
            }
            *self.downloads.borrow_mut() = downloads;
            *self.download_events.borrow_mut() = Some(received);
        }
        std::cell::Ref::map(self.servo.borrow(), |servo| {
            servo.as_ref().expect("made above")
        })
    }

    fn surface(&self, parent: &Parent<'_>) -> Result<Rc<Surface>> {
        let id = parent.window.id();
        if let Some(surface) = self.surfaces.borrow().get(&id) {
            return Ok(surface.clone());
        }
        #[cfg(not(windows))]
        {
            // The development shell's GTK window must not paint over what
            // Servo draws into it; its container of wry's views stays empty.
            use gtk::prelude::WidgetExt;
            use tao::platform::unix::WindowExtUnix;
            let window = parent.window.gtk_window();
            window.set_app_paintable(true);
            // Servo draws into the window's own X11 window, which GTK makes
            // only when the window is realized.
            window.realize();
            // The graphics driver looks the X11 window up on a connection
            // of its own: the server must have made it by then.
            window.display().sync();
            parent.fixed.set_visible(false);
        }
        let surface = Rc::new(Surface::new(parent.window).map_err(HostError::Platform)?);
        self.surfaces.borrow_mut().insert(id, surface.clone());
        Ok(surface)
    }

    fn core_of(&self, layer: &Rc<Layer>) -> Option<Rc<ViewCore>> {
        self.views
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|core| Rc::ptr_eq(&core.layer, layer))
    }

    /// Clears what sites keep in Servo: `kinds` of the browser's choice
    /// (saved passwords and form data are the browser's own, not Servo's).
    /// `done` runs once Servo has answered for the cookies.
    pub fn clear_data(&self, kinds: DataKinds, done: Done<()>) {
        let servo = self.servo.borrow();
        let Some(servo) = servo.as_ref() else {
            // No engine yet: nothing it keeps.
            return done(Ok(()));
        };
        let sites = servo.site_data_manager();
        if kinds.site_storage {
            let storage = StorageType::Local | StorageType::Session;
            let names: Vec<String> = sites
                .site_data(storage)
                .into_iter()
                .map(|site| site.name())
                .collect();
            let names: Vec<&str> = names.iter().map(String::as_str).collect();
            sites.clear_site_data(&names, storage);
        }
        if kinds.cache {
            servo.network_manager().clear_cache();
        }
        if kinds.cookies {
            sites.clear_cookies(Some(Box::new(move || done(Ok(())))));
        } else {
            done(Ok(()));
        }
    }

    /// The same, without waiting (the browser is closing).
    pub fn clear_data_now(&self, kinds: DataKinds) {
        self.clear_data(kinds, Box::new(|_| {}));
    }

    /// Is a private view still open?
    fn private_view_open(&self) -> bool {
        self.views
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .any(|core| core.private.get() && core.layer.webview.borrow().is_some())
    }

    /// Forgets the private session in Servo (cookies, storage, caches,
    /// logins, connections), when no private view is open any more.
    fn forget_private_now(&self) {
        if self.private_view_open() {
            return;
        }
        if let Some(servo) = self.servo.borrow().as_ref() {
            servo.site_data_manager().velocity_forget_private();
            tracing::info!("private browsing forgotten");
        }
        self.forget_private.set(false);
    }

    /// Closes a WebView on Servo's next turn.
    pub fn finish(&self, webview: servo::WebView) {
        self.finished.borrow_mut().push(webview);
        if let Some(wake) = self.wake.borrow().as_ref() {
            wake();
        }
    }

    /// Notes that the user just used the view of `layer` (a click, a key):
    /// a window its page opens right after is the user's doing.
    fn note_input(&self, layer: &Rc<Layer>) {
        if let Some(core) = self.core_of(layer) {
            core.last_input.set(Some(std::time::Instant::now()));
        }
    }

    /// Where the pointer is over the view of `layer`, in the view's logical
    /// pixels.
    pub fn pointer_in(&self, surface: &Surface, layer: &Layer) -> Option<(f64, f64)> {
        let input = self.input.borrow();
        let window = input.get(&surface.window)?;
        let (x, y) = local(surface, layer, window.x, window.y);
        let scale = surface.scale.get();
        Some((x / scale, y / scale))
    }

    /// Gives the keyboard focus of the window to the view of `layer`.
    pub fn focus_layer(&self, surface: &Surface, layer: &Rc<Layer>) {
        let mut input = self.input.borrow_mut();
        let window = input.entry(surface.window).or_default();
        let previous = window.focused.as_ref().and_then(Weak::upgrade);
        if previous
            .as_ref()
            .is_some_and(|previous| Rc::ptr_eq(previous, layer))
        {
            return;
        }
        // A popup of the browser's takes the keys and leaves the view it
        // was opened for its focus: a page's list or menu stays open for
        // the choice made in it.
        let popup = self
            .core_of(layer)
            .is_some_and(|core| matches!(core.kind, Kind::Ui { popup: true, .. }));
        // A popup already hidden keeps its focus: its document would take
        // the loss for the user clicking elsewhere and close the popup that
        // has just replaced it. A popup on screen loses it, and closes.
        let hidden_popup = previous.as_ref().is_some_and(|previous| {
            !previous.visible.get()
                && self
                    .core_of(previous)
                    .is_some_and(|core| matches!(core.kind, Kind::Ui { popup: true, .. }))
        });
        // An extension's window is told when it gets the focus and loses it,
        // as WebView2 tells it: a loss of it closes the window.
        let extension_window = |layer: &Rc<Layer>| {
            self.core_of(layer)
                .filter(|core| matches!(core.kind, Kind::Popup { .. }))
        };
        let lost = previous.as_ref().and_then(extension_window);
        let got = extension_window(layer);
        if !popup && !hidden_popup {
            if let Some(webview) = previous.and_then(|previous| previous.webview.borrow().clone()) {
                webview.set_focused(false);
            }
        }
        if let Some(webview) = layer.webview.borrow().clone() {
            webview.set_focused(true);
        }
        window.focused = Some(Rc::downgrade(layer));
        drop(input);
        if let Some(core) = lost {
            core.sink.send(ViewEvent::FocusLost);
        }
        if let Some(core) = got {
            core.sink.send(ViewEvent::Focused { by_browser: false });
        }
    }

    /// Makes a view: its picture in the window of `parent`, its bridge,
    /// and its WebView.
    #[allow(clippy::too_many_arguments)]
    fn make_view(
        self: &Rc<Self>,
        parent: &Parent<'_>,
        context: &NetContext,
        kind: Kind,
        bounds: Rect,
        visible: bool,
        first_url: Option<Url>,
        private: bool,
        sink: ViewSink,
        scripts: &[String],
    ) -> Result<Rc<ViewCore>> {
        let surface = self.surface(parent)?;
        let servo = self.servo(context);
        if context.name == velocity_browser::tabs::DEFAULT_CONTEXT {
            *self.default_route.borrow_mut() = Some(route(context));
        }
        self.build_view(
            &surface,
            &servo,
            (route(context), partition(context)),
            kind,
            bounds,
            visible,
            first_url,
            private,
            sink,
            scripts,
        )
    }

    /// Makes a view in `surface`'s window, on `route` and in `partition`
    /// (`make_view`, and an extension's background, which is in no window
    /// of its own).
    #[allow(clippy::too_many_arguments)]
    fn build_view(
        self: &Rc<Self>,
        surface: &Rc<Surface>,
        servo: &Servo,
        (way, network): (EngineRoute, Option<String>),
        kind: Kind,
        bounds: Rect,
        visible: bool,
        first_url: Option<Url>,
        private: bool,
        sink: ViewSink,
        scripts: &[String],
    ) -> Result<Rc<ViewCore>> {
        let layer = surface.add_layer(bounds, visible);
        let secret = bridge::new_secret();
        let user_content = Rc::new(UserContentManager::new(servo));
        user_content.add_script(Rc::new(UserScript::new(bridge::script(&secret), None)));
        user_content.add_script(Rc::new(UserScript::new(ICONS_SCRIPT.to_string(), None)));
        // A tab's top document: WebAuthn, which Servo has none of, over a
        // transport with the view's own secret.
        let transport_secret = (!matches!(kind, Kind::Ui { .. })).then(bridge::new_secret);
        if let (Some(secret), Kind::Content { .. }) = (&transport_secret, &kind) {
            user_content.add_script(Rc::new(UserScript::new(
                crate::webauthn::transport_script(secret),
                None,
            )));
            user_content.add_script(Rc::new(UserScript::new(
                velocity_browser::security::webauthn::PAGE_SCRIPT.to_string(),
                None,
            )));
            // Links marked `download`, which Servo does not save.
            user_content.add_script(Rc::new(UserScript::new(
                crate::download_links::transport_script(secret),
                None,
            )));
            user_content.add_script(Rc::new(UserScript::new(
                velocity_browser::downloads::DOWNLOAD_LINKS_SCRIPT.to_string(),
                None,
            )));
        }
        // Extensions' parts: a tab (its content scripts, or a page of an
        // extension's), an extension's window or background (`ext.rs`).
        if let Some(secret) = &transport_secret {
            user_content.add_script(Rc::new(UserScript::new(
                crate::ext::transport_script(secret),
                None,
            )));
            user_content.add_script(Rc::new(UserScript::new(
                velocity_browser::extensions::runtime::shared::API_SCRIPT.to_string(),
                None,
            )));
        }
        // The view's own, after the bridge they may speak through.
        for script in scripts {
            user_content.add_script(Rc::new(UserScript::new(script.clone(), None)));
        }
        let mut core = ViewCore::new(
            kind,
            layer.clone(),
            surface.clone(),
            sink,
            secret,
            Rc::downgrade(self),
        );
        if let Some(secret) = transport_secret {
            core.transport_secret = secret;
        }
        let core = Rc::new(core);
        // The first view of a new private session: whatever an earlier one
        // left (a page's last words as it closed, say) goes first.
        if private {
            if self.private_used.get() && !self.private_view_open() {
                servo.site_data_manager().velocity_forget_private();
            }
            self.private_used.set(true);
        }
        let picture: Rc<dyn RenderingContext> = layer.picture.clone();
        let locator = self
            .locator
            .get_or_init(|| crate::geolocation::Locator::new(Rc::downgrade(self)))
            .clone();
        let mut builder = WebViewBuilder::new(servo, picture)
            .delegate(core.clone())
            .geolocation_delegate(locator)
            .user_content_manager(user_content)
            .private(private)
            // A context of its own (a proxy's) keeps its cookies and storage
            // apart, as with WebView2 (engines/patches/servo, item 2).
            .network_partition(network)
            .hidpi_scale_factor(Scale::new(surface.scale.get() as f32));
        if let Some(url) = first_url {
            builder = builder.url(url);
        } else {
            core.first_blank.set(true);
        }
        let webview = builder.build();
        // Its way to the network, before its first request is sent (one
        // sent before would be refused, never sent around the proxy).
        apply_route(webview.id(), &way);
        core.private.set(private);
        if let Kind::Content { shared } = &core.kind {
            self.download_target(&core, &webview, shared);
        }
        // Every WebView starts with the focus: only the one given it keeps it.
        webview.set_focused(false);
        // A popup of the browser's stays shown to Servo (`ViewCore::
        // set_visible`).
        if !visible && !core.kind.is_browser_popup() {
            webview.hide();
        }
        *layer.webview.borrow_mut() = Some(webview);
        // Closed views' entries go as new ones come: the list holds the
        // views that are, not every view the run made.
        let mut views = self.views.borrow_mut();
        views.retain(|view| view.strong_count() > 0);
        views.push(Rc::downgrade(&core));
        drop(views);
        Ok(core)
    }

    /// Tells the extensions' host the responses the network layer saw, of
    /// the views that are tabs (`webRequest.onHeadersReceived`...).
    fn pass_responses(self: &Rc<Self>) {
        let installed = velocity_browser::extensions::runtime::shared::installed();
        net::velocity_responses::set_wanted(installed);
        let seen: Vec<_> = self.responses_received.try_iter().collect();
        if seen.is_empty() || !installed {
            return;
        }
        for each in seen {
            let Some(webview) = each.webview else {
                continue;
            };
            let Some(tab) = self.view_of(webview).and_then(|core| core.ext_tab.get()) else {
                continue;
            };
            let headers: Vec<(String, String)> = each
                .headers
                .iter()
                .filter_map(|(name, value)| {
                    Some((name.as_str().to_string(), value.to_str().ok()?.to_string()))
                })
                .collect();
            velocity_browser::extensions::runtime::shared::with(|host| {
                host.response_seen(tab, &each.url, &each.method, each.status, &headers)
            });
        }
    }

    /// Does what the extensions' host asked of the engine (`ext.rs`).
    fn pass_extension_work(self: &Rc<Self>) {
        use velocity_browser::extensions::runtime::messaging::Place;
        let mut work = std::mem::take(&mut *self.ext_asked.borrow_mut());
        if work.is_empty() {
            return;
        }
        let views: Vec<Rc<ViewCore>> = self
            .views
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        // Backgrounds: a view of the background's page, in no window of its
        // own (drawn in none), on the default context's route - known once a
        // view of it was made; until then, and without a window, it waits.
        let surface = self.surfaces.borrow().values().next().cloned();
        let way = self.default_route.borrow().clone();
        let mut waiting = Vec::new();
        for (extension, url) in work.start.drain(..) {
            if self.backgrounds.borrow().contains_key(&extension) {
                continue;
            }
            let (Some(surface), Some(way), Ok(address)) = (&surface, &way, Url::parse(&url)) else {
                waiting.push((extension, url));
                continue;
            };
            let servo = self.servo.borrow();
            let Some(servo) = servo.as_ref() else {
                waiting.push((extension, url));
                continue;
            };
            let made = self.build_view(
                surface,
                servo,
                (way.clone(), None),
                Kind::Popup {
                    extension: extension.clone(),
                },
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                false,
                Some(address),
                false,
                ViewSink::new(|_| {}),
                &[],
            );
            match made {
                Ok(core) => {
                    *core.ext_background.borrow_mut() = Some(extension.clone());
                    self.backgrounds.borrow_mut().insert(extension, core);
                }
                Err(err) => {
                    tracing::warn!(%err, %extension, "an extension's background cannot be made")
                }
            }
        }
        for extension in work.stop.drain(..) {
            if let Some(core) = self.backgrounds.borrow_mut().remove(&extension) {
                crate::views::close(&core);
            }
        }
        // Offscreen documents: a page of the extension's, as its background
        // is, but one of its pages like any other (it asks for its data and
        // is a part of its own).
        for (extension, url) in work.offscreen.drain(..) {
            if self.offscreens.borrow().contains_key(&extension) {
                continue;
            }
            let (Some(surface), Some(way), Ok(address)) = (&surface, &way, Url::parse(&url)) else {
                work.offscreen_later.push((extension, url));
                continue;
            };
            let servo = self.servo.borrow();
            let Some(servo) = servo.as_ref() else {
                work.offscreen_later.push((extension, url));
                continue;
            };
            let made = self.build_view(
                surface,
                servo,
                (way.clone(), None),
                Kind::Popup {
                    extension: extension.clone(),
                },
                Rect {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    height: 1.0,
                },
                false,
                Some(address),
                false,
                ViewSink::new(|_| {}),
                &[],
            );
            match made {
                Ok(core) => {
                    self.offscreens.borrow_mut().insert(extension, core);
                }
                Err(err) => {
                    tracing::warn!(%err, %extension, "an extension's offscreen document cannot be made")
                }
            }
        }
        for extension in work.offscreen_stop.drain(..) {
            if let Some(core) = self.offscreens.borrow_mut().remove(&extension) {
                crate::views::close(&core);
            }
        }
        // Messages, each to the view its part runs in.
        for (to, message) in work.deliver.drain(..) {
            tracing::debug!(
                to = ?to.place,
                kind = message.get("type").and_then(serde_json::Value::as_str).unwrap_or(""),
                "to an extension's part"
            );
            let core = match to.place {
                Place::Background => self.backgrounds.borrow().get(&to.extension).cloned(),
                _ => views
                    .iter()
                    .find(|core| core.ext_parts.borrow().contains(&to))
                    .cloned(),
            };
            let (Some(core), part) = (
                core,
                match to.place {
                    Place::ContentScript { .. } => crate::ext::content_part(&to.extension),
                    _ => crate::ext::PAGE_PART.to_string(),
                },
            ) else {
                continue;
            };
            if let Some(webview) = core.webview() {
                webview.evaluate_javascript(
                    crate::ext::deliver_script(&core.transport_secret, &part, &message),
                    |_| {},
                );
            }
        }
        // Content scripts, into a tab's top document.
        let language = shared::ui_language();
        for (tab, frame, address, injections) in work.inject.drain(..) {
            if frame != 0 {
                continue;
            }
            let Some(core) = views.iter().find(|core| core.ext_tab.get() == Some(tab)) else {
                continue;
            };
            let Some(webview) = core.webview() else {
                continue;
            };
            // The script itself runs only in the document at `address`
            // (`ext::content_script`): the view may show another by now.
            for (extension, injection) in injections {
                let found = shared::with(|host| {
                    host.runtime()
                        .extensions
                        .get(&extension)
                        .map(|ext| (ext.files_dir.clone(), shared::part_data(ext, &language)))
                })
                .flatten();
                let Some((files, mut data)) = found else {
                    continue;
                };
                data["incognito"] = serde_json::Value::Bool(core.private.get());
                let read = |paths: &[String]| -> Vec<String> {
                    paths
                        .iter()
                        .filter_map(|path| std::fs::read_to_string(files.join(path)).ok())
                        .collect()
                };
                let script = crate::ext::content_script(
                    &core.transport_secret,
                    &extension,
                    &address,
                    &data,
                    &injection,
                    &read(&injection.js),
                    &read(&injection.css),
                );
                webview.evaluate_javascript(script, |_| {});
                let endpoint = velocity_browser::extensions::runtime::messaging::Endpoint {
                    extension,
                    place: Place::ContentScript { tab, frame: 0 },
                };
                if !core.ext_parts.borrow().contains(&endpoint) {
                    core.ext_parts.borrow_mut().push(endpoint.clone());
                    shared::with(|host| host.part_started(endpoint));
                }
            }
        }
        // Code an extension asked to run in a tab: a function reports
        // through its channel there, files and style when they ran.
        for execution in work.execute.drain(..) {
            use velocity_browser::extensions::runtime::execute::Code;
            let token = execution.token;
            let core = views
                .iter()
                .find(|core| core.ext_tab.get() == Some(execution.tab));
            let Some(webview) = core.and_then(|core| core.webview()) else {
                work.executed
                    .push((token, Err(format!("No tab with id: {}.", execution.tab))));
                continue;
            };
            let Some(core) = core else {
                continue;
            };
            let asked = self.ext_asked.clone();
            let wake = self.waker();
            let report = move |result: std::result::Result<serde_json::Value, String>| {
                asked.borrow_mut().executed.push((token, result));
                wake();
            };
            match execution.code {
                Code::Function { source, args } => {
                    let script = crate::ext::function_script(
                        &core.transport_secret,
                        &execution.extension,
                        token,
                        &source,
                        &args,
                    );
                    // Only a script that did not run reports here.
                    webview.evaluate_javascript(script, move |result| {
                        if let Err(error) = result {
                            report(Err(format!("The function could not run: {error:?}")));
                        }
                    });
                }
                Code::Files(text) => webview.evaluate_javascript(text, move |result| {
                    report(
                        result
                            .map(|value| crate::bridge::to_json(&value))
                            .map_err(|error| format!("The script failed: {error:?}")),
                    )
                }),
                Code::Css { css, remove } => {
                    webview.evaluate_javascript(
                        crate::ext::css_script(&execution.extension, &css, remove),
                        move |result| {
                            report(result.map(|_| serde_json::Value::Null).map_err(|error| {
                                format!("The style could not be put in: {error:?}")
                            }))
                        },
                    )
                }
            }
        }
        if !work.executed.is_empty() {
            shared::with(|host| {
                for (token, result) in work.executed.drain(..) {
                    host.executed(token, result);
                }
            });
        }
        // What could not be done yet, for a later turn.
        if !waiting.is_empty() {
            self.ext_asked.borrow_mut().start.extend(waiting);
        }
        if !work.offscreen_later.is_empty() {
            self.ext_asked
                .borrow_mut()
                .offscreen
                .extend(std::mem::take(&mut work.offscreen_later));
        }
    }

    /// Wakes the browser's event loop for Servo's turn, from any thread.
    pub fn waker(&self) -> impl Fn() + Send + 'static + use<> {
        let wake = self.wake.borrow().clone();
        move || {
            if let Some(wake) = &wake {
                wake();
            }
        }
    }

    /// Where the downloads of a tab's `webview` go: its folder, and whether
    /// the user is asked where to save each.
    pub(crate) fn download_target(
        &self,
        core: &ViewCore,
        webview: &servo::WebView,
        shared: &ContentShared,
    ) {
        let target = (
            shared.download_dir.borrow().clone(),
            shared.ask_download_location.get(),
        );
        // Told again only when the settings changed.
        if core.download_target.borrow().as_ref() == Some(&target) {
            return;
        }
        if let Some(downloads) = self.downloads.borrow().as_ref() {
            downloads.set_target(
                webview.id(),
                Some(crate::downloads::Target {
                    dir: target.0.clone(),
                    private: core.private.get(),
                    ask: target.1,
                }),
            );
            *core.download_target.borrow_mut() = Some(target);
        }
    }

    /// Runs a step at Servo's next turn on the browser's thread, outside
    /// Servo's callbacks (`print::Defer`).
    pub(crate) fn deferrer(self: &Rc<Self>) -> crate::print::Defer {
        let engine = Rc::downgrade(self);
        let wake = self.waker();
        Rc::new(move |step: Box<dyn FnOnce()>| {
            let Some(engine) = engine.upgrade() else {
                return;
            };
            let mut step = Some(step);
            engine.waiting.borrow_mut().push(Box::new(move || {
                if let Some(step) = step.take() {
                    step();
                }
                true
            }));
            wake();
        })
    }

    /// The view showing `webview`, if it is still open.
    fn view_of(&self, webview: servo::WebViewId) -> Option<Rc<ViewCore>> {
        self.views
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|core| {
                core.layer
                    .webview
                    .borrow()
                    .as_ref()
                    .is_some_and(|shown| shown.id() == webview)
            })
    }

    /// Starts printing what the user chose a printer for, and tells the
    /// views how printing ended.
    fn pass_printing(self: &Rc<Self>) {
        let to_print: Vec<_> = self.to_print_received.try_iter().collect();
        for (id, output) in to_print {
            match self.view_of(id).and_then(|core| core.webview()) {
                Some(webview) => {
                    let ended =
                        crate::print::tell(self.later_events.clone(), self.waker(), id, None);
                    crate::print::start(webview, output, ended, self.deferrer());
                }
                None => tracing::debug!("the view to print is gone"),
            }
        }
        // Taken out while asked: an answer may add to them.
        let mut waiting = std::mem::take(&mut *self.waiting.borrow_mut());
        waiting.retain_mut(|ask| !ask());
        self.waiting.borrow_mut().extend(waiting);
        let events: Vec<_> = self.later_events_received.try_iter().collect();
        for (id, event) in events {
            match self.view_of(id) {
                Some(core) => core.sink.send(event),
                None => tracing::debug!("a view told of later is gone"),
            }
        }
    }

    /// Opens, in their tabs, the viewers of the PDFs they went to (`pdf`).
    fn open_pdfs(&self) {
        crate::pdf::answer_drawn();
        let opened = crate::pdf::take_opened();
        if opened.is_empty() {
            return;
        }
        let views: Vec<Rc<ViewCore>> = self
            .views
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for (id, address) in opened {
            let webview = views.iter().find_map(|core| {
                core.layer
                    .webview
                    .borrow()
                    .as_ref()
                    .filter(|webview| webview.id() == id)
                    .cloned()
            });
            match (webview, url::Url::parse(&address)) {
                (Some(webview), Ok(url)) => webview.load(url),
                _ => tracing::debug!("a PDF's tab is gone"),
            }
        }
    }

    /// Hands what the downloads told to the views they are of, and tells
    /// the downloads the tabs' settings when they changed (they change
    /// live).
    fn pass_downloads(&self) {
        self.open_pdfs();
        let events: Vec<_> = match self.download_events.borrow().as_ref() {
            Some(received) => received.try_iter().collect(),
            None => return,
        };
        let views: Vec<Rc<ViewCore>> = self
            .views
            .borrow()
            .iter()
            .filter_map(Weak::upgrade)
            .collect();
        for (id, event) in events {
            let core = views.iter().find(|core| {
                core.layer
                    .webview
                    .borrow()
                    .as_ref()
                    .is_some_and(|webview| webview.id() == id)
            });
            match core {
                Some(core) => {
                    let started = matches!(event, DownloadEvent::Started { .. });
                    core.sink.send(ViewEvent::Download(event));
                    // The navigation that became the download got an empty
                    // answer, and Servo says nothing of its end: it ends here,
                    // as WebView2 ends one that turned into a download.
                    if let (true, Kind::Content { shared }) = (started, &core.kind) {
                        core.sink.send(ViewEvent::NavResult {
                            url: shared.current_url.borrow().clone(),
                            success: false,
                            error_status: velocity_browser::navigation::errors::web_error_status::OPERATION_CANCELED,
                            http_status: 0,
                            superseded: false,
                            engine_error_page: false,
                        });
                    }
                }
                None => tracing::debug!("a download's view is gone"),
            }
        }
        for core in &views {
            if let (Kind::Content { shared }, Some(webview)) =
                (&core.kind, core.layer.webview.borrow().as_ref())
            {
                self.download_target(core, webview, shared);
            }
        }
    }

    fn window_event(&self, id: WindowId, event: &WindowEvent<'_>) {
        let Some(surface) = self.surfaces.borrow().get(&id).cloned() else {
            return;
        };
        match event {
            WindowEvent::Resized(size) => {
                surface.resize(*size, surface.scale.get());
                surface.compose();
            }
            WindowEvent::ScaleFactorChanged {
                scale_factor,
                new_inner_size,
            } => {
                surface.resize(**new_inner_size, *scale_factor);
                for layer in surface.layers() {
                    if let Some(webview) = layer.webview.borrow().as_ref() {
                        webview.set_hidpi_scale_factor(Scale::new(*scale_factor as f32));
                    }
                }
                surface.compose();
            }
            WindowEvent::Destroyed => {
                surface.set_gone();
                self.surfaces.borrow_mut().remove(&id);
                self.input.borrow_mut().remove(&id);
            }
            WindowEvent::ModifiersChanged(modifiers) => {
                self.input.borrow_mut().entry(id).or_default().modifiers = *modifiers;
            }
            WindowEvent::Focused(focused) => {
                let layer = self
                    .input
                    .borrow()
                    .get(&id)
                    .and_then(|input| input.focused.as_ref().and_then(Weak::upgrade));
                if let Some(webview) = layer.and_then(|layer| layer.webview.borrow().clone()) {
                    webview.set_focused(*focused);
                }
            }
            WindowEvent::CursorMoved { position, .. } => {
                let target = {
                    let mut input = self.input.borrow_mut();
                    let window = input.entry(id).or_default();
                    window.x = position.x;
                    window.y = position.y;
                    window.captured.as_ref().and_then(Weak::upgrade)
                }
                .or_else(|| surface.layer_at(position.x, position.y));
                if let Some(layer) = target {
                    let (x, y) = local(&surface, &layer, position.x, position.y);
                    send(&layer, input::mouse_move(x, y));
                }
            }
            WindowEvent::MouseInput { state, button, .. } => {
                let (x, y, captured) = {
                    let input = self.input.borrow();
                    let window = input.get(&id);
                    (
                        window.map_or(0.0, |w| w.x),
                        window.map_or(0.0, |w| w.y),
                        window.and_then(|w| w.captured.as_ref().and_then(Weak::upgrade)),
                    )
                };
                let target = match state {
                    ElementState::Pressed => surface.layer_at(x, y),
                    _ => captured.or_else(|| surface.layer_at(x, y)),
                };
                let Some(layer) = target else {
                    return;
                };
                if *state == ElementState::Pressed {
                    self.note_input(&layer);
                    self.input.borrow_mut().entry(id).or_default().captured =
                        Some(Rc::downgrade(&layer));
                    let had_focus = self.input.borrow().get(&id).is_some_and(|w| {
                        w.focused
                            .as_ref()
                            .and_then(Weak::upgrade)
                            .is_some_and(|focused| Rc::ptr_eq(&focused, &layer))
                    });
                    self.focus_layer(&surface, &layer);
                    if !had_focus {
                        if let Some(core) = self.core_of(&layer) {
                            if let Kind::Content { .. } = core.kind {
                                core.sink.send(ViewEvent::Focused { by_browser: false });
                            }
                        }
                    }
                } else {
                    self.input.borrow_mut().entry(id).or_default().captured = None;
                }
                let (lx, ly) = local(&surface, &layer, x, y);
                if let Some(event) = input::mouse_button(*state, *button, lx, ly) {
                    send(&layer, event);
                }
            }
            WindowEvent::MouseWheel { delta, .. } => {
                let (x, y) = {
                    let input = self.input.borrow();
                    input.get(&id).map_or((0.0, 0.0), |w| (w.x, w.y))
                };
                if let Some(layer) = surface.layer_at(x, y) {
                    let (lx, ly) = local(&surface, &layer, x, y);
                    if let Some(event) = input::wheel(*delta, lx, ly) {
                        send(&layer, event);
                    }
                }
            }
            WindowEvent::KeyboardInput { event, .. } => {
                let (focused, modifiers) = {
                    let input = self.input.borrow();
                    let window = input.get(&id);
                    (
                        window.and_then(|w| w.focused.as_ref().and_then(Weak::upgrade)),
                        window.map(|w| w.modifiers).unwrap_or_default(),
                    )
                };
                tracing::trace!(key = ?event.physical_key, ?modifiers, has_focus = focused.is_some(), "key");
                let Some(layer) = focused else {
                    return;
                };
                // A tab's key that is a shortcut of the browser goes to the
                // browser, not to the page - as WebView2 hands it over. The
                // interface's documents report their own (`shortcuts`).
                if event.state == ElementState::Pressed {
                    if let Some(core) = self.core_of(&layer) {
                        if let Kind::Content { .. } = core.kind {
                            if let Some(stroke) = input::stroke(event, modifiers) {
                                if let Some(command) =
                                    velocity_browser::browser::shortcuts::resolve(stroke)
                                {
                                    core.sink.send(ViewEvent::Command(command));
                                    return;
                                }
                                // An extension's keyboard command.
                                if shared::key_command(stroke) {
                                    return;
                                }
                            }
                        }
                    }
                }
                if event.state == ElementState::Pressed {
                    self.note_input(&layer);
                }
                send(&layer, input::keyboard(event, modifiers));
            }
            WindowEvent::ReceivedImeText(text) => {
                let focused = self
                    .input
                    .borrow()
                    .get(&id)
                    .and_then(|w| w.focused.as_ref().and_then(Weak::upgrade));
                if let Some(layer) = focused {
                    send(
                        &layer,
                        InputEvent::Ime(ImeEvent::Composition(servo::CompositionEvent {
                            state: servo::CompositionState::End,
                            data: text.clone(),
                        })),
                    );
                }
            }
            _ => {}
        }
    }
}

/// A point of the window as a point of a view.
fn local(surface: &Surface, layer: &Layer, x: f64, y: f64) -> (f64, f64) {
    let rect = layer.physical_rect(surface.scale.get());
    (x - rect.origin.x as f64, y - rect.origin.y as f64)
}

fn send(layer: &Layer, event: InputEvent) {
    if let Some(webview) = layer.webview.borrow().as_ref() {
        webview.notify_input_event(event);
    }
}

/// The engine of an extension plan: Servo runs no Chrome extensions itself
/// (the browser's own runtime does, `extensions::runtime`).
pub fn no_engine_extensions(engine: Option<&EngineState>, context: &mut NetContext) {
    let Some(plan) = context.take_extension_plan() else {
        return;
    };
    let Some(engine) = engine else {
        return (plan.done)(velocity_browser::extensions::EngineReport {
            unavailable: Some("the engine is gone".into()),
            ..Default::default()
        });
    };
    // Their files, served at chrome-extension://.
    for wanted in &plan.wanted {
        let served = wanted
            .enabled
            .then(|| read_manifest(&wanted.path).map(|manifest| (manifest, wanted.path.clone())))
            .flatten();
        engine.extensions.set(&wanted.id, served);
    }
    // Servo runs no extensions of its own: the browser's runtime does
    // (docs/SERVO-EXTENSIONS.md), its host made at the first plan.
    if !shared::installed() {
        // `<profile>/webview/<context>`: the profile's folder two up.
        let profile = context.data_dir.parent().and_then(std::path::Path::parent);
        let Some(profile) = profile else {
            return (plan.done)(velocity_browser::extensions::EngineReport {
                unavailable: Some("no profile folder for the extensions' data".into()),
                ..Default::default()
            });
        };
        let io = crate::ext::Io {
            asked: engine.ext_asked.clone(),
            wake: Box::new(engine.waker()),
        };
        shared::install(Host::new(Box::new(io), profile.join("extension-data")));
    }
    let outcome = shared::with(|host| {
        // Private windows: no extension yet (there is no setting for it).
        let failed = host.sync(&plan.wanted, &|_| false);
        let running: Vec<String> = host.running().map(str::to_string).collect();
        (failed, running)
    });
    let Some((failed, running)) = outcome else {
        return (plan.done)(velocity_browser::extensions::EngineReport {
            unavailable: Some("the extensions' runtime is busy".into()),
            ..Default::default()
        });
    };
    for not in &failed {
        tracing::warn!(extension = %not.extension, reason = %not.reason, "an extension is not run");
    }
    // As WebView2 reports them: every extension of the plan the runtime
    // took (turned off, or held back until a restart, as not running).
    let present = plan
        .wanted
        .iter()
        .filter(|wanted| !failed.iter().any(|not| not.extension == wanted.id))
        .map(|wanted| (wanted.id.clone(), running.contains(&wanted.id)))
        .collect();
    (plan.done)(velocity_browser::extensions::EngineReport {
        present,
        refused: failed
            .into_iter()
            .map(|not| (not.extension, not.reason))
            .collect(),
        ..Default::default()
    });
}

/// An extension's manifest, as its folder has it (read as the browser
/// reads it: comments allowed).
fn read_manifest(folder: &std::path::Path) -> Option<serde_json::Map<String, serde_json::Value>> {
    let bytes = std::fs::read(folder.join("manifest.json"))
        .map_err(|err| tracing::warn!(%err, "an extension's manifest cannot be read"))
        .ok()?;
    match velocity_browser::extensions::manifest::Manifest::parse(&bytes) {
        Ok(manifest) => Some(manifest.document().clone()),
        Err(err) => {
            tracing::warn!(?err, "an extension's manifest cannot be used");
            None
        }
    }
}

/// Servo as the browser's engine.
pub struct ServoBackend(Rc<EngineState>);

impl ServoBackend {
    pub fn new() -> ServoBackend {
        let (later, later_received) = std::sync::mpsc::channel();
        let (responses, responses_received) = std::sync::mpsc::channel();
        let (later_events, later_events_received) = std::sync::mpsc::channel();
        let (to_print, to_print_received) = std::sync::mpsc::channel();
        ServoBackend(Rc::new(EngineState {
            servo: RefCell::new(None),
            wake: RefCell::new(None),
            surfaces: RefCell::new(HashMap::new()),
            views: RefCell::new(Vec::new()),
            input: RefCell::new(HashMap::new()),
            finished: RefCell::new(Vec::new()),
            private_used: Cell::new(false),
            forget_private: Cell::new(false),
            catchers: RefCell::new(Vec::new()),
            downloads: RefCell::new(None),
            download_events: RefCell::new(None),
            extensions: Default::default(),
            ext_asked: Default::default(),
            locator: Default::default(),
            backgrounds: RefCell::new(HashMap::new()),
            offscreens: RefCell::new(HashMap::new()),
            default_route: RefCell::new(None),
            later,
            later_received,
            responses,
            responses_received,
            later_events,
            later_events_received,
            to_print,
            to_print_received,
            waiting: RefCell::new(Vec::new()),
        }))
    }
}

impl Backend for ServoBackend {
    fn engine(&self) -> Engine {
        Engine::Servo
    }

    fn version(&self) -> Option<String> {
        Some(SERVO_VERSION.to_string())
    }

    fn create_ui_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &UiSpec,
        sink: ViewSink,
    ) -> Result<Box<dyn UiBackend>> {
        let url = format!("{}/{}", spec.flavor.origin(UI_PROTOCOL), spec.document);
        let url = Url::parse(&url).map_err(|err| HostError::Platform(err.to_string()))?;
        let core = self.0.make_view(
            parent,
            context,
            Kind::Ui {
                flavor: spec.flavor,
                popup: spec.rounded,
            },
            spec.bounds,
            spec.visible,
            Some(url),
            false,
            sink,
            &[],
        )?;
        // The extensions' plan waits for the context's first view, as with
        // the other engines: at start-up, the toolbar's.
        no_engine_extensions(Some(&self.0), context);
        let view = ServoUi(core);
        view.set_appearance(spec.appearance);
        Ok(Box::new(view))
    }

    fn create_extension_popup_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &ExtensionPopupSpec,
        extension: &str,
        sink: ViewSink,
    ) -> Result<Box<dyn PopupBackend>> {
        let url = Url::parse(&spec.url).map_err(|err| HostError::Platform(err.to_string()))?;
        let core = self.0.make_view(
            parent,
            context,
            Kind::Popup {
                extension: extension.to_string(),
            },
            spec.bounds,
            false,
            Some(url),
            false,
            sink,
            &[],
        )?;
        Ok(Box::new(ServoPopup(core)))
    }

    fn create_content_view(
        &self,
        parent: &Parent<'_>,
        context: &mut NetContext,
        spec: &ContentSpec,
        shared: Rc<ContentShared>,
        sink: ViewSink,
    ) -> Result<Box<dyn ContentBackend>> {
        // The first address is the browser's navigation, through its policy
        // like every other it makes; Servo takes it with the view (a load
        // asked for before the view's page exists is lost).
        let first_url = spec.url.as_deref().and_then(|url| {
            if !shared.on_navigation(&sink, url.to_string()) {
                return None;
            }
            Url::parse(url)
                .map_err(|err| tracing::warn!(%err, "an address Servo cannot load"))
                .ok()
        });
        // Saved passwords offered to its pages, and what they sign in with
        // saved (the page script speaks through the bridge's `window.ipc`).
        // And contact and address forms filled with what the browser keeps
        // (Servo has no form filling of its own), if the user has it on.
        let scripts: Vec<String> = [
            spec.settings
                .password_assist
                .then(|| velocity_browser::passwords::assist::page_script(!spec.private)),
            spec.settings
                .general_autofill
                .then(|| velocity_browser::autofill::page_script(!spec.private)),
        ]
        .into_iter()
        .flatten()
        .collect();
        let core = self.0.make_view(
            parent,
            context,
            Kind::Content { shared },
            spec.bounds,
            spec.visible,
            first_url,
            spec.private,
            sink,
            &scripts,
        )?;
        core.deny_notifications
            .set(spec.settings.block_notification_requests);
        // A private view's profile runs no extensions: the plan is for the
        // context's ordinary one.
        if !spec.private {
            no_engine_extensions(Some(&self.0), context);
        }
        let view = ServoContent(core);
        view.set_appearance(spec.settings.appearance);
        Ok(Box::new(view))
    }

    fn process_kinds(&self, _context: &NetContext) -> Vec<(u32, String)> {
        Vec::new()
    }

    fn url_flavor(&self) -> UrlFlavor {
        UrlFlavor::HttpsLocalhost
    }

    fn is_started(&self, _context: &NetContext) -> bool {
        self.0.servo.borrow().is_some()
    }

    fn forget_private(&self) {
        // On Servo's next turn, once the private views it was given are
        // let go of.
        self.0.forget_private.set(true);
        if let Some(wake) = self.0.wake.borrow().as_ref() {
            wake();
        }
    }

    fn start(&self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self.0.wake.borrow_mut() = Some(wake);
    }

    fn spin(&self) {
        // Servo calls back into the views while it spins; they only read it.
        if let Some(servo) = self.0.servo.borrow().as_ref() {
            servo.spin_event_loop();
        }
        self.0.pass_downloads();
        if let Some(locator) = self.0.locator.get() {
            locator.pass();
        }
        self.0.pass_extension_work();
        self.0.pass_responses();
        self.0.pass_printing();
        // What other threads have for views.
        let later: Vec<_> = self.0.later_received.try_iter().collect();
        if !later.is_empty() {
            let views: Vec<Rc<ViewCore>> = self
                .0
                .views
                .borrow()
                .iter()
                .filter_map(Weak::upgrade)
                .collect();
            for (id, script) in later {
                let webview = views
                    .iter()
                    .find_map(|core| core.layer.webview.borrow().clone().filter(|w| w.id() == id));
                if let Some(webview) = webview {
                    webview.evaluate_javascript(script, |_| {});
                }
            }
        }
        // What callbacks were done with is let go of here, outside them.
        let finished = std::mem::take(&mut *self.0.finished.borrow_mut());
        drop(finished);
        if self.0.forget_private.get() {
            self.0.forget_private_now();
        }
        // A window a page opened that never loaded an address of its own
        // (written into by its opener, say) goes after a while.
        const CATCH_FOR: std::time::Duration = std::time::Duration::from_secs(30);
        let stale: Vec<_> = {
            let mut catchers = self.0.catchers.borrow_mut();
            let (stale, kept) = std::mem::take(&mut *catchers)
                .into_iter()
                .partition(|(made, catcher)| made.elapsed() > CATCH_FOR || catcher.is_done());
            *catchers = kept;
            stale
        };
        for (_, catcher) in stale {
            catcher.close();
        }
    }

    fn window_event(&self, window: WindowId, event: &WindowEvent<'_>) {
        self.0.window_event(window, event);
    }

    fn redraw(&self, window: WindowId) {
        let surface = self.0.surfaces.borrow().get(&window).cloned();
        if let Some(surface) = surface {
            surface.compose();
        }
    }

    fn shut_down(&self) {
        // The views go first, then Servo: dropping it stops its threads and
        // waits for them.
        for core in self.0.views.borrow().iter().filter_map(Weak::upgrade) {
            core.layer.webview.borrow_mut().take();
        }
        // What the engine itself keeps views in goes now, while the process
        // is whole: an extension's background view kept here to the end
        // was dropped with the engine's thread-local at the process's exit,
        // and its pictures' last reference ended ANGLE's display there
        // (eglTerminate). Direct3D's software renderer (WARP) then asked
        // its threads, already gone, to flush - 0xC000000D in ntdll, the
        // browser ended as crashed (Windows, CI dump of the self-test).
        let backgrounds = std::mem::take(&mut *self.0.backgrounds.borrow_mut());
        let backgrounds = (
            backgrounds,
            std::mem::take(&mut *self.0.offscreens.borrow_mut()),
        );
        let catchers = std::mem::take(&mut *self.0.catchers.borrow_mut());
        let finished = std::mem::take(&mut *self.0.finished.borrow_mut());
        drop((backgrounds, catchers, finished));
        self.0.surfaces.borrow_mut().clear();
        let servo = self.0.servo.borrow_mut().take();
        let stopping = std::time::Instant::now();
        drop(servo);
        tracing::info!(ms = stopping.elapsed().as_millis() as u64, "Servo stopped");
        // Whatever graphics are still held through the engine are left to
        // the system: nothing of it is torn down by the thread-local's
        // destructor while the process ends.
        std::mem::forget(Rc::clone(&self.0));
    }
}

/// The way a view of `context` reaches the network: through the context's
/// gateway (Velocity's proxy, which takes it where the user's settings
/// say), directly when it has none, and not at all where the settings name
/// the system's proxy or a PAC script, which Servo cannot apply (connecting
/// directly would go around the proxy the user chose).
fn route(context: &NetContext) -> EngineRoute {
    let way = context.network.engine_route();
    if way == EngineRoute::Refused {
        tracing::error!(
            context = %context.name,
            "the system's proxy and PAC scripts are not applied on Servo: its pages get no connection"
        );
    }
    way
}

/// Gives the view `webview` its way to the network.
pub(crate) fn apply_route(webview: servo::WebViewId, way: &EngineRoute) {
    match way {
        EngineRoute::Direct => net::velocity_routes::set_route(webview, None),
        EngineRoute::Proxy(proxy) => net::velocity_routes::set_route(webview, Some(proxy.clone())),
        EngineRoute::Refused => net::velocity_routes::refuse_route(webview),
    }
}

/// The network partition of a view of `context`: none for the default
/// context's (the profile's own cookies and storage), and for another the
/// name of its folder, as WebView2 keeps its data (letters, digits and
/// dashes: a name Servo takes for a partition).
fn partition(context: &NetContext) -> Option<String> {
    if context.name == velocity_browser::tabs::DEFAULT_CONTEXT {
        return None;
    }
    context
        .data_dir
        .file_name()
        .and_then(|name| name.to_str())
        .map(str::to_owned)
}
