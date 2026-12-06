//! The browser's views, made by Servo.
//!
//! Each view is a Servo WebView drawing into its own picture of the window
//! (`surface::Layer`); what Servo reports of it becomes the browser's
//! `ViewEvent`s, its navigations go through the browser's policy, and its
//! documents talk to the browser through the bridge (`bridge`). What Servo
//! cannot do yet is answered so - `false`, `None`, an error - as the
//! interface (`velocity_browser::webview::host`) asks.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::{Rc, Weak};

use servo::{
    EmbedderControl, InputEvent, LoadStatus, MouseButton, MouseButtonAction, MouseButtonEvent,
    NavigationRequest, SimpleDialog, Theme, WebView, WebViewDelegate, WebViewPoint,
};
use url::Url;
use velocity_browser::{
    browser::layout::Rect,
    navigation::internal::{OriginKind, UrlFlavor, classify_origin},
    webview::{
        events::ViewEvent,
        host::{
            Appearance, ContentBackend, ContentShared, Cookie, DataKinds, Done, DownloadAction,
            NetContext, Parent, PopupBackend, StoredCookie, UiBackend, ViewSink,
        },
    },
};

use crate::backend::EngineState;
use crate::bridge;
use crate::surface::{Layer, Surface};
use velocity_browser::extensions::runtime::messaging::{Endpoint, Place};
use velocity_browser::extensions::runtime::shared;
use velocity_browser::extensions::runtime::web_navigation::Step;

/// What a view is, for what it lets through.
pub enum Kind {
    /// The browser's interface: only its own documents. `popup`: a popup
    /// over the window (a menu, a list), which takes the keys but leaves the
    /// view it was opened for its focus, as a system popup does.
    Ui { flavor: UrlFlavor, popup: bool },
    /// A tab: the navigation policy and the tab's shared state.
    Content { shared: Rc<ContentShared> },
    /// An extension's window: pages of that extension only.
    Popup { extension: String },
}

impl Kind {
    /// A popup of the browser's own (menus, the address bar's list).
    pub fn is_browser_popup(&self) -> bool {
        matches!(self, Kind::Ui { popup: true, .. })
    }
}

/// One view: what Servo's callbacks and the browser's calls share.
pub struct ViewCore {
    pub kind: Kind,
    pub layer: Rc<Layer>,
    pub surface: Rc<Surface>,
    pub sink: ViewSink,
    /// The bridge's secret of this view (`bridge`).
    pub secret: String,
    /// What Servo last said of the view's history.
    history: Cell<(bool, bool)>,
    /// A view of a private window.
    pub private: Cell<bool>,
    /// The browser's tab the view shows (a tab's view), for the extensions'
    /// host.
    pub ext_tab: Cell<Option<u64>>,
    /// The address the tab's last document gave when it started (its
    /// bridge's word), without the fragment.
    ext_document: RefCell<String>,
    /// The extension whose background the view is.
    pub ext_background: RefCell<Option<String>>,
    /// The parts of extensions running in the view's document.
    pub ext_parts: RefCell<Vec<Endpoint>>,
    /// The secret of the transports of a tab's top document (WebAuthn,
    /// links marked `download`): what comes without it is not theirs.
    pub transport_secret: String,
    /// What its page asked for (camera, location...), until answered.
    permissions: crate::permissions::Pending,
    /// Requests to show notifications are refused without asking (the
    /// browser's setting).
    pub deny_notifications: Cell<bool>,
    /// The download folder and "ask where to save" last told for the view.
    pub download_target: RefCell<Option<(PathBuf, bool)>>,
    /// The filter's refusals while a document of the view is on its way,
    /// told once Servo says it started loading.
    held_blocked: RefCell<Option<Vec<String>>>,
    /// A frame came while the view was not shown: painted when it is.
    unpainted: Cell<bool>,
    /// Its page is in its own (HTML) fullscreen, as Servo last said.
    fullscreen: Cell<bool>,
    /// When the user last clicked or typed in the view's document, until
    /// a window it opens uses that up or another document is loaded.
    pub last_input: Cell<Option<std::time::Instant>>,
    /// The load in progress failed: Servo shows the browser's failure page
    /// (`neterror`), and the load is not to be reported as a success.
    failed: Cell<bool>,
    /// Page menus waiting for the browser's answer, by request.
    menus: RefCell<HashMap<u64, servo::ContextMenu>>,
    /// `<select>` pickers waiting for the browser's answer, by request.
    selects: RefCell<HashMap<u64, servo::SelectElement>>,
    /// Pages' dialogs waiting for the user's answer, by request.
    dialogs: RefCell<HashMap<u64, SimpleDialog>>,
    next_request: Cell<u64>,
    /// Made without an address, the view is loading Servo's empty first
    /// document until it says that document is done; a load asked for
    /// before then is dropped by Servo, so it waits here and goes then.
    pub first_blank: Cell<bool>,
    waiting_load: RefCell<Option<Url>>,
    pub engine: Weak<EngineState>,
}

impl ViewCore {
    pub fn new(
        kind: Kind,
        layer: Rc<Layer>,
        surface: Rc<Surface>,
        sink: ViewSink,
        secret: String,
        engine: Weak<EngineState>,
    ) -> ViewCore {
        ViewCore {
            kind,
            layer,
            surface,
            sink,
            secret,
            transport_secret: bridge::new_secret(),
            ext_tab: Cell::new(None),
            ext_document: RefCell::new(String::new()),
            ext_background: RefCell::new(None),
            ext_parts: RefCell::new(Vec::new()),
            history: Cell::new((false, false)),
            failed: Cell::new(false),
            private: Cell::new(false),
            permissions: crate::permissions::Pending::default(),
            deny_notifications: Cell::new(false),
            download_target: RefCell::new(None),
            held_blocked: RefCell::new(None),
            unpainted: Cell::new(false),
            fullscreen: Cell::new(false),
            last_input: Cell::new(None),
            menus: RefCell::new(HashMap::new()),
            selects: RefCell::new(HashMap::new()),
            dialogs: RefCell::new(HashMap::new()),
            next_request: Cell::new(0),
            first_blank: Cell::new(false),
            waiting_load: RefCell::new(None),
            engine,
        }
    }

    pub fn webview(&self) -> Option<WebView> {
        self.layer.webview.borrow().clone()
    }

    fn url(&self) -> String {
        self.webview()
            .and_then(|webview| webview.url())
            .map(String::from)
            .unwrap_or_default()
    }

    fn load_url(&self, url: &str) {
        let Some(webview) = self.webview() else {
            return;
        };
        // The tab's download settings reach the downloads before its page
        // is asked for: changed just before (the folder, say), they would
        // otherwise be told on the next turn, after a quick server's answer
        // had already been saved where they said before.
        if let (Kind::Content { shared }, Some(engine)) = (&self.kind, self.engine.upgrade()) {
            engine.download_target(self, &webview, shared);
        }
        match Url::parse(url) {
            Ok(url) if self.first_blank.get() => *self.waiting_load.borrow_mut() = Some(url),
            Ok(url) => webview.load(url),
            Err(err) => tracing::warn!(%err, "an address Servo cannot load"),
        }
    }

    /// Whether what Servo tells is of the empty first document of a view
    /// made without an address: the browser hears nothing of it. Once that
    /// document is done, the load that waited for it goes.
    fn of_first_blank(&self, webview: &WebView, status: Option<LoadStatus>) -> bool {
        if !self.first_blank.get() {
            return false;
        }
        if matches!(status, Some(LoadStatus::Complete | LoadStatus::Stopped)) {
            self.first_blank.set(false);
            if let Some(url) = self.waiting_load.borrow_mut().take() {
                tracing::debug!("a load waited for the view's first document");
                webview.load(url);
            }
        }
        true
    }

    fn eval(&self, script: &str) {
        if let Some(webview) = self.webview() {
            webview.evaluate_javascript(script, |result| {
                if let Err(err) = result {
                    tracing::debug!(?err, "a script in a view failed");
                }
            });
        }
    }

    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) -> bool {
        let Some(webview) = self.webview() else {
            return false;
        };
        webview.evaluate_javascript(script, move |result| {
            done(match result {
                Ok(value) => bridge::to_json(&value).to_string(),
                Err(err) => {
                    tracing::debug!(?err, "a script in a view failed");
                    "null".into()
                }
            })
        });
        true
    }

    fn set_bounds(&self, bounds: Rect) {
        self.layer.bounds.set(bounds);
        // Servo resizes the view's picture itself, and lays the page out
        // again for it - only when the picture is not that size already.
        let size = self.layer.picture_size(self.surface.scale.get());
        match self.webview() {
            Some(webview) => webview.resize(size),
            None => servo::RenderingContext::resize(&*self.layer.picture, size),
        }
        self.surface.compose();
    }

    fn set_visible(&self, visible: bool) {
        self.layer.visible.set(visible);
        if let Some(webview) = self.webview() {
            tracing::debug!(
                view = ?webview.id(),
                visible,
                unpainted = self.unpainted.get(),
                "view shown or hidden"
            );
            if visible {
                webview.show();
                if self.surface.alive() && self.unpainted.replace(false) {
                    webview.paint();
                }
            } else if !self.kind.is_browser_popup() {
                webview.hide();
                webview.set_focused(false);
            }
            // A popup of the browser's stays shown to Servo when it is not
            // on screen: Servo slows a hidden page's timers down to about a
            // second, and the popup's document is told what to show while
            // it is hidden - its field would take the focus a second late,
            // and what is typed meanwhile would be lost. Nor does it lose
            // its focus: its document would take the loss for a click
            // elsewhere and close the popup the browser shows next.
        }
        self.surface.compose();
    }

    fn focus(&self) {
        if let Some(engine) = self.engine.upgrade() {
            engine.focus_layer(&self.surface, &self.layer);
        }
    }

    fn raise(&self) {
        self.surface.raise(&self.layer);
        self.surface.compose();
    }

    fn set_appearance(&self, appearance: Appearance) {
        if let Some(webview) = self.webview() {
            webview.notify_theme_change(if appearance.dark {
                Theme::Dark
            } else {
                Theme::Light
            });
        }
    }

    /// A click of `button` at a point of the page, in CSS pixels.
    /// The browser takes the view to another document: the user's click or
    /// key in this one lets the next one open no window. (Servo says that a
    /// load started only after the new document's scripts may have run.)
    /// Carries out a WebAuthn ceremony its page asked for, in a thread of
    /// its own (the system's window waits for the user), and answers it
    /// into the page.
    fn webauthn(&self, request: crate::webauthn::Request) {
        let (Kind::Content { .. }, Some(webview), Some(engine)) =
            (&self.kind, self.webview(), self.engine.upgrade())
        else {
            return;
        };
        let Ok(origin) = Url::parse(&request.page) else {
            return;
        };
        let (secret, private, window) = (
            self.transport_secret.clone(),
            self.private.get(),
            self.surface.native,
        );
        let deliver = engine.later.clone();
        let wake = engine.waker();
        let id = webview.id();
        let spawned = std::thread::Builder::new()
            .name("webauthn".into())
            .spawn(move || {
                let answer = crate::webauthn::carry_out(&request, &origin, private, window);
                let script = crate::webauthn::answer_script(&secret, request.id, &answer);
                if deliver.send((id, script)).is_ok() {
                    wake();
                }
            });
        if let Err(err) = spawned {
            tracing::warn!(%err, "a WebAuthn ceremony could not be started");
        }
    }

    /// A page of an extension's asks for its data: the extension's part it
    /// is - its background, or a page of its own - starts, and gets it.
    fn ext_setup(&self, said: &crate::ext::Said) -> Option<serde_json::Value> {
        let extension = velocity_browser::extensions::id::extension_of_url(&said.page)?.to_string();
        // The page must be what the view shows.
        let shown = self.webview()?.url()?;
        if velocity_browser::extensions::id::extension_of_url(shown.as_str())
            != Some(extension.as_str())
        {
            return None;
        }
        let place = if self.ext_background.borrow().as_deref() == Some(extension.as_str()) {
            Place::Background
        } else {
            Place::Page(next_page_number())
        };
        let endpoint = Endpoint {
            extension: extension.clone(),
            place,
        };
        let language = shared::ui_language();
        let data = shared::with(|host| {
            let data = host
                .runtime()
                .extensions
                .get(&extension)
                .map(|ext| shared::part_data(ext, &language))?;
            host.part_started(endpoint.clone());
            // Its `currentWindow`: the window of its tab, or of the tab whose
            // button opened the window it is in.
            let tab = match &self.kind {
                Kind::Content { .. } => self.ext_tab.get(),
                Kind::Popup { extension } => host.popup_tab(extension),
                Kind::Ui { .. } => None,
            };
            if let Some(tab) = tab {
                host.page_in_tab(endpoint.clone(), tab);
            }
            Some(data)
        })??;
        self.ext_parts.borrow_mut().push(endpoint);
        Some(data)
    }

    /// A part's message to its extension, as the part its channel is.
    fn ext_message(&self, said: crate::ext::Said) {
        let endpoint = {
            let parts = self.ext_parts.borrow();
            if said.part == crate::ext::PAGE_PART {
                parts
                    .iter()
                    .find(|part| matches!(part.place, Place::Background | Place::Page(_)))
                    .cloned()
            } else {
                parts
                    .iter()
                    .find(|part| {
                        matches!(part.place, Place::ContentScript { .. })
                            && crate::ext::content_part(&part.extension) == said.part
                    })
                    .cloned()
            }
        };
        // Content scripts the engine put into this document before it said
        // it started (the word that its parts before it are gone can come
        // after them): only the engine's scripts have the view's secret, so
        // the part is the one its channel names.
        let endpoint = endpoint.or_else(|| self.ext_late_content_part(&said.part));
        tracing::debug!(
            part = %said.part,
            kind = said.message.get("type").and_then(serde_json::Value::as_str).unwrap_or(""),
            method = said.message.get("method").and_then(serde_json::Value::as_str).unwrap_or(""),
            known = endpoint.is_some(),
            "an extension's part speaks"
        );
        let Some(endpoint) = endpoint else {
            return;
        };
        if let Some(out) = shared::with(|host| host.message(&endpoint, &said.page, &said.message)) {
            shared::for_browser(out);
        }
    }

    /// The content scripts of the extension `part` names, in this view's
    /// tab, started now.
    fn ext_late_content_part(&self, part: &str) -> Option<Endpoint> {
        let extension = part.strip_prefix("cs:")?;
        if !velocity_browser::extensions::id::is_valid_id(extension) {
            return None;
        }
        let tab = self.ext_tab.get()?;
        let endpoint = Endpoint {
            extension: extension.to_string(),
            place: Place::ContentScript { tab, frame: 0 },
        };
        let started = shared::with(|host| {
            host.part_started(endpoint.clone());
            host.runtime().is_running(&endpoint)
        })?;
        if !started {
            return None;
        }
        self.ext_parts.borrow_mut().push(endpoint.clone());
        Some(endpoint)
    }

    /// `webNavigation`: the tab's top document took `step` at `url`.
    fn ext_navigation(&self, step: &Step, url: &str) {
        if let Some(tab) = self.ext_tab.get() {
            shared::with(|host| host.navigation(tab, step, url));
        }
    }

    /// The view's document goes: its parts stop.
    pub fn ext_stop_parts(&self) {
        let parts = std::mem::take(&mut *self.ext_parts.borrow_mut());
        if parts.is_empty() {
            return;
        }
        shared::with(|host| {
            for part in &parts {
                host.part_stopped(part);
            }
        });
    }

    /// The filter refused `url` for the view's page.
    fn blocked(&self, url: String) {
        match self.held_blocked.borrow_mut().as_mut() {
            Some(held) => held.push(url),
            None => self.sink.send(ViewEvent::Blocked { url }),
        }
    }

    /// Tells what was held back of the filter's refusals.
    fn tell_blocked(&self) {
        let held = self.held_blocked.borrow_mut().take();
        for url in held.unwrap_or_default() {
            self.sink.send(ViewEvent::Blocked { url });
        }
    }

    fn leave_document(&self) {
        self.last_input.set(None);
    }

    fn click(&self, x: f64, y: f64, button: MouseButton) -> bool {
        let Some(webview) = self.webview() else {
            return false;
        };
        let point = WebViewPoint::Page(euclid::Point2D::new(x as f32, y as f32));
        // As the user's click.
        self.last_input.set(Some(std::time::Instant::now()));
        for action in [MouseButtonAction::Down, MouseButtonAction::Up] {
            webview.notify_input_event(InputEvent::MouseButton(MouseButtonEvent::new(
                action, button, point,
            )));
        }
        true
    }

    fn clear_data(&self, kinds: DataKinds, done: Done<()>) {
        match self.engine.upgrade() {
            Some(engine) => engine.clear_data(kinds, done),
            None => done(Err("the engine is gone".into())),
        }
    }

    fn clear_data_now(&self, kinds: DataKinds) {
        if let Some(engine) = self.engine.upgrade() {
            engine.clear_data_now(kinds);
        }
    }

    fn take_picture(&self, done: Done<Vec<u8>>) {
        let Some(webview) = self.webview() else {
            return done(Err("the view is gone".into()));
        };
        webview.take_screenshot(None, move |result| {
            done(result.map_err(|err| format!("{err:?}")).and_then(|image| {
                let mut png = std::io::Cursor::new(Vec::new());
                image
                    .write_to(&mut png, image::ImageFormat::Png)
                    .map_err(|err| err.to_string())?;
                Ok(png.into_inner())
            }))
        });
    }

    #[cfg(windows)]
    fn geometry(&self) -> Option<velocity_browser::webview::win::Geometry> {
        let rect = self.layer.physical_rect(self.surface.scale.get());
        let size = servo::RenderingContext::size(&*self.surface.context);
        Some((
            (
                rect.origin.x,
                rect.origin.y,
                rect.size.width,
                rect.size.height,
            ),
            (size.width as i32, size.height as i32),
        ))
    }

    /// A page's context menu: the browser shows its own menu, with Servo's
    /// entries in it, and answers through `select_context_menu_item`.
    fn context_menu(&self, webview: WebView, menu: servo::ContextMenu) {
        if !matches!(self.kind, Kind::Content { .. }) {
            return menu.dismiss();
        }
        let request = self.next_request.get() + 1;
        self.next_request.set(request);
        let items: Vec<velocity_browser::webview::events::ContextMenuItem> = menu
            .items()
            .iter()
            .enumerate()
            .filter_map(|(index, item)| engine_menu_item(index, item))
            .collect();
        let info = menu.element_info().clone();
        let flags = format!("{:?}", info.flags);
        let (x, y) = self
            .engine
            .upgrade()
            .and_then(|engine| engine.pointer_in(&self.surface, &self.layer))
            .unwrap_or_else(|| {
                let at = menu.position();
                let scale = self.surface.scale.get();
                (at.min.x as f64 / scale, at.min.y as f64 / scale)
            });
        let target = velocity_browser::browser::context_menu::ContextTarget {
            link_url: info.link_url.map(String::from),
            link_text: None,
            source_url: info.image_url.map(String::from),
            is_image: flags.contains("Image"),
            selection: None,
            choice_list: false,
            is_editable: info
                .flags
                .contains(servo::ContextMenuElementInformationFlags::EditableText),
        };
        self.menus.borrow_mut().insert(request, menu);
        let sink = self.sink.clone();
        let send = move |target| {
            sink.send(ViewEvent::ContextMenu {
                request,
                x,
                y,
                items,
                target,
            })
        };
        if flags.contains("Selection") {
            // What is selected, for the browser's "Search for ..." entry.
            webview.evaluate_javascript("String(getSelection())", move |result| {
                let mut target = target;
                if let Ok(servo::JSValue::String(text)) = result {
                    target.selection = Some(text).filter(|text| !text.trim().is_empty());
                }
                send(target);
            });
        } else {
            send(target);
        }
    }

    /// A `<select>`'s list: shown as the browser's page menu under the
    /// element, its options to choose from, the chosen ones checked.
    fn select_element(&self, select: servo::SelectElement) {
        if !matches!(self.kind, Kind::Content { .. }) {
            return select.submit();
        }
        let request = self.next_request.get() + 1;
        self.next_request.set(request);
        let chosen = select.selected_options();
        let option = |option: &servo::SelectElementOption| {
            Some(velocity_browser::webview::events::ContextMenuItem {
                id: i32::try_from(option.id).ok()?,
                name: "selectOption".into(),
                label: option.label.clone(),
                kind: "radio".into(),
                enabled: !option.is_disabled,
                checked: chosen.contains(&option.id),
                shortcut: String::new(),
            })
        };
        let separator = || velocity_browser::webview::events::ContextMenuItem {
            id: -1,
            name: String::new(),
            label: String::new(),
            kind: "separator".into(),
            enabled: true,
            checked: false,
            shortcut: String::new(),
        };
        let mut items = Vec::new();
        for entry in select.options() {
            match entry {
                servo::SelectElementOptionOrOptgroup::Option(one) => items.extend(option(one)),
                servo::SelectElementOptionOrOptgroup::Optgroup { options, .. } => {
                    items.push(separator());
                    items.extend(options.iter().filter_map(option));
                    items.push(separator());
                }
            }
        }
        let at = select.position();
        let scale = self.surface.scale.get();
        let (x, y) = (at.min.x as f64 / scale, at.max.y as f64 / scale);
        self.selects.borrow_mut().insert(request, select);
        self.sink.send(ViewEvent::ContextMenu {
            request,
            x,
            y,
            items,
            target: velocity_browser::browser::context_menu::ContextTarget {
                choice_list: true,
                ..Default::default()
            },
        });
    }

    /// A page's alert, confirm or prompt: the browser shows it over the tab
    /// and answers through `answer_dialog`. Only a tab's pages get one.
    fn page_dialog(&self, dialog: SimpleDialog) {
        if !matches!(self.kind, Kind::Content { .. }) {
            return match dialog {
                SimpleDialog::Alert(alert) => alert.confirm(),
                SimpleDialog::Confirm(confirm) => confirm.dismiss(),
                SimpleDialog::Prompt(prompt) => prompt.dismiss(),
            };
        }
        let request = self.next_request.get() + 1;
        self.next_request.set(request);
        let (kind, message, default_value) = match &dialog {
            SimpleDialog::Alert(alert) => ("alert", alert.message().to_string(), String::new()),
            SimpleDialog::Confirm(confirm) => {
                ("confirm", confirm.message().to_string(), String::new())
            }
            SimpleDialog::Prompt(prompt) => (
                "prompt",
                prompt.message().to_string(),
                prompt.current_value().to_string(),
            ),
        };
        self.dialogs.borrow_mut().insert(request, dialog);
        self.sink.send(ViewEvent::Dialog {
            request,
            kind: kind.into(),
            message,
            default_value,
        });
    }

    /// A page's `<input type=file>` asks for files: the system's "Open"
    /// dialog of the window, with the types the page accepts offered first.
    /// Cancelled, or with no dialog to show, the page gets no files.
    fn file_picker(&self, picker: servo::FilePicker) {
        let (Kind::Content { .. }, Some(engine)) = (&self.kind, self.engine.upgrade()) else {
            return picker.dismiss();
        };
        let accepted: Vec<&str> = picker
            .filter_patterns()
            .iter()
            .map(|pattern| pattern.0.as_str())
            .collect();
        let pattern = velocity_browser::app::shell::platform::open_dialog_pattern(&accepted);
        let multiple = picker.allow_select_multiple();
        let wake = engine.waker();
        let started = velocity_browser::app::shell::platform::pick_open_files(
            self.surface.native,
            pattern,
            multiple,
            move |picked| {
                let mut picker = picker;
                match picked {
                    Ok(Some(paths)) => {
                        picker.select(&paths);
                        picker.submit();
                    }
                    Ok(None) => picker.dismiss(),
                    Err(err) => {
                        tracing::warn!(%err, "the open dialog failed; the page gets no file");
                        picker.dismiss();
                    }
                }
                wake();
            },
        );
        match started {
            Ok(()) => self.sink.send(ViewEvent::FileDialogOpening),
            // The picker went with the closure: dropped, it told the page
            // that nothing was chosen.
            Err(err) => tracing::info!(%err, "no open dialog here; the page gets no file"),
        }
    }

    /// A page's `<input type=color>`: the system's color dialog of the
    /// window, starting at the input's color. Cancelled, or with no dialog
    /// to show, the input keeps its color.
    fn color_picker(&self, picker: servo::ColorPicker) {
        let (Kind::Content { .. }, Some(engine)) = (&self.kind, self.engine.upgrade()) else {
            return picker.submit();
        };
        let current = picker
            .current_color()
            .map(|color| (color.red, color.green, color.blue));
        let wake = engine.waker();
        let (deliver, page) = (engine.later.clone(), self.webview().map(|w| w.id()));
        let started = velocity_browser::app::shell::platform::pick_color(
            self.surface.native,
            current,
            move |picked| {
                let mut picker = picker;
                let chosen = match picked {
                    Ok(Some((red, green, blue))) => {
                        picker.select(Some(servo::RgbColor { red, green, blue }));
                        Some((red, green, blue))
                    }
                    Ok(None) => None,
                    Err(err) => {
                        tracing::warn!(%err, "the color dialog failed");
                        None
                    }
                };
                picker.submit();
                // Servo 0.8 sets the input's value without the "input" and
                // "change" events the user's choice fires (HTML, the color
                // well): told to the page here, once the value is there.
                if let (Some(color), Some(page)) = (chosen, page) {
                    let _ = deliver.send((page, color_chosen_script(color)));
                }
                wake();
            },
        );
        if let Err(err) = started {
            // The picker went with the closure: dropped, it answered with
            // the color the input had.
            tracing::info!(%err, "no color dialog here; the input keeps its color");
        }
    }

    /// The user's answer to a page's dialog.
    fn answer_dialog(&self, request: u64, ok: bool, value: Option<String>) {
        let Some(dialog) = self.dialogs.borrow_mut().remove(&request) else {
            return;
        };
        match dialog {
            SimpleDialog::Alert(alert) => alert.confirm(),
            SimpleDialog::Confirm(confirm) if ok => confirm.confirm(),
            SimpleDialog::Confirm(confirm) => confirm.dismiss(),
            SimpleDialog::Prompt(mut prompt) if ok => {
                prompt.set_current_value(value.as_deref().unwrap_or_default());
                prompt.confirm();
            }
            SimpleDialog::Prompt(prompt) => prompt.dismiss(),
        }
    }

    /// Answers a page menu: the entry of Servo's chosen, or none.
    fn answer_menu(&self, request: u64, item: Option<i32>) {
        tracing::debug!(request, ?item, "page menu answered");
        if let Some(mut select) = self.selects.borrow_mut().remove(&request) {
            if let Some(id) = item.and_then(|id| usize::try_from(id).ok()) {
                let chosen = if select.allow_select_multiple() {
                    let mut chosen = select.selected_options();
                    match chosen.iter().position(|one| *one == id) {
                        Some(at) => {
                            chosen.remove(at);
                        }
                        None => chosen.push(id),
                    }
                    chosen
                } else {
                    vec![id]
                };
                select.select(chosen);
            }
            return select.submit();
        }
        let Some(menu) = self.menus.borrow_mut().remove(&request) else {
            return;
        };
        let action = item
            .and_then(|index| menu.items().get(usize::try_from(index).ok()?))
            .and_then(|item| match item {
                servo::ContextMenuItem::Item {
                    action, enabled, ..
                } if *enabled => Some(*action),
                _ => None,
            });
        match action {
            Some(action) => menu.select(action),
            None => menu.dismiss(),
        }
    }

    /// Whether the navigation of the view's top document to `url` may go on.
    fn may_navigate(&self, url: &str) -> bool {
        match &self.kind {
            Kind::Ui { flavor, .. } => classify_origin(*flavor, url) == OriginKind::Ui,
            Kind::Content { shared } => shared.on_navigation(&self.sink, url.to_string()),
            Kind::Popup { extension } => {
                velocity_browser::extensions::id::extension_of_url(url) == Some(extension.as_str())
            }
        }
    }

    /// A message from the view's document, through the bridge.
    fn message(&self, message: bridge::Message) {
        // The sender must still be the document shown: the same origin as
        // the view's address now.
        let same_origin = match (Url::parse(&message.source_url), Url::parse(&self.url())) {
            (Ok(source), Ok(shown)) => source.origin() == shown.origin(),
            _ => false,
        };
        if !same_origin {
            if let Kind::Content { shared } = &self.kind {
                shared
                    .rejected_messages
                    .set(shared.rejected_messages.get() + 1);
            }
            return;
        }
        match &self.kind {
            Kind::Content { shared } => {
                shared.deliver_message(&self.sink, message.source_url, message.body)
            }
            Kind::Ui { flavor, .. } => {
                if classify_origin(*flavor, &message.source_url) == OriginKind::Ui
                    && message.body.len() <= velocity_browser::security::ipc::MAX_MESSAGE_BYTES
                {
                    self.sink.send(ViewEvent::Ipc {
                        source_url: message.source_url,
                        body: message.body,
                    });
                }
            }
            Kind::Popup { extension } => {
                if message.body.len() <= velocity_browser::security::ipc::MAX_MESSAGE_BYTES
                    && velocity_browser::extensions::id::extension_of_url(&message.source_url)
                        == Some(extension.as_str())
                {
                    self.sink.send(ViewEvent::Ipc {
                        source_url: message.source_url,
                        body: message.body,
                    });
                }
            }
        }
    }
}

impl WebViewDelegate for ViewCore {
    fn notify_new_frame_ready(&self, webview: WebView) {
        // A view not shown is painted when it is shown again, not for each
        // of its frames meanwhile (a background tab's animation would keep
        // the graphics busy for nothing).
        if !self.layer.visible.get() {
            if !self.unpainted.replace(true) {
                tracing::debug!(view = ?webview.id(), "a frame of a hidden view is kept for later");
            }
            return;
        }
        // Its window is gone: a picture for it is drawn nowhere.
        if !self.surface.alive() {
            return;
        }
        webview.paint();
        self.surface.compose();
    }

    fn notify_url_changed(&self, webview: WebView, url: Url) {
        if self.of_first_blank(&webview, None) {
            return;
        }
        if let Kind::Content { shared } = &self.kind {
            let url = String::from(url);
            *shared.current_url.borrow_mut() = url.clone();
            self.sink.send(ViewEvent::UrlChanged { url });
        }
    }

    fn notify_page_title_changed(&self, webview: WebView, title: Option<String>) {
        if self.of_first_blank(&webview, None) {
            return;
        }
        if let (Kind::Content { .. }, Some(failure)) =
            (&self.kind, title.as_deref().and_then(crate::neterror::read))
        {
            // The load failed: reported as WebView2 reports it, and the
            // browser shows its own error page.
            self.failed.set(true);
            let url = webview.url().map(String::from).unwrap_or_default();
            self.ext_navigation(
                &Step::ErrorOccurred(if failure.certificate {
                    "net::ERR_CERT_INVALID".into()
                } else {
                    "net::ERR_FAILED".into()
                }),
                &url,
            );
            if failure.certificate {
                self.sink
                    .send(ViewEvent::CertificateError { url: url.clone() });
            }
            self.sink.send(ViewEvent::NavResult {
                url,
                success: false,
                error_status: failure.error_status,
                http_status: 0,
                superseded: false,
                engine_error_page: true,
            });
            return;
        }
        if !matches!(self.kind, Kind::Ui { .. }) {
            self.sink
                .send(ViewEvent::TitleChanged(title.unwrap_or_default()));
        }
    }

    fn request_permission(&self, _webview: WebView, request: servo::PermissionRequest) {
        let Kind::Content { shared } = &self.kind else {
            // The browser's own documents ask for nothing.
            request.deny();
            return;
        };
        let page = shared.current_url.borrow().clone();
        self.permissions
            .ask(&self.sink, &page, request, self.deny_notifications.get());
    }

    fn notify_load_status_changed(&self, webview: WebView, status: LoadStatus) {
        if self.of_first_blank(&webview, Some(status)) {
            return;
        }
        let url = webview.url().map(String::from).unwrap_or_default();
        tracing::debug!(
            view = ?webview.id(),
            ?status,
            visible = self.layer.visible.get(),
            "load status"
        );
        let shared = match &self.kind {
            Kind::Content { shared } => shared,
            // An extension's window is measured, then shown, once its page
            // has loaded - and closed if it could not be.
            Kind::Popup { .. } => {
                match status {
                    LoadStatus::Complete => {
                        self.sink.send(ViewEvent::LoadFinished { url: url.clone() });
                        self.sink.send(ViewEvent::NavResult {
                            url,
                            success: true,
                            error_status: 0,
                            http_status: 0,
                            superseded: false,
                            engine_error_page: false,
                        });
                    }
                    LoadStatus::Stopped => self.sink.send(ViewEvent::NavResult {
                        url,
                        success: false,
                        error_status:
                            velocity_browser::navigation::errors::web_error_status::OPERATION_CANCELED,
                        http_status: 0,
                        superseded: false,
                        engine_error_page: false,
                    }),
                    LoadStatus::Started | LoadStatus::HeadParsed => {}
                }
                return;
            }
            Kind::Ui { .. } => return,
        };
        match status {
            LoadStatus::Started => {
                self.failed.set(false);
                // What was given for the page before ends. Its content
                // scripts go in once the new document says it is there:
                // until then a script run in the view may still reach the
                // page before (and an extension a page it may not see).
                // Engine events and the document's word come in either
                // order: once the new document has spoken, this is not the
                // start of another page (what the new page's scripts set
                // for the tab is kept).
                let new_page =
                    *self.ext_document.borrow() != url.split('#').next().unwrap_or_default();
                if let Some(tab) = self.ext_tab.get().filter(|_| new_page) {
                    if let Some(out) = shared::with(|host| {
                        host.navigation(tab, &Step::Committed, &url);
                        host.navigation_started(tab, &url)
                    }) {
                        shared::for_browser(out);
                    }
                }
                // What the page before asked is refused with it.
                self.permissions.deny_all();
                // The user's click is the document's they clicked in.
                self.last_input.set(None);
                *shared.current_url.borrow_mut() = url.clone();
                self.sink.send(ViewEvent::LoadStarted { url });
                self.tell_blocked();
            }
            LoadStatus::HeadParsed => self.tell_blocked(),
            LoadStatus::Complete if self.failed.get() => {
                // Reported when the failure page said so.
            }
            LoadStatus::Complete => {
                self.ext_navigation(&Step::Completed, &url);
                // The title once more: one told while the tab was still
                // being set up must not leave the tab named by its address.
                if let Some(title) = webview.page_title().filter(|t| !t.is_empty()) {
                    self.sink.send(ViewEvent::TitleChanged(title));
                }
                self.sink.send(ViewEvent::LoadFinished { url: url.clone() });
                self.sink.send(ViewEvent::NavResult {
                    url,
                    success: true,
                    error_status: 0,
                    http_status: 0,
                    superseded: false,
                    engine_error_page: false,
                });
            }
            LoadStatus::Stopped => self.sink.send(ViewEvent::NavResult {
                url,
                success: false,
                error_status:
                    velocity_browser::navigation::errors::web_error_status::OPERATION_CANCELED,
                http_status: 0,
                superseded: false,
                engine_error_page: false,
            }),
        }
        // A load that ended (or failed) leaves nothing held back.
        if matches!(status, LoadStatus::Complete | LoadStatus::Stopped) {
            self.tell_blocked();
        }
    }

    fn notify_history_changed(&self, webview: WebView, entries: Vec<Url>, current: usize) {
        if self.of_first_blank(&webview, None) {
            return;
        }
        let history = (current > 0, current + 1 < entries.len());
        if self.history.replace(history) != history {
            if let Kind::Content { .. } = self.kind {
                self.sink.send(ViewEvent::HistoryChanged {
                    can_go_back: history.0,
                    can_go_forward: history.1,
                });
            }
        }
    }

    fn show_console_message(
        &self,
        webview: WebView,
        level: servo::ConsoleLogLevel,
        message: String,
    ) {
        // A document's step for `webNavigation` (`ext::transport_script`):
        // read when it has the view's secret, and never written down.
        if crate::ext::is_part_prompt(&message) {
            if let Some((step, url)) = crate::ext::read(&message, &self.transport_secret)
                .and_then(|said| crate::ext::navigation_step(&said))
            {
                self.ext_navigation(&step, &url);
            }
            return;
        }
        let url = webview.url().map(String::from).unwrap_or_default();
        tracing::debug!(?level, %url, %message, "console");
    }

    fn notify_cursor_changed(&self, _webview: WebView, cursor: servo::Cursor) {
        self.sink.send(ViewEvent::Cursor {
            name: css_cursor(&format!("{cursor:?}")),
        });
    }

    fn notify_favicon_changed(&self, webview: WebView) {
        if !matches!(self.kind, Kind::Content { .. }) {
            return;
        }
        let data_url = webview.favicon().and_then(|image| favicon_data_url(&image));
        self.sink.send(ViewEvent::Favicon { data_url });
    }

    fn notify_fullscreen_state_changed(&self, _webview: WebView, is_fullscreen: bool) {
        // A tab's page: the browser's window follows it (toolbar hidden,
        // the window full screen), as with WebView2.
        if !matches!(self.kind, Kind::Content { .. }) {
            return;
        }
        self.fullscreen.set(is_fullscreen);
        self.sink.send(ViewEvent::Fullscreen { on: is_fullscreen });
    }

    // The tab's sound icon: a page's media playing or not, as its media
    // session tells (Servo says nothing of how loud).
    fn notify_media_session_event(&self, _webview: WebView, event: servo::MediaSessionEvent) {
        if !matches!(self.kind, Kind::Content { .. }) {
            return;
        }
        if let servo::MediaSessionEvent::PlaybackStateChange(state) = event {
            self.sink.send(ViewEvent::Audio {
                audible: matches!(state, servo::MediaSessionPlaybackState::Playing),
            });
        }
    }

    fn show_notification(&self, _webview: WebView, notification: servo::Notification) {
        // Shown by the browser, under the site's name. Servo has asked the
        // browser for the permission before (`request_permission`).
        if !matches!(self.kind, Kind::Content { .. }) || self.deny_notifications.get() {
            return;
        }
        self.sink.send(ViewEvent::SiteNotification {
            title: notification.title,
            body: notification.body,
        });
    }

    fn notify_crashed(&self, _webview: WebView, reason: String, _backtrace: Option<String>) {
        tracing::error!(%reason, "a page of Servo's crashed");
        self.sink.send(ViewEvent::ProcessFailed {
            kind: "renderer".into(),
        });
    }

    fn notify_closed(&self, _webview: WebView) {
        self.sink.send(ViewEvent::CloseRequested);
    }

    fn load_web_resource(&self, webview: WebView, load: servo::WebResourceLoad) {
        // A redirect of the tab's document is a navigation the policy
        // decides, as WebView2 announces it: Servo does not ask about it.
        if let Kind::Content { shared } = &self.kind {
            let request = load.request();
            if request.is_for_main_frame && request.is_redirect {
                let url = request.url.as_str().to_string();
                if !shared.on_navigation(&self.sink, url) {
                    // Refused: "204 No Content" ends a navigation where it
                    // is, so the tab keeps the page it shows.
                    let address = request.url.clone().into_url();
                    let refused = load.intercept(
                        servo::WebResourceResponse::new(address)
                            .status_code(http::StatusCode::NO_CONTENT),
                    );
                    refused.finish();
                    // The navigation ends there, as a cancelled one does
                    // with WebView2: the tab stops loading.
                    self.sink.send(ViewEvent::NavResult {
                        url: shared.current_url.borrow().clone(),
                        success: false,
                        error_status: velocity_browser::navigation::errors::web_error_status::OPERATION_CANCELED,
                        http_status: 0,
                        superseded: false,
                        engine_error_page: false,
                    });
                    self.tell_blocked();
                    return;
                }
            }
        }
        // The browser's own documents are answered here; the rest of a
        // tab's requests is weighed by the browser's filter (ads,
        // trackers) before it goes on to the network.
        let Some(load) = crate::protocols::serve(load) else {
            return;
        };
        // A PDF's viewer (`pdf`): never the network's.
        let Some(load) = crate::pdf::serve(load, webview.id()) else {
            return;
        };
        if let Kind::Content { shared } = &self.kind {
            // Servo says a document started loading only once its own
            // requests are under way: what the filter refuses for it is
            // told after that, not counted for the page before.
            if load.request().is_for_main_frame {
                self.held_blocked.borrow_mut().get_or_insert_with(Vec::new);
            }
            // The extensions' network rules first (declarativeNetRequest).
            let (load, edits) = match self.ext_tab.get().filter(|_| shared::installed()) {
                Some(tab) => {
                    let page = shared.current_url.borrow().clone();
                    let page = (!page.is_empty()).then_some(page);
                    let Some(taken) =
                        crate::filter::by_extensions(load, tab, page.as_deref(), |info| {
                            shared::with(|host| host.net_request(info)).flatten()
                        })
                    else {
                        return;
                    };
                    taken
                }
                None => (load, Vec::new()),
            };
            // The browser's own filter, then (for a request it lets through)
            // the extensions' changes to its headers.
            if let Some(load) = crate::filter::apply(shared, load, |url| self.blocked(url)) {
                if !edits.is_empty() {
                    crate::filter::modify_headers(load, &edits);
                }
            }
        }
    }

    fn request_create_new(&self, parent: WebView, request: servo::CreateNewWebViewRequest) {
        // A page never gets a window of the engine's: what it opens becomes
        // a tab, as with WebView2. The address is known only once the new
        // WebView loads it, so a hidden one catches it.
        if !matches!(self.kind, Kind::Content { .. }) {
            return;
        }
        let Some(engine) = self.engine.upgrade() else {
            return;
        };
        // A window opened within a moment of the user's click or key is
        // theirs; one opened by a page on its own is a popup the browser
        // may block. As a page's user activation, the click or key is used
        // up by the window it opens.
        let user_gesture = self
            .last_input
            .take()
            .is_some_and(|at| at.elapsed() < USER_ACTIVATION);
        let catcher = Rc::new(NewWindowCatcher {
            sink: self.sink.clone(),
            user_gesture,
            webview: RefCell::new(None),
            done: Cell::new(false),
            engine: self.engine.clone(),
        });
        let picture: Rc<dyn servo::RenderingContext> = Rc::new(
            self.surface
                .context
                .offscreen_context(dpi::PhysicalSize::new(1, 1)),
        );
        let webview = request.builder(picture).delegate(catcher.clone()).build();
        // The page it opens is caught before the network, on the opener's
        // route all the same.
        copy_route(&parent, &webview);
        webview.hide();
        webview.set_focused(false);
        *catcher.webview.borrow_mut() = Some(webview);
        engine
            .catchers
            .borrow_mut()
            .push((std::time::Instant::now(), catcher));
    }

    fn request_navigation(&self, _webview: WebView, request: NavigationRequest) {
        if self.may_navigate(request.url.as_str()) {
            self.ext_navigation(&Step::BeforeNavigate, request.url.as_str());
            request.allow();
        } else {
            request.deny();
        }
    }

    fn show_embedder_control(&self, _webview: WebView, control: EmbedderControl) {
        match control {
            EmbedderControl::SimpleDialog(SimpleDialog::Prompt(prompt))
                if bridge::is_bridge_prompt(prompt.message()) =>
            {
                let message = bridge::read(prompt.message(), &self.secret);
                // Answered at once: nobody is to see it.
                prompt.dismiss();
                match message {
                    Some(message) => self.message(message),
                    None => {
                        if let Kind::Content { shared } = &self.kind {
                            shared
                                .rejected_messages
                                .set(shared.rejected_messages.get() + 1);
                        }
                    }
                }
            }
            EmbedderControl::SimpleDialog(SimpleDialog::Prompt(prompt))
                if crate::webauthn::is_webauthn_prompt(prompt.message()) =>
            {
                let request = crate::webauthn::read(prompt.message(), &self.transport_secret);
                // Answered at once: nobody is to see it.
                prompt.dismiss();
                if let Some(request) = request {
                    self.webauthn(request);
                }
            }
            EmbedderControl::SimpleDialog(SimpleDialog::Prompt(mut prompt))
                if crate::ext::is_part_prompt(prompt.message()) =>
            {
                match crate::ext::read(prompt.message(), &self.transport_secret) {
                    Some(said) if crate::ext::is_new_document(&said) => {
                        prompt.dismiss();
                        self.ext_stop_parts();
                        // Said from the new document itself, before its
                        // own scripts: what is run in the view now runs there.
                        *self.ext_document.borrow_mut() =
                            said.page.split('#').next().unwrap_or_default().to_string();
                        if let Some(tab) = self.ext_tab.get() {
                            if let Some(out) =
                                shared::with(|host| host.document_started(tab, 0, &said.page))
                            {
                                shared::for_browser(out);
                            }
                        }
                    }
                    Some(said) if crate::ext::is_setup(&said) => match self.ext_setup(&said) {
                        Some(data) => {
                            prompt.set_current_value(&data.to_string());
                            prompt.confirm();
                        }
                        None => prompt.dismiss(),
                    },
                    Some(said) => {
                        // Answered at once: the part's answer comes later.
                        prompt.dismiss();
                        self.ext_message(said);
                    }
                    None => prompt.dismiss(),
                }
            }
            EmbedderControl::SimpleDialog(SimpleDialog::Prompt(prompt))
                if crate::download_links::is_download_prompt(prompt.message()) =>
            {
                // Taken before the prompt returns: before the navigation the
                // link makes.
                if let (Some(link), Some(webview)) = (
                    crate::download_links::read(prompt.message(), &self.transport_secret),
                    self.webview(),
                ) {
                    let taken = crate::downloads::expect_link(
                        webview.id(),
                        &link.page,
                        &link.url,
                        link.name.as_deref(),
                    );
                    tracing::debug!(taken, "a link marked download was followed");
                }
                prompt.dismiss();
            }
            EmbedderControl::SelectElement(select) => self.select_element(select),
            EmbedderControl::FilePicker(picker) => self.file_picker(picker),
            EmbedderControl::ColorPicker(picker) => self.color_picker(picker),
            // A text field got the focus: the input method's windows go
            // there, in the browser's documents as in pages.
            EmbedderControl::InputMethod(control) => {
                let view = self.layer.physical_rect(self.surface.scale.get());
                let field = control.position();
                velocity_browser::app::shell::platform::place_input_method(
                    self.surface.native,
                    view.origin.x + field.min.x,
                    view.origin.y + field.min.y,
                    field.width(),
                    field.height(),
                );
            }
            EmbedderControl::SimpleDialog(dialog) => self.page_dialog(dialog),
            EmbedderControl::ContextMenu(menu) => {
                if let Some(webview) = self.webview() {
                    self.context_menu(webview, menu);
                }
            }
            // Dialogs, pickers and menus of pages are not shown by this
            // build yet (docs/SERVO.md, stage 5): a dropped control is
            // answered as cancelled.
            other => {
                tracing::debug!(control = ?other.id(), "a page's dialog or menu is not shown on Servo yet");
            }
        }
    }
}

/// Fires "input" and "change" at the color input the user just chose
/// `color` for (the focused one), as soon as its value is that color; gives
/// up after half a second, or when another element has the focus.
fn color_chosen_script((red, green, blue): (u8, u8, u8)) -> String {
    format!(
        r##"(function () {{
  var color = "#{red:02x}{green:02x}{blue:02x}", tries = 0;
  (function fire() {{
    var input = document.activeElement;
    if (!input || input.localName !== "input" || input.type !== "color") return;
    if (input.value !== color) {{ if (++tries < 25) setTimeout(fire, 20); return; }}
    input.dispatchEvent(new Event("input", {{ bubbles: true }}));
    input.dispatchEvent(new Event("change", {{ bubbles: true }}));
  }})();
}})()"##
    )
}

/// The number of the next page of an extension's (`Place::Page`).
fn next_page_number() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(1);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

/// Find in page (Servo has none of its own): a function of the text and
/// the direction, answering [active match from 1, number of matches].
const FIND_SCRIPT: &str = include_str!("find.js");

/// How long the user's click or key lets a page open a window, as the
/// transient activation of other browsers lasts.
const USER_ACTIVATION: std::time::Duration = std::time::Duration::from_secs(5);

/// The browser's interface in a Servo view.
pub struct ServoUi(pub Rc<ViewCore>);

impl UiBackend for ServoUi {
    fn clear_browsing_data(&self, kinds: DataKinds, done: Done<()>) {
        self.0.clear_data(kinds, done);
    }

    fn clear_browsing_data_blocking(&self, kinds: DataKinds, _timeout: std::time::Duration) {
        self.0.clear_data_now(kinds);
    }

    fn eval(&self, script: &str) {
        self.0.eval(script);
    }

    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) -> bool {
        self.0.eval_with_result(script, done)
    }

    fn apply_extension_plan(&self, context: &mut NetContext) {
        crate::backend::no_engine_extensions(self.0.engine.upgrade().as_deref(), context);
    }

    fn load_url(&self, url: &str) {
        self.0.load_url(url);
    }

    fn set_appearance(&self, appearance: Appearance) {
        self.0.surface.background.set(appearance.background());
        self.0.set_appearance(appearance);
        self.0.surface.compose();
    }

    fn set_bounds(&self, bounds: Rect) {
        self.0.set_bounds(bounds);
    }

    fn set_visible(&self, visible: bool) {
        self.0.set_visible(visible);
    }

    fn focus(&self) {
        self.0.focus();
    }

    fn raise(&self) {
        self.0.raise();
    }

    fn open_devtools(&self) {
        tracing::info!("Servo has no developer tools here");
    }

    fn url(&self) -> String {
        self.0.url()
    }

    #[cfg(windows)]
    fn geometry(
        &self,
        _parent: windows::Win32::Foundation::HWND,
    ) -> Option<velocity_browser::webview::win::Geometry> {
        self.0.geometry()
    }

    #[cfg(windows)]
    fn is_shown(&self) -> bool {
        self.0.layer.visible.get()
    }
}

/// An extension's window in a Servo view.
pub struct ServoPopup(pub Rc<ViewCore>);

impl PopupBackend for ServoPopup {
    fn eval(&self, script: &str) {
        self.0.eval(script);
    }

    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) -> bool {
        self.0.eval_with_result(script, done)
    }

    fn open_devtools(&self) {
        tracing::info!("Servo has no developer tools here");
    }

    #[cfg(windows)]
    fn engine_settings(&self) -> Option<velocity_browser::webview::win::PopupSettings> {
        // Servo has no form filling or password saving of its own: the
        // browser's (page scripts that offer it in a tab's bar) are not given
        // to an extension's window, which has no bar. Nor drag regions.
        // Behind a page that paints none: what Servo clears each view's
        // picture with.
        let clear = servo::prefs::get().shell_background_color_rgba;
        let [r, g, b, a] = clear.map(|part| (part.clamp(0.0, 1.0) * 255.0).round() as u8);
        Some(velocity_browser::webview::win::PopupSettings {
            background: (r, g, b, a),
            drag_regions: false,
            general_autofill: false,
            password_autosave: false,
        })
    }

    #[cfg(windows)]
    fn placement(
        &self,
        _parent: windows::Win32::Foundation::HWND,
    ) -> Option<velocity_browser::webview::win::Placement> {
        let (rect, _) = self.0.geometry()?;
        let middle = (rect.0 + rect.2 / 2, rect.1 + rect.3 / 2);
        let top = self
            .0
            .surface
            .layer_at(middle.0 as f64, middle.1 as f64)
            .is_some_and(|layer| Rc::ptr_eq(&layer, &self.0.layer));
        Some((rect, top))
    }

    fn set_bounds(&self, bounds: Rect) {
        self.0.set_bounds(bounds);
    }

    fn set_visible(&self, visible: bool) {
        self.0.set_visible(visible);
    }

    fn focus(&self) {
        self.0.focus();
    }

    fn raise(&self) {
        self.0.raise();
    }

    fn url(&self) -> String {
        self.0.url()
    }

    #[cfg(windows)]
    fn geometry(
        &self,
        _parent: windows::Win32::Foundation::HWND,
    ) -> Option<velocity_browser::webview::win::Geometry> {
        self.0.geometry()
    }

    fn control_download(&self, _key: u64, _action: DownloadAction) -> bool {
        false
    }

    fn has_active_downloads(&self) -> bool {
        false
    }
}

/// A tab in a Servo view.
pub struct ServoContent(pub Rc<ViewCore>);

impl ServoContent {
    fn shared(&self) -> Option<&Rc<ContentShared>> {
        match &self.0.kind {
            Kind::Content { shared } => Some(shared),
            _ => None,
        }
    }
}

impl ContentBackend for ServoContent {
    fn apply_extension_plan(&self, context: &mut NetContext) {
        crate::backend::no_engine_extensions(self.0.engine.upgrade().as_deref(), context);
    }

    fn load_url(&self, url: &str) {
        // Servo asks its embedder about the navigations of pages only; one
        // the browser makes is decided here, as WebView2 asks about it.
        if let Some(shared) = self.shared() {
            if !shared.on_navigation(&self.0.sink, url.to_string()) {
                return;
            }
        }
        self.0.leave_document();
        self.0.load_url(url);
    }

    fn has_active_downloads(&self) -> bool {
        let (Some(engine), Some(webview)) = (self.0.engine.upgrade(), self.0.webview()) else {
            return false;
        };
        let downloads = engine.downloads.borrow();
        downloads
            .as_ref()
            .is_some_and(|downloads| downloads.has_active(webview.id()))
    }

    fn reload(&self, bypass_cache: bool) {
        self.0.leave_document();
        if bypass_cache {
            // Servo reloads through its cache and has no reload past it:
            // what its HTTP cache keeps goes first, so that the page and
            // what it loads come from their servers.
            if let Some(engine) = self.0.engine.upgrade() {
                if let Some(servo) = engine.servo.borrow().as_ref() {
                    servo.network_manager().clear_cache();
                }
            }
        }
        if let Some(webview) = self.0.webview() {
            webview.reload();
        }
    }

    fn stop(&self) {
        // A page on its way is not the shown document's to stop: the
        // engine aborts it, and the shown document stops its own loading.
        if let Some(webview) = self.0.webview() {
            webview.velocity_stop_loading();
        }
        self.0.eval("window.stop()");
    }

    fn go_back(&self) {
        self.0.leave_document();
        if let Some(webview) = self.0.webview() {
            webview.go_back(1);
        }
    }

    fn go_forward(&self) {
        self.0.leave_document();
        if let Some(webview) = self.0.webview() {
            webview.go_forward(1);
        }
    }

    fn can_go_back(&self) -> bool {
        self.0
            .webview()
            .is_some_and(|webview| webview.can_go_back())
    }

    fn can_go_forward(&self) -> bool {
        self.0
            .webview()
            .is_some_and(|webview| webview.can_go_forward())
    }

    fn url(&self) -> String {
        self.0.url()
    }

    fn eval(&self, script: &str) {
        self.0.eval(script);
    }

    fn eval_with_result(&self, script: &str, done: Box<dyn Fn(String) + Send>) {
        self.0.eval_with_result(script, done);
    }

    fn set_appearance(&self, appearance: Appearance) {
        self.0.set_appearance(appearance);
    }

    fn set_bounds(&self, bounds: Rect) {
        self.0.set_bounds(bounds);
    }

    fn set_visible(&self, visible: bool) {
        self.0.set_visible(visible);
    }

    fn raise(&self) {
        self.0.raise();
    }

    fn focus(&self) {
        self.0.focus();
    }

    fn zoom(&self, factor: f64) {
        if let Some(webview) = self.0.webview() {
            webview.set_page_zoom(factor as f32);
        }
    }

    /// Servo cannot print: the browser takes the page as it shows and
    /// prints that (`print.rs`). On Windows to the printer the user picks
    /// in the system's dialog - shown from another thread, over the
    /// window, as the system's other windows are; elsewhere into a PDF in
    /// the tab's download folder.
    fn print(&self) {
        let (Some(engine), Some(webview)) = (self.0.engine.upgrade(), self.0.webview()) else {
            return;
        };
        let id = webview.id();
        #[cfg(windows)]
        {
            let owner = self.0.surface.native;
            let to_print = engine.to_print.clone();
            let events = engine.later_events.clone();
            let wake = engine.waker();
            let spawned = std::thread::Builder::new()
                .name("velocity-print-dialog".into())
                .spawn(
                    move || match velocity_browser::print::system::choose(owner) {
                        Ok(Some(printer)) => {
                            let _ = to_print.send((id, crate::print::Output::Printer(printer)));
                            wake();
                        }
                        Ok(None) => {}
                        Err(error) => crate::print::tell(events, wake, id, None)(Err(error), false),
                    },
                );
            if let Err(err) = spawned {
                self.0.sink.send(ViewEvent::Printed {
                    pages: Err(err.to_string()),
                    file: None,
                    cut_short: false,
                });
            }
        }
        #[cfg(not(windows))]
        {
            let dir = match &self.0.kind {
                Kind::Content { shared } => shared.download_dir.borrow().clone(),
                _ => return,
            };
            let title = webview.page_title().unwrap_or_default();
            let path = crate::print::pdf_path(&dir, &title);
            let ended = crate::print::tell(
                engine.later_events.clone(),
                engine.waker(),
                id,
                Some(path.clone()),
            );
            crate::print::start(
                webview,
                crate::print::Output::Pdf(path),
                ended,
                engine.deferrer(),
            );
        }
    }

    fn print_to_pdf(&self, path: PathBuf, done: Done<usize>) {
        let Some(webview) = self.0.webview() else {
            return done(Err("the view is gone".into()));
        };
        let Some(engine) = self.0.engine.upgrade() else {
            return done(Err("the engine is gone".into()));
        };
        // The file is made on another thread; `done` is the browser's and is
        // called on this one, at the turn after.
        let (sender, received) = std::sync::mpsc::channel();
        let wake = engine.waker();
        let ended: crate::print::Ended = Box::new(move |pages, _cut_short| {
            let _ = sender.send(pages);
            wake();
        });
        let mut done = Some(done);
        engine.waiting.borrow_mut().push(Box::new(move || {
            let answer = match received.try_recv() {
                Ok(pages) => pages,
                Err(std::sync::mpsc::TryRecvError::Empty) => return false,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    Err("printing stopped before the file was made".into())
                }
            };
            if let Some(done) = done.take() {
                done(answer);
            }
            true
        }));
        crate::print::start(
            webview,
            crate::print::Output::Pdf(path),
            ended,
            engine.deferrer(),
        );
    }

    fn open_devtools(&self) {
        tracing::info!("Servo has no developer tools here");
    }

    fn resolve_download_path(&self, request: u64, path: Option<PathBuf>) {
        if let Some(engine) = self.0.engine.upgrade() {
            if let Some(downloads) = engine.downloads.borrow().as_ref() {
                downloads.choose(request, path);
            }
        }
    }

    // Every media element and audio context of the page, in all its frames
    // and on the pages it loads later; the page's own `muted` cannot undo
    // it (engines/patches/servo-constellation/VELOCITY-CHANGES.md).
    fn set_muted(&self, muted: bool) -> bool {
        match self.0.webview() {
            Some(webview) => {
                webview.set_audio_muted(muted);
                true
            }
            None => false,
        }
    }

    // The engine's media players play at the page's volume times this, in
    // every frame and on the pages after (engines/patches/servo-constellation
    // VELOCITY-CHANGES.md). Web Audio is not changed.
    fn set_volume(&self, percent: u16) -> bool {
        match self.0.webview() {
            Some(webview) => {
                webview.set_audio_volume(f64::from(percent.min(300)) / 100.0);
                true
            }
            None => false,
        }
    }

    fn leave_fullscreen(&self) {
        if self.0.fullscreen.get() {
            if let Some(webview) = self.0.webview() {
                webview.exit_fullscreen();
            }
        }
    }

    fn suspend(&self, _answered: Box<dyn FnOnce(bool)>) -> bool {
        false
    }

    fn resume(&self) {}

    fn set_low_memory(&self, _low: bool) {}

    fn watch_domains(&self, _domains: &[String]) {}

    fn start_filters(&self) {}

    fn pump_filters(&self, _budget: usize) -> usize {
        0
    }

    fn filters_settled(&self) -> bool {
        true
    }

    fn set_tracking_prevention(&self, _level: velocity_browser::settings::TrackingLevel) {}

    fn cookies(&self) -> Vec<Cookie<'static>> {
        // The ordinary store only: a private tab's cookies are not read.
        let page = self.0.webview().and_then(|webview| webview.url());
        let (Some(engine), Some(page)) = (self.0.engine.upgrade(), page) else {
            return Vec::new();
        };
        if self.0.private.get() || !matches!(page.scheme(), "http" | "https") {
            return Vec::new();
        }
        let servo = engine.servo.borrow();
        servo
            .as_ref()
            .map(|servo| {
                crate::cookies::for_address(servo, page)
                    .into_iter()
                    .map(crate::cookies::with_domain)
                    .collect()
            })
            .unwrap_or_default()
    }

    fn delete_cookie(&self, cookie: &Cookie<'_>) {
        if self.0.private.get() {
            return;
        }
        if let Some(engine) = self.0.engine.upgrade() {
            if let Some(servo) = engine.servo.borrow().as_ref() {
                crate::cookies::delete(servo, cookie);
            }
        }
    }

    fn clear_browsing_data(&self, kinds: DataKinds, done: Done<()>) {
        self.0.clear_data(kinds, done);
    }

    fn clear_browsing_data_blocking(&self, kinds: DataKinds, _timeout: std::time::Duration) {
        self.0.clear_data_now(kinds);
    }

    fn synthetic_click(&self, x: f64, y: f64, button: &str) -> bool {
        let button = match button {
            "left" => MouseButton::Primary,
            "right" => MouseButton::Secondary,
            _ => return false,
        };
        self.0.click(x, y, button)
    }

    fn clear_origin_storage(&self, _origin: &str) -> bool {
        false
    }

    fn clear_all_browsing_data(&self) {
        self.0.clear_data_now(DataKinds {
            cookies: true,
            cache: true,
            site_storage: true,
            ..Default::default()
        });
    }

    #[cfg(windows)]
    fn geometry(
        &self,
        _parent: windows::Win32::Foundation::HWND,
    ) -> Option<velocity_browser::webview::win::Geometry> {
        self.0.geometry()
    }

    #[cfg(windows)]
    fn is_shown(&self) -> bool {
        self.0.layer.visible.get()
    }

    fn find(&self, text: &str, backwards: bool) {
        let (Ok(literal), Some(webview)) = (serde_json::to_string(text), self.0.webview()) else {
            return;
        };
        let sink = self.0.sink.clone();
        webview.evaluate_javascript(
            format!("{FIND_SCRIPT}({literal}, {backwards})"),
            move |result| {
                let found = result
                    .map(|value| bridge::to_json(&value))
                    .unwrap_or_default();
                let number = |at: usize| {
                    found
                        .get(at)
                        .and_then(serde_json::Value::as_u64)
                        .and_then(|n| u32::try_from(n).ok())
                        .unwrap_or(0)
                };
                sink.send(ViewEvent::FindResult {
                    active: number(0),
                    matches: number(1),
                });
            },
        );
    }

    fn find_forget(&self) {
        self.0.eval("delete window.__velocityFind;");
    }

    fn find_stop(&self) {
        self.0.eval(
            "(function(){delete window.__velocityFind;try{window.getSelection().removeAllRanges()}catch(e){}})()",
        );
    }

    fn add_cookies(
        &self,
        cookies: &[velocity_browser::migration::Cookie],
    ) -> Option<(usize, usize)> {
        if self.0.private.get() {
            return None;
        }
        let engine = self.0.engine.upgrade()?;
        let servo = engine.servo.borrow();
        servo
            .as_ref()
            .map(|servo| crate::cookies::add(servo, cookies))
    }

    fn read_cookies(&self, uri: &str, done: Done<Vec<StoredCookie>>) {
        if self.0.private.get() {
            return done(Err("a private tab's cookies are not read".into()));
        }
        let Some(engine) = self.0.engine.upgrade() else {
            return done(Err("the engine is gone".into()));
        };
        let servo = engine.servo.borrow();
        let Some(servo) = servo.as_ref() else {
            return done(Ok(Vec::new()));
        };
        // "" is every cookie, as WebView2 reads it.
        let cookies = if uri.is_empty() {
            crate::cookies::all(servo)
        } else {
            match Url::parse(uri) {
                Ok(url) => crate::cookies::for_address(servo, url),
                Err(err) => return done(Err(format!("not an address: {err}"))),
            }
        };
        done(Ok(cookies.iter().map(crate::cookies::stored).collect()));
    }

    fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        self.0.permissions.resolve(request, allow);
    }

    fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        self.0.answer_menu(request, item);
    }

    fn set_tab(&self, tab: u64) {
        self.0.ext_tab.set(Some(tab));
    }

    fn reparent(&self, _parent: &Parent<'_>) -> bool {
        // A Servo view draws into the window it was made for (its rendering
        // context cannot be changed yet).
        false
    }

    fn devtools_call(&self, _method: &str, _params: &str, done: Done<String>) {
        done(Err("Servo has no DevTools protocol here".into()));
    }

    fn capture_png(&self, done: Done<Vec<u8>>) {
        self.0.take_picture(done);
    }

    fn close_download_dialog(&self) {}

    fn download_dialog_open(&self) -> Option<bool> {
        None
    }

    fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        let Some(engine) = self.0.engine.upgrade() else {
            return false;
        };
        let downloads = engine.downloads.borrow();
        let Some(downloads) = downloads.as_ref() else {
            return false;
        };
        match action {
            DownloadAction::Cancel => downloads.cancel(key),
            DownloadAction::Pause => downloads.set_paused(key, true),
            DownloadAction::Resume => downloads.set_paused(key, false),
            // There is no engine's own downloads window on Servo.
            DownloadAction::Review => false,
        }
    }

    fn answer_dialog(&self, request: u64, ok: bool, value: Option<String>) {
        self.0.answer_dialog(request, ok, value);
    }
}

/// An entry of Servo's page menu as the browser's menu takes it: its label
/// is the browser's translation key (Servo's own labels are English only).
/// Opening a link or an image in another view is the browser's own entry.
fn engine_menu_item(
    index: usize,
    item: &servo::ContextMenuItem,
) -> Option<velocity_browser::webview::events::ContextMenuItem> {
    use servo::ContextMenuAction as A;
    let id = i32::try_from(index).ok()?;
    let (name, key, enabled) = match item {
        servo::ContextMenuItem::Separator => ("", "", true),
        servo::ContextMenuItem::Item {
            action, enabled, ..
        } => {
            let (name, key) = match action {
                A::GoBack => ("back", "back"),
                A::GoForward => ("forward", "forward"),
                A::Reload => ("reload", "reload"),
                A::CopyLink => ("copyLinkLocation", "copy_link"),
                A::CopyImageLink => ("copyImageLocation", "copy_image_link"),
                A::Cut => ("cut", "cut"),
                A::Copy => ("copy", "copy"),
                A::Paste => ("paste", "paste"),
                A::SelectAll => ("selectAll", "select_all"),
                A::OpenLinkInNewWebView | A::OpenImageInNewView => return None,
            };
            (name, key, *enabled)
        }
    };
    let separator = name.is_empty();
    Some(velocity_browser::webview::events::ContextMenuItem {
        id,
        name: name.to_string(),
        label: if separator {
            String::new()
        } else {
            format!("page_menu.engine.{key}")
        },
        kind: if separator { "separator" } else { "command" }.to_string(),
        enabled,
        checked: false,
        shortcut: String::new(),
    })
}

/// A cursor of Servo's (`Pointer`, `NeswResize`...) as its CSS keyword
/// (`pointer`, `nesw-resize`).
fn css_cursor(name: &str) -> String {
    let mut css = String::with_capacity(name.len() + 4);
    for (index, character) in name.chars().enumerate() {
        if character.is_ascii_uppercase() {
            if index > 0 {
                css.push('-');
            }
            css.push(character.to_ascii_lowercase());
        } else {
            css.push(character);
        }
    }
    css
}

/// A site's icon as Servo decoded it, as a PNG `data:` address (what the
/// browser keeps for tabs and history).
fn favicon_data_url(icon: &servo::Image) -> Option<String> {
    use base64::Engine as _;
    let pixels = icon.data();
    let count = (icon.width as usize).checked_mul(icon.height as usize)?;
    if count == 0 || count > 1024 * 1024 {
        return None;
    }
    let format = format!("{:?}", icon.format);
    let rgba: Vec<u8> = match format.as_str() {
        "RGBA8" => pixels.get(..count * 4)?.to_vec(),
        "BGRA8" => pixels
            .get(..count * 4)?
            .chunks_exact(4)
            .flat_map(|p| [p[2], p[1], p[0], p[3]])
            .collect(),
        "RGB8" => pixels
            .get(..count * 3)?
            .chunks_exact(3)
            .flat_map(|p| [p[0], p[1], p[2], 255])
            .collect(),
        "K8" => pixels
            .get(..count)?
            .iter()
            .flat_map(|&k| [k, k, k, 255])
            .collect(),
        "KA8" => pixels
            .get(..count * 2)?
            .chunks_exact(2)
            .flat_map(|p| [p[0], p[0], p[0], p[1]])
            .collect(),
        _ => return None,
    };
    let image = image::RgbaImage::from_raw(icon.width, icon.height, rgba)?;
    let mut png = std::io::Cursor::new(Vec::new());
    image.write_to(&mut png, image::ImageFormat::Png).ok()?;
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(png.into_inner())
    ))
}

/// A window a page opened (`window.open`, a link to `_blank`), hidden,
/// until the address it loads is known: that becomes a tab of the browser
/// (`ViewEvent::NewWindow`), and the window is closed.
pub struct NewWindowCatcher {
    sink: ViewSink,
    user_gesture: bool,
    webview: RefCell<Option<WebView>>,
    done: Cell<bool>,
    engine: Weak<EngineState>,
}

impl NewWindowCatcher {
    pub fn is_done(&self) -> bool {
        self.done.get()
    }

    /// Lets the window go (on Servo's next turn).
    pub fn close(&self) {
        self.done.set(true);
        if let (Some(webview), Some(engine)) =
            (self.webview.borrow_mut().take(), self.engine.upgrade())
        {
            net::velocity_routes::clear_route(webview.id());
            engine.finish(webview);
        }
    }
}

impl WebViewDelegate for NewWindowCatcher {
    fn load_web_resource(&self, _webview: WebView, load: servo::WebResourceLoad) {
        let request = load.request();
        if !request.is_for_main_frame || self.done.get() {
            return;
        }
        let url = request.url.as_str().to_string();
        let address = request.url.clone().into_url();
        // Nothing is loaded here: the browser opens the address in a tab.
        let answer = load.intercept(
            servo::WebResourceResponse::new(address).status_code(http::StatusCode::NO_CONTENT),
        );
        answer.finish();
        self.sink.send(ViewEvent::NewWindow {
            url,
            user_gesture: self.user_gesture,
        });
        self.close();
    }

    fn request_navigation(&self, _webview: WebView, request: NavigationRequest) {
        // Its own first page decides nothing: what it loads is caught above.
        request.allow();
    }
}

/// Gives `webview` the route of `from`, or none (its requests refused).
fn copy_route(from: &WebView, webview: &WebView) {
    use net::velocity_routes::{Route, Way};
    match net::velocity_routes::way_for(Some(from.id())) {
        Way::Route(Route::Proxy(proxy)) => {
            net::velocity_routes::set_route(webview.id(), Some(proxy));
        }
        Way::Route(Route::Direct) => net::velocity_routes::set_route(webview.id(), None),
        Way::Refused => net::velocity_routes::refuse_route(webview.id()),
        Way::Default => {}
    }
}

/// A view the browser lets go of: its WebView is closed (it holds the
/// view's core as its delegate, so the two would keep each other alive),
/// and the window is put together without it.
pub(crate) fn close(core: &ViewCore) {
    core.permissions.deny_all();
    core.ext_stop_parts();
    let webview = core.layer.webview.borrow_mut().take();
    if let Some(webview) = &webview {
        net::velocity_routes::clear_route(webview.id());
    }
    let closed = webview.is_some();
    drop(webview);
    core.layer.visible.set(false);
    core.surface.compose();
    if closed {
        crate::memory::view_closed();
    }
}

impl Drop for ServoUi {
    fn drop(&mut self) {
        close(&self.0);
    }
}

impl Drop for ServoPopup {
    fn drop(&mut self) {
        close(&self.0);
    }
}

impl Drop for ServoContent {
    fn drop(&mut self) {
        close(&self.0);
    }
}

#[cfg(test)]
mod tests {
    use super::css_cursor;

    #[test]
    fn servo_cursors_are_css_keywords() {
        assert_eq!(css_cursor("Pointer"), "pointer");
        assert_eq!(css_cursor("NeswResize"), "nesw-resize");
        assert_eq!(css_cursor("ContextMenu"), "context-menu");
        assert_eq!(css_cursor("EResize"), "e-resize");
        assert_eq!(css_cursor("None"), "none");
    }
}
