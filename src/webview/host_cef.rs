//! The browser's views on CEF (docs/CEF.md, stage 1), behind the interface
//! of the WebView2 views (`host.rs`, built as `host_wv` with CEF).
//!
//! What does not depend on the engine - appearance, the navigation policy
//! of a tab, the kinds of data, cookies and downloads as the browser sees
//! them - is `host_wv`'s and used from there. The views move to CEF one by
//! one; those not moved yet are still `host_wv`'s.

use std::{cell::RefCell, collections::HashMap, rc::Rc};

pub use super::host_wv::{
    create_content_view, create_extension_popup_view, physical_radius_px, Appearance,
    ContentSettings, ContentShared, ContentSpec, ContentView, DataKinds, DownloadAction,
    ExtensionOrder, ExtensionPlan, ExtensionPopupSpec, ExtensionPopupView, HostError, NetContext,
    Parent, Result, StoredCookie, UiSpec, ViewSink, BACKGROUND, EXTENSION_BACKGROUND,
    LIGHT_BACKGROUND, WEBRTC_GUARD,
};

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
}

/// The CEF request context of a network context: its folder is the
/// context's own inside CEF's root folder.
fn context_of(net: &NetContext) -> Result<Rc<Context>> {
    if let Some(context) = CONTEXTS.with_borrow(|contexts| contexts.get(&net.name).cloned()) {
        return Ok(context);
    }
    let root = super::cef::data_dir()
        .ok_or_else(|| HostError::Platform("the web engine is not started".into()))?;
    // Apart from CEF's own `Default` (the global context's): Windows does
    // not tell `default` from it, and two contexts may not share a folder.
    // Directly in CEF's root: Chromium makes profiles nowhere deeper.
    let name = net
        .data_dir
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_else(|| "default".into());
    let folder = root.join(format!("context-{name}"));
    std::fs::create_dir_all(&folder).map_err(|err| HostError::Platform(err.to_string()))?;
    let context = Rc::new(
        Context::new(&ContextSpec {
            data_dir: Some(folder),
            languages: String::new(),
        })
        .map_err(|err| HostError::Platform(err.to_string()))?,
    );
    CONTEXTS.with_borrow_mut(|contexts| contexts.insert(net.name.clone(), context.clone()));
    Ok(context)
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

/// The browser's shortcuts, as WebView2's accelerator handler has them:
/// a key that is a command of the browser's goes to the browser.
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
    /// Clipped to `POPUP_RADIUS_DIP`'s rounded corners (a floating popup).
    rounded: bool,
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
    };
    let view = cef_view::ContentView::create_with(
        hwnd_of(parent.window),
        pixels(parent.window, spec.bounds),
        &url,
        &*context_of(context)?,
        owner,
        Options {
            visible: spec.visible,
            background: spec.appearance.background(),
        },
    );
    let _ = spec.devtools;
    Ok(UiView {
        id: spec.id,
        view,
        parent: parent.window.id(),
        parent_hwnd: hwnd_of(parent.window),
        rounded: spec.rounded,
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
        Cef::LoadFailed { code, text, url } => {
            tracing::error!(code, %text, %url, "a UI document did not load")
        }
        Cef::RendererGone { status, code, text } => {
            tracing::error!(status, code, %text, "the renderer of the browser's UI ended");
        }
        // No dialog, menu or permission of the engine's in the UI.
        Cef::Dialog { .. }
        | Cef::Permission { .. }
        | Cef::FileDialog { .. }
        | Cef::Login { .. } => {}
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
        clear_data(&self.view, kinds, done);
    }

    /// Clears data and waits for it, at most `timeout` (on closing).
    pub fn clear_browsing_data_blocking(&self, kinds: DataKinds, timeout: std::time::Duration) {
        let finished = Rc::new(std::cell::Cell::new(false));
        let flag = finished.clone();
        clear_data(&self.view, kinds, move |result| {
            if let Err(err) = result {
                tracing::warn!(%err, "clearing browsing data failed");
            }
            flag.set(true);
        });
        let deadline = std::time::Instant::now() + timeout;
        while !finished.get() && std::time::Instant::now() < deadline {
            let _ = super::cef::pump();
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        if !finished.get() {
            tracing::warn!("clearing browsing data did not finish in time");
        }
    }

    pub fn eval(&self, script: &str) {
        self.view.eval(script);
    }

    /// Runs a script and passes its value as JSON to `done`.
    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) {
        self.view.eval_with_result(script, done);
    }

    /// Extensions on CEF are not in place yet (docs/CEF.md, stage 2):
    /// nothing is told, and the plan stays with the context.
    pub fn apply_extension_plan(&self, _context: &mut NetContext) {}

    /// Loads a document of the UI bundle (with its query) again.
    pub fn load_document(&self, flavor: UrlFlavor, document: &str) {
        self.view
            .load_url(&format!("{}/{document}", flavor.origin(UI_PROTOCOL)));
    }

    /// The background before a document renders follows the theme from the
    /// next view on; pages read the theme from the browser themselves.
    pub fn set_appearance(&self, _appearance: Appearance) {}

    pub fn set_bounds(&self, bounds: Rect) {
        self.view
            .set_bounds(Pixels::from_layout(bounds, scale_of(self.parent_hwnd)));
        // A region fits one size: clipped again at every new size.
        if self.rounded {
            if let Some(hwnd) = self.view.hwnd() {
                round_corners(hwnd, super::host_wv::POPUP_RADIUS_DIP);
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
    ) -> Option<super::win::Geometry> {
        geometry(self.view.hwnd()?, parent)
    }

    pub fn is_shown(&self) -> bool {
        self.view.hwnd().is_some_and(is_shown)
    }
}

/// Clears data of the profile a view belongs to, by the DevTools protocol.
/// Site storage is cleared site by site - CEF has no call for all of them -
/// for every site the profile holds a cookie of; the cookies go after.
fn clear_data(
    view: &cef_view::ContentView,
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
    let view_for_sites = view.clone();
    let cookies = kinds.cookies;
    view.devtools_call("Network.getAllCookies", "{}", move |answer| {
        let answer = match answer {
            Ok(answer) => answer,
            Err(err) => return done(Err(format!("Network.getAllCookies: {err}"))),
        };
        for origin in cookie_origins(&answer) {
            let params = serde_json::json!({"origin": origin, "storageTypes": "all"}).to_string();
            calls.push(("Storage.clearDataForOrigin", params));
        }
        if cookies {
            calls.push(("Network.clearBrowserCookies", "{}".into()));
        }
        run_calls(&view_for_sites, calls, Box::new(done));
    });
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
        .flat_map(|host| [format!("https://{host}"), format!("http://{host}")])
        .collect()
}

/// What is done when data has been cleared (or could not be).
type Cleared = Box<dyn FnOnce(std::result::Result<(), String>)>;

/// Makes the calls together; `done` once all have answered, with the
/// first error if any failed.
fn run_calls(view: &cef_view::ContentView, calls: Vec<(&'static str, String)>, done: Cleared) {
    if calls.is_empty() {
        done(Ok(()));
        return;
    }
    struct Pending {
        left: usize,
        error: Option<String>,
        done: Option<Cleared>,
    }
    let pending = Rc::new(RefCell::new(Pending {
        left: calls.len(),
        error: None,
        done: Some(done),
    }));
    for (method, params) in calls {
        let pending = pending.clone();
        view.devtools_call(method, &params, move |result| {
            let finished = {
                let mut pending = pending.borrow_mut();
                pending.left -= 1;
                if let Err(err) = result {
                    pending.error.get_or_insert(format!("{method}: {err}"));
                }
                (pending.left == 0)
                    .then(|| pending.done.take().map(|done| (done, pending.error.take())))
                    .flatten()
            };
            if let Some((done, error)) = finished {
                done(error.map_or(Ok(()), Err));
            }
        });
    }
}

/// Outer rectangle of a view's window and the parent's client size.
fn geometry(hwnd: isize, parent: windows::Win32::Foundation::HWND) -> Option<super::win::Geometry> {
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
    use super::cookie_origins;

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
