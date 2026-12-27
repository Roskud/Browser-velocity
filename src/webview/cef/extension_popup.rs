//! Extension windows hosted by CEF in their existing request context.

use super::*;

pub(super) const FOCUS_LOST: &str = "velocity:extension-focus-lost";
// IPC is installed before a blur can occur. Only this extension's own
// frame may report it; native file dialogs are accounted for by the shell.
// Defer one tick so transient focus transitions and clicks into an embedded
// iframe inside the popup do not dismiss the popup prematurely.
pub(super) const FOCUS_SCRIPT: &str = "window.addEventListener('blur', () => { setTimeout(() => { if (!document.hasFocus() && document.activeElement?.tagName !== 'IFRAME') window.ipc?.postMessage('velocity:extension-focus-lost'); }, 0); })";

pub(super) fn ipc_event(extension: &str, source: &str, body: &str) -> Option<ViewEvent> {
    if body.len() > MAX_MESSAGE_BYTES
        || crate::extensions::id::extension_of_url(source) != Some(extension)
    {
        return None;
    }
    Some(if body == FOCUS_LOST {
        ViewEvent::FocusLost
    } else {
        ViewEvent::Ipc {
            source_url: source.to_string(),
            body: body.to_string(),
        }
    })
}

pub(super) fn navigate(
    extension: &str,
    request: &cef_view::NavigationRequest,
    sink: &ViewSink,
) -> bool {
    let own = crate::extensions::id::extension_of_url(&request.url) == Some(extension);
    if !request.main_frame {
        return own
            || matches!(request.url.as_str(), "about:blank" | "about:srcdoc")
            || crate::navigation::is_web_url(&request.url);
    }
    if !own && crate::navigation::is_web_url(&request.url) {
        sink.send(ViewEvent::NewWindow {
            url: request.url.clone(),
            user_gesture: request.user_gesture,
            mode: crate::webview::events::OpenMode::Foreground,
        });
    }
    own
}

/// A hidden Chrome-style child, measured before the shell shows it. The
/// shared page implementation supplies CEF downloads and network policy.
pub struct ExtensionPopupView {
    pub id: ViewId,
    page: ContentView,
}

pub fn create_extension_popup_view(
    parent: &Parent<'_>,
    context: &mut NetContext,
    spec: ExtensionPopupSpec,
    sink: ViewSink,
) -> Result<ExtensionPopupView> {
    let extension = crate::extensions::id::extension_of_url(&spec.url)
        .ok_or_else(|| HostError::Platform("not a page of an extension".into()))?
        .to_string();
    let id = spec.id;
    let windows = spec.windows;
    let page = create_page_view(
        parent,
        context,
        ContentSpec {
            id,
            url: Some(spec.url),
            bounds: spec.bounds,
            visible: false,
            private: false,
            flavor: UrlFlavor::current(),
            settings: ContentSettings {
                devtools: spec.devtools,
                file_urls: false,
                general_autofill: spec.general_autofill,
                password_autosave: spec.password_autosave,
                appearance: spec.appearance,
                download_dir: spec.download_dir,
                ask_download_location: false,
                block_notification_requests: true,
                filter: Default::default(),
                tracking: Default::default(),
                password_assist: false,
                page_tools: None,
                extensions_run: false,
            },
        },
        sink,
        Some(extension),
        // Provide chrome.windows only while a bridge page can answer calls.
        if windows {
            vec![crate::extensions::windows::shim_when_chrome_is_there()]
        } else {
            Vec::new()
        },
    )?;
    Ok(ExtensionPopupView { id, page })
}

impl ExtensionPopupView {
    pub fn eval(&self, script: &str) {
        self.page.eval(script);
    }

    pub fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static) -> bool {
        if !self.page.view.is_created() {
            return false;
        }
        self.page.eval_with_result(script, done);
        true
    }

    pub fn open_devtools(&self) {
        self.page.open_devtools();
    }

    /// CEF has no getters for these popup settings. Do not report the
    /// requested values as though they had been read from the engine.
    pub fn engine_settings(&self) -> Option<super::super::win_common::PopupSettings> {
        None
    }

    pub fn placement(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::super::win_common::Placement> {
        use windows::Win32::{
            Foundation::POINT,
            Graphics::Gdi::ClientToScreen,
            UI::WindowsAndMessaging::{ChildWindowFromPointEx, CWP_SKIPINVISIBLE},
        };
        let hwnd = windows::Win32::Foundation::HWND(self.page.view.hwnd()? as *mut _);
        // The window's rectangle is on the screen; where it was placed is in
        // the parent's client area.
        let ((left, top, width, height), _) = self.page.geometry(parent)?;
        let mut origin = POINT::default();
        // SAFETY: a query on the live parent window; `origin` is valid.
        if !unsafe { ClientToScreen(parent, &mut origin) }.as_bool() {
            return None;
        }
        let rect = (left - origin.x, top - origin.y, width, height);
        let point = POINT {
            x: rect.0 + rect.2 / 2,
            y: rect.1 + rect.3 / 2,
        };
        // SAFETY: a window query for the live CEF child in its parent.
        let topmost = unsafe { ChildWindowFromPointEx(parent, point, CWP_SKIPINVISIBLE) == hwnd };
        Some((rect, topmost))
    }

    pub fn set_bounds(&self, bounds: Rect) {
        self.page.set_bounds(bounds);
    }

    pub fn set_visible(&self, visible: bool) {
        self.page.set_visible(visible);
    }

    pub fn focus(&self) {
        self.page.focus();
    }

    pub fn raise(&self) {
        self.page.raise();
    }

    pub fn url(&self) -> String {
        self.page.view.url()
    }

    pub fn geometry(
        &self,
        parent: windows::Win32::Foundation::HWND,
    ) -> Option<super::super::win_common::Geometry> {
        self.page.geometry(parent)
    }

    pub fn control_download(&self, key: u64, action: DownloadAction) -> bool {
        self.page.control_download(key, action)
    }

    pub fn has_active_downloads(&self) -> bool {
        self.page.has_active_downloads()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const ID: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";

    #[test]
    fn another_origin_cannot_report_popup_actions() {
        let own = format!("chrome-extension://{ID}/popup.html");
        assert_eq!(ipc_event(ID, &own, FOCUS_LOST), Some(ViewEvent::FocusLost));
        for origin in [
            "https://example.com/popup.html",
            "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/popup.html",
            "velocity-ui://localhost/toolbar.html",
        ] {
            assert_eq!(ipc_event(ID, origin, FOCUS_LOST), None);
            assert_eq!(ipc_event(ID, origin, "velocity:extension-options"), None);
        }
        assert_eq!(
            ipc_event(ID, &own, &"x".repeat(MAX_MESSAGE_BYTES + 1)),
            None
        );
    }

    #[test]
    fn sites_leave_the_popup_and_keep_the_real_gesture() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let sink = ViewSink::new(move |event| seen.borrow_mut().push(event));
        let mut request = cef_view::NavigationRequest {
            url: format!("chrome-extension://{ID}/popup.html"),
            main_frame: true,
            user_gesture: false,
            redirect: false,
            reload: false,
            back_forward: false,
        };
        assert!(navigate(ID, &request, &sink));
        assert!(events.borrow().is_empty());
        for gesture in [false, true] {
            request.url = "https://example.com/".into();
            request.user_gesture = gesture;
            assert!(!navigate(ID, &request, &sink));
            assert_eq!(
                events.borrow_mut().pop(),
                Some(ViewEvent::NewWindow {
                    url: request.url.clone(),
                    user_gesture: gesture,
                    mode: crate::webview::events::OpenMode::Foreground,
                })
            );
        }
        for forbidden in [
            "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/popup.html",
            "velocity-ui://localhost/toolbar.html",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            request.url = forbidden.into();
            assert!(!navigate(ID, &request, &sink));
            assert!(events.borrow().is_empty());
        }
    }

    #[test]
    fn subframes_stay_inside_popup_without_opening_tabs_or_escaping_sandbox() {
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let sink = ViewSink::new(move |event| seen.borrow_mut().push(event));
        let mut request = cef_view::NavigationRequest {
            url: "about:blank".into(),
            main_frame: false,
            user_gesture: false,
            redirect: false,
            reload: false,
            back_forward: false,
        };
        for allowed in [
            "about:blank",
            "about:srcdoc",
            &format!("chrome-extension://{ID}/frame.html"),
            "https://vault.example/widget",
        ] {
            request.url = allowed.into();
            assert!(
                navigate(ID, &request, &sink),
                "expected subframe {allowed} allowed"
            );
            assert!(events.borrow().is_empty());
        }
        for forbidden in [
            "chrome-extension://bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb/frame.html",
            "velocity-ui://localhost/toolbar.html",
            "file:///C:/Windows/win.ini",
            "javascript:alert(1)",
        ] {
            request.url = forbidden.into();
            assert!(
                !navigate(ID, &request, &sink),
                "expected subframe {forbidden} blocked"
            );
            assert!(events.borrow().is_empty());
        }
        assert!(FOCUS_SCRIPT.contains("document.hasFocus()"));
        assert!(FOCUS_SCRIPT.contains("IFRAME"));
    }

    #[test]
    fn ipc_forwards_own_origin_payloads_and_rejects_opaque_origins() {
        let own = format!("chrome-extension://{ID}/popup.html");
        assert_eq!(
            ipc_event(ID, &own, "velocity:extension-options"),
            Some(ViewEvent::Ipc {
                source_url: own.clone(),
                body: "velocity:extension-options".into(),
            })
        );
        for opaque in [
            "about:blank",
            "data:text/html,<script>",
            &format!("blob:chrome-extension://{ID}/1234"),
            "",
        ] {
            assert_eq!(ipc_event(ID, opaque, FOCUS_LOST), None, "{opaque:?}");
        }
    }
}
