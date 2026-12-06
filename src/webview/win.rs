//! WebView2-specific integration (Windows only).
//!
//! wry covers WebView creation, navigation and the message bridge. A browser
//! needs more from WebView2: keyboard accelerators while a page has focus,
//! navigation results, favicons, audio state, downloads with progress, site
//! permissions, external-protocol policy, tab suspension. Those are wired here
//! against the COM interfaces wry exposes.
//!
//! Every handler only converts the event to a [`ViewEvent`] (or answers from
//! state shared with the view); none of them touches browser state, because
//! they run re-entrantly inside the message loop.

use std::{
    cell::{Cell, RefCell},
    collections::HashMap,
    path::{Path, PathBuf},
    rc::Rc,
    time::{Duration, Instant},
};

use base64::Engine as _;
use webview2_com::{Microsoft::Web::WebView2::Win32::*, *};
use windows::{
    core::{Interface, BOOL, HSTRING, PCWSTR, PWSTR},
    Win32::{
        Foundation::{HWND, RECT},
        Graphics::Gdi::{CreateRoundRectRgn, DeleteObject, SetWindowRgn, HGDIOBJ},
        System::Com::{CoInitializeEx, IStream, COINIT_APARTMENTTHREADED},
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{GetKeyState, VK_CONTROL, VK_MENU, VK_SHIFT},
            Shell::SHCreateMemStream,
            WindowsAndMessaging::{
                DispatchMessageW, GetClientRect, GetWindowRect, MsgWaitForMultipleObjects,
                PeekMessageW, PostQuitMessage, SetWindowPos, TranslateMessage, HWND_TOP, MSG,
                PM_REMOVE, QS_ALLINPUT, SWP_NOACTIVATE, SWP_NOMOVE, SWP_NOSIZE, WM_QUIT, WM_TIMER,
            },
        },
    },
};
use wry::{WebView, WebViewExtWindows};

use super::{
    events::{DownloadEvent, ViewEvent},
    host::{ContentSettings, ContentShared, DataKinds, ViewSink},
};
use crate::{
    browser::{
        shortcuts::{self, KeyStroke},
        window::extension_popup::extension_window_permission,
    },
    navigation::errors::web_error_status as status,
    privacy::plan::{FilterOp, FilterPlan},
    security::{
        attribution::NavKind,
        url_policy::{decide_external, ExternalDecision},
    },
};

// The navigation module classifies errors by numeric status so that it can be
// tested on any platform; make sure its numbers are WebView2's.
const _: () = {
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN.0 == status::UNKNOWN);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_EXPIRED.0 == status::CERTIFICATE_EXPIRED);
    assert!(
        COREWEBVIEW2_WEB_ERROR_STATUS_CERTIFICATE_IS_INVALID.0 == status::CERTIFICATE_IS_INVALID
    );
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_SERVER_UNREACHABLE.0 == status::SERVER_UNREACHABLE);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_TIMEOUT.0 == status::TIMEOUT);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_ABORTED.0 == status::CONNECTION_ABORTED);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_CONNECTION_RESET.0 == status::CONNECTION_RESET);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_DISCONNECTED.0 == status::DISCONNECTED);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_CANNOT_CONNECT.0 == status::CANNOT_CONNECT);
    assert!(
        COREWEBVIEW2_WEB_ERROR_STATUS_HOST_NAME_NOT_RESOLVED.0 == status::HOST_NAME_NOT_RESOLVED
    );
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_OPERATION_CANCELED.0 == status::OPERATION_CANCELED);
    assert!(COREWEBVIEW2_WEB_ERROR_STATUS_REDIRECT_FAILED.0 == status::REDIRECT_FAILED);
    assert!(
        COREWEBVIEW2_WEB_ERROR_STATUS_VALID_PROXY_AUTHENTICATION_REQUIRED.0
            == status::VALID_PROXY_AUTHENTICATION_REQUIRED
    );
};

type WinResult<T> = windows::core::Result<T>;

/// Reads a COM out-string through `get` and frees it.
fn com_string(get: impl FnOnce(&mut PWSTR) -> WinResult<()>) -> String {
    let mut value = PWSTR::null();
    match get(&mut value) {
        Ok(()) => take_pwstr(value),
        Err(_) => String::new(),
    }
}

fn com_bool(get: impl FnOnce(&mut BOOL) -> WinResult<()>) -> bool {
    let mut value = BOOL::default();
    get(&mut value).is_ok() && value.as_bool()
}

fn log_failure(what: &str, result: WinResult<()>) {
    if let Err(err) = result {
        tracing::debug!(%err, what, "WebView2 call failed");
    }
}

fn key_down(vk: u16) -> bool {
    // SAFETY: GetKeyState has no preconditions.
    (unsafe { GetKeyState(i32::from(vk)) } as u16 & 0x8000) != 0
}

/// Runs this thread's message loop until `rx` yields a value or `timeout`
/// passes.
///
/// Timer messages are fetched explicitly on every round: `WM_TIMER` has the
/// lowest priority of all messages, and while a visible window keeps asking
/// to be painted (which the windowing library does while it is buffering
/// events) a plain `GetMessage` loop would never deliver one. The web engine
/// runs its delayed work off timers.
pub(crate) fn pump_until<T>(rx: &std::sync::mpsc::Receiver<T>, timeout: Duration) -> Option<T> {
    let deadline = Instant::now() + timeout;
    loop {
        if let Ok(value) = rx.try_recv() {
            return Some(value);
        }
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let wait_ms = remaining.as_millis().min(50) as u32;
        // SAFETY: ordinary message-loop calls on the current thread; `msg` is
        // a valid out-parameter.
        unsafe {
            let _ = MsgWaitForMultipleObjects(None, false, wait_ms, QS_ALLINPUT);
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, WM_TIMER, WM_TIMER, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            // A bounded batch, so a stream of paint requests cannot keep the
            // loop from re-checking the result and the deadline.
            for _ in 0..64 {
                if !PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                    break;
                }
                if msg.message == WM_QUIT {
                    // Not ours to consume: hand it back to the main loop.
                    PostQuitMessage(msg.wParam.0 as i32);
                    return None;
                }
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
}

/// Creates the WebView2 environment for a user data folder.
///
/// wry can create the environment itself, but it waits for the web engine
/// without a limit. Creating it here bounds the wait, so a runtime that does
/// not start becomes an error message instead of a frozen window.
pub fn create_environment(
    data_dir: &Path,
    browser_args: &str,
    extensions: bool,
    timeout: Duration,
) -> std::result::Result<ICoreWebView2Environment, String> {
    let started = Instant::now();
    // SAFETY: WebView2 needs a single-threaded apartment on the UI thread;
    // initializing it again is harmless.
    let _ = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
    let (tx, rx) =
        std::sync::mpsc::channel::<std::result::Result<ICoreWebView2Environment, String>>();
    let options = CoreWebView2EnvironmentOptions::default();
    // The browser's own documents are served under schemes of their own
    // (see `attach_bundle`). An origin with a scheme and a host, treated as
    // secure like https; and nobody but a document of the same scheme may
    // ask for anything under it.
    let schemes = [
        crate::navigation::UI_PROTOCOL,
        crate::navigation::INTERNAL_PROTOCOL,
    ]
    .into_iter()
    .map(|scheme| {
        let registration = CoreWebView2CustomSchemeRegistration::new(scheme.to_string());
        // SAFETY: setters on a registration owned by this closure.
        unsafe {
            registration.set_treat_as_secure(true);
            registration.set_has_authority_component(true);
            registration.set_allowed_origins(vec![format!("{scheme}://*")]);
        }
        Some(ICoreWebView2CustomSchemeRegistration::from(registration))
    })
    .collect();
    // SAFETY: setters on an options object owned by this function.
    unsafe {
        options.set_additional_browser_arguments(browser_args.to_string());
        // Off unless the profile has an extension to run: the engine then
        // neither loads nor accepts any.
        options.set_are_browser_extensions_enabled(extensions);
        options.set_scheme_registrations(schemes);
    }
    let handler = CreateCoreWebView2EnvironmentCompletedHandler::create(Box::new(
        move |error_code, environment| {
            let result = match (error_code, environment) {
                (Ok(()), Some(environment)) => Ok(environment),
                (Ok(()), None) => Err("the runtime returned no environment".to_string()),
                (Err(err), _) => Err(err.to_string()),
            };
            let _ = tx.send(result);
            Ok(())
        },
    ));
    // SAFETY: all arguments are valid for the duration of the call; the
    // handler keeps itself alive until it has run.
    unsafe {
        CreateCoreWebView2EnvironmentWithOptions(
            PCWSTR::null(),
            &HSTRING::from(data_dir.as_os_str()),
            &ICoreWebView2EnvironmentOptions::from(options),
            &handler,
        )
    }
    .map_err(|err| format!("the WebView2 Runtime refused to start: {err}"))?;
    match pump_until(&rx, timeout) {
        Some(Ok(environment)) => {
            tracing::debug!(
                elapsed_ms = started.elapsed().as_millis() as u64,
                "WebView2 environment created"
            );
            Ok(environment)
        }
        Some(Err(err)) => Err(format!("the WebView2 Runtime failed to start: {err}")),
        None => Err(format!(
            "the WebView2 Runtime did not start within {} s",
            timeout.as_secs()
        )),
    }
}

/// Serves a bundle of the browser's own documents to a WebView, under the
/// scheme of that bundle.
///
/// The schemes are the browser's own (registered with the environment), not
/// `https://<name>.localhost` as wry would have it: a document under a
/// scheme of its own is not a web page to anything that is granted "all
/// websites" - neither to the engine's own features for the web, nor to an
/// extension - and no network request is ever made for it.
///
/// Must be attached before the view is told to load one of these documents.
pub fn attach_bundle(webview: &WebView, bundle: crate::ui::Bundle) {
    log_failure("bundle handler", attach_bundle_inner(webview, bundle));
}

fn attach_bundle_inner(webview: &WebView, bundle: crate::ui::Bundle) -> WinResult<()> {
    let core = webview.webview();
    let environment = webview.environment();
    let prefix = format!("{}://", bundle.protocol());
    let mut token = 0i64;
    // SAFETY: registering a filter and an event handler on a live WebView;
    // the handler only reads the request and answers it.
    unsafe {
        core.AddWebResourceRequestedFilter(
            &HSTRING::from(format!("{prefix}*")),
            COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL,
        )?;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let request = args.Request()?;
                let uri = com_string(|v| request.Uri(v));
                // Requests of the web are for the other handlers.
                if !uri
                    .get(..prefix.len())
                    .is_some_and(|head| head.eq_ignore_ascii_case(&prefix))
                {
                    return Ok(());
                }
                let method = com_string(|v| request.Method(v));
                let fetch_dest = request.Headers().ok().and_then(|headers| {
                    let name = HSTRING::from("Sec-Fetch-Dest");
                    let mut present = BOOL::default();
                    headers.Contains(&name, &mut present).ok()?;
                    present
                        .as_bool()
                        .then(|| com_string(|v| headers.GetHeader(&name, v)))
                });
                let asset = crate::ui::serve(bundle, &uri, &method, fetch_dest.as_deref());
                let mut headers = format!("Content-Type: {}", asset.content_type);
                for (name, value) in &asset.headers {
                    headers.push_str("\r\n");
                    headers.push_str(name);
                    headers.push_str(": ");
                    headers.push_str(value);
                }
                let body = if asset.body.is_empty() {
                    None
                } else {
                    SHCreateMemStream(Some(&asset.body))
                };
                let reason = match asset.status {
                    200 => "OK",
                    403 => "Forbidden",
                    405 => "Method Not Allowed",
                    _ => "Not Found",
                };
                let response = environment.CreateWebResourceResponse(
                    body.as_ref(),
                    i32::from(asset.status),
                    &HSTRING::from(reason),
                    &HSTRING::from(headers),
                )?;
                args.SetResponse(&response)
            })),
            &mut token,
        )
    }
}

/// Routes browser keyboard shortcuts pressed while a WebView has focus.
///
/// `swallow_engine_keys` additionally suppresses the engine's own
/// accelerators (reload, print...) for which the browser has no command; used
/// by the UI WebViews.
fn attach_accelerators(
    webview: &WebView,
    sink: ViewSink,
    swallow_engine_keys: bool,
) -> WinResult<()> {
    let controller = webview.controller();
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live controller.
    unsafe {
        controller.add_AcceleratorKeyPressed(
            &AcceleratorKeyPressedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_KEY_EVENT_KIND::default();
                args.KeyEventKind(&mut kind)?;
                if kind != COREWEBVIEW2_KEY_EVENT_KIND_KEY_DOWN
                    && kind != COREWEBVIEW2_KEY_EVENT_KIND_SYSTEM_KEY_DOWN
                {
                    return Ok(());
                }
                let mut vk = 0u32;
                args.VirtualKey(&mut vk)?;
                let Some(stroke) = KeyStroke::from_vk(
                    vk,
                    key_down(VK_CONTROL.0),
                    key_down(VK_SHIFT.0),
                    key_down(VK_MENU.0),
                ) else {
                    return Ok(());
                };
                if let Some(command) = shortcuts::resolve(stroke) {
                    args.SetHandled(true)?;
                    sink.send(ViewEvent::Command(command));
                } else if swallow_engine_keys && shortcuts::is_engine_accelerator(stroke) {
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

/// Reports what the engine's find in page found, whenever it changes.
fn attach_find(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    // SAFETY: registering event handlers on a live WebView's find session.
    unsafe {
        let find = webview.webview().cast::<ICoreWebView2_28>()?.Find()?;
        let report = move |find: Option<ICoreWebView2Find>| {
            let Some(find) = find else { return Ok(()) };
            let (mut active, mut matches) = (0i32, 0i32);
            let _ = find.ActiveMatchIndex(&mut active);
            let _ = find.MatchCount(&mut matches);
            sink.send(ViewEvent::FindResult {
                active: u32::try_from(active).unwrap_or(0),
                matches: u32::try_from(matches).unwrap_or(0),
            });
            Ok(())
        };
        let on_count = report.clone();
        let mut token = 0i64;
        find.add_MatchCountChanged(
            &FindMatchCountChangedEventHandler::create(Box::new(move |find, _| on_count(find))),
            &mut token,
        )?;
        find.add_ActiveMatchIndexChanged(
            &FindActiveMatchIndexChangedEventHandler::create(Box::new(move |find, _| report(find))),
            &mut token,
        )
    }
}

/// Brings a WebView's container window above its siblings.
pub fn raise(webview: &WebView) {
    // SAFETY: the HWND belongs to the live WebView.
    unsafe {
        let _ = SetWindowPos(
            webview.hwnd(),
            Some(HWND_TOP),
            0,
            0,
            0,
            0,
            SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE,
        );
    }
}

/// WebView2 state owned by an extension's own window: just its downloads -
/// its permissions are decided on the spot, with nothing kept waiting (see
/// `attach_extension_popup_events`).
pub struct PopupExtras {
    downloads: Rc<RefCell<HashMap<u64, ICoreWebView2DownloadOperation>>>,
}

impl PopupExtras {
    pub fn control_download(&self, key: u64, action: DownloadControl) -> bool {
        let Some(operation) = self.downloads.borrow().get(&key).cloned() else {
            return false;
        };
        // SAFETY: plain method calls on a live download operation.
        unsafe {
            match action {
                DownloadControl::Pause => operation.Pause(),
                DownloadControl::Resume => operation.Resume(),
                DownloadControl::Cancel => operation.Cancel(),
                DownloadControl::Check => Ok(()),
            }
            .is_ok()
        }
    }

    /// Does the window's page own a download that is still running?
    pub fn has_active_downloads(&self) -> bool {
        !self.downloads.borrow().is_empty()
    }
}

pub fn attach_extension_popup(
    webview: &WebView,
    sink: ViewSink,
    spec: &super::host::ExtensionPopupSpec,
) -> PopupExtras {
    log_failure(
        "extension window settings",
        apply_extension_popup_settings(webview, spec),
    );
    log_failure(
        "extension window keys",
        attach_accelerators(webview, sink.clone(), true),
    );
    log_failure(
        "extension window links",
        attach_new_window(webview, sink.clone()),
    );
    log_failure(
        "extension window navigations",
        attach_extension_popup_navigation(webview, sink.clone()),
    );
    log_failure(
        "extension window menu",
        attach_extension_popup_menu(webview, sink.clone()),
    );
    // Its page saving a file ("Export", in a password or cookie manager) is
    // a real download, kept and shown exactly as a tab's - it used to be
    // cancelled outright, which left such a button doing nothing.
    let downloads = Rc::new(RefCell::new(HashMap::new()));
    log_failure(
        "extension window downloads",
        attach_downloads(
            webview,
            Rc::new(RefCell::new(spec.download_dir.clone())),
            // An extension's own window saves without asking: its page
            // has no browser window of its own to hold the dialog.
            Rc::new(Cell::new(false)),
            sink.clone(),
            downloads.clone(),
            Rc::new(RefCell::new(HashMap::new())),
        ),
    );
    log_failure(
        "extension window",
        attach_extension_popup_events(webview, sink),
    );
    PopupExtras { downloads }
}

fn apply_extension_popup_settings(
    webview: &WebView,
    spec: &super::host::ExtensionPopupSpec,
) -> WinResult<()> {
    // SAFETY: plain property setters on a live WebView.
    unsafe {
        let settings = webview.webview().Settings()?;
        // The message channel stays open for this window's own page only: the
        // host accepts a message only from the extension's own origin and
        // only the two exact signals in extension_popup.rs (a native file
        // dialog about to open, a passkey ceremony). Without the channel the
        // page's hooks could not report either, and the window would close on
        // the focus change of those dialogs.
        settings.SetIsWebMessageEnabled(true)?;
        settings.SetIsStatusBarEnabled(false)?;
        if let Ok(s4) = settings.cast::<ICoreWebView2Settings4>() {
            // What the user chose for forms holds here as in tabs.
            s4.SetIsPasswordAutosaveEnabled(spec.password_autosave)?;
            s4.SetIsGeneralAutofillEnabled(spec.general_autofill)?;
        }
        if let Ok(s9) = settings.cast::<ICoreWebView2Settings9>() {
            // Its page must not be able to declare parts of itself as the
            // window's drag regions - title bar, system menu and all (wry
            // enables this for every WebView), no more than a site in a tab.
            s9.SetIsNonClientRegionSupportEnabled(false)?;
        }
    }
    Ok(())
}

/// Follows the navigations of an extension's window. wry's handler, which
/// runs first (handlers run in the order they were added), keeps it on its
/// extension's pages; this one notes the latest navigation that handler let
/// start, so that the end of an earlier one - replaced by a newer one, or
/// never let start - is reported as superseded, not as the end of the page
/// it is loading. And where one it was not let make was going to, if that
/// is a site, is reported as a request for a tab, with whether the user
/// asked for it (a click) or its script did on its own.
fn attach_extension_popup_navigation(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    let core = webview.webview();
    let latest = Rc::new(Cell::new(0u64));
    let mut token = 0i64;
    // SAFETY: registering event handlers on a live WebView.
    unsafe {
        let started = latest.clone();
        let link_sink = sink.clone();
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                // Unreadable counts as "let start", as it did before this
                // handler: the window then closes if that navigation fails.
                if !com_bool(|v| args.Cancel(v)) {
                    let mut number = 0u64;
                    if args.NavigationId(&mut number).is_ok() {
                        started.set(number);
                    }
                    return Ok(());
                }
                let target = com_string(|v| args.Uri(v));
                if crate::navigation::is_web_url(&target) {
                    link_sink.send(ViewEvent::NewWindow {
                        url: target,
                        // Unreadable counts as "no gesture": the cautious side.
                        user_gesture: com_bool(|v| args.IsUserInitiated(v)),
                    });
                }
                Ok(())
            })),
            &mut token,
        )?;

        let done_sink = sink;
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |webview, args| {
                let (Some(webview), Some(args)) = (webview, args) else {
                    return Ok(());
                };
                let mut number = 0u64;
                let numbered = args.NavigationId(&mut number).is_ok();
                let current = latest.get();
                let mut error = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                let _ = args.WebErrorStatus(&mut error);
                done_sink.send(ViewEvent::NavResult {
                    url: com_string(|v| webview.Source(v)),
                    success: com_bool(|v| args.IsSuccess(v)),
                    error_status: error.0,
                    http_status: 0,
                    superseded: numbered && current != 0 && number != current,
                    engine_error_page: false,
                });
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// Puts an entry of the browser's in the place of the engine's "Inspect" in
/// the context menu of an extension's window: the same words, but the
/// browser is told when it is chosen (as `Command::DevTools`), and opens
/// the window's developer tools itself - knowing that they will take the
/// focus, which must not close the window they inspect.
fn attach_extension_popup_menu(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    use crate::browser::commands::Command;

    let core = webview.webview().cast::<ICoreWebView2_11>()?;
    let environment = webview.environment().cast::<ICoreWebView2Environment9>()?;
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView; the COM calls
    // inside it are made on objects the engine passes to the handler.
    unsafe {
        core.add_ContextMenuRequested(
            &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let items = args.MenuItems()?;
                let mut count = 0u32;
                items.Count(&mut count)?;
                for index in 0..count {
                    let item = items.GetValueAtIndex(index)?;
                    if com_string(|v| item.Name(v)) != "inspectElement" {
                        continue;
                    }
                    let inspect = environment.CreateContextMenuItem(
                        &HSTRING::from(com_string(|v| item.Label(v))),
                        None::<&IStream>,
                        COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND,
                    )?;
                    let chosen = sink.clone();
                    let mut token = 0i64;
                    inspect.add_CustomItemSelected(
                        &CustomItemSelectedEventHandler::create(Box::new(move |_, _| {
                            chosen.send(ViewEvent::Command(Command::DevTools));
                            Ok(())
                        })),
                        &mut token,
                    )?;
                    items.RemoveValueAtIndex(index)?;
                    items.InsertValueAtIndex(index, &inspect)?;
                    break;
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

/// What the engine has of the settings of an extension's window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PopupSettings {
    /// What it paints behind a page that paints no background.
    pub background: (u8, u8, u8, u8),
    /// Its page may declare drag regions of the window.
    pub drag_regions: bool,
    pub general_autofill: bool,
    pub password_autosave: bool,
}

/// Reads back what the engine has of the settings of an extension's window
/// (the self-test), or None if a runtime too old to say.
pub fn popup_settings(webview: &WebView) -> Option<PopupSettings> {
    // SAFETY: plain property getters on a live WebView.
    unsafe {
        let mut color = COREWEBVIEW2_COLOR::default();
        webview
            .controller()
            .cast::<ICoreWebView2Controller2>()
            .ok()?
            .DefaultBackgroundColor(&mut color)
            .ok()?;
        let settings = webview.webview().Settings().ok()?;
        let s4 = settings.cast::<ICoreWebView2Settings4>().ok()?;
        let s9 = settings.cast::<ICoreWebView2Settings9>().ok()?;
        Some(PopupSettings {
            background: (color.R, color.G, color.B, color.A),
            drag_regions: com_bool(|v| s9.IsNonClientRegionSupportEnabled(v)),
            general_autofill: com_bool(|v| s4.IsGeneralAutofillEnabled(v)),
            password_autosave: com_bool(|v| s4.IsPasswordAutosaveEnabled(v)),
        })
    }
}

/// Where a view is: its rectangle `(x, y, width, height)` in its parent's
/// client area, and whether it is the topmost of the parent's child windows
/// at its middle (nothing of the browser's covers it there), in physical
/// pixels.
pub type Placement = ((i32, i32, i32, i32), bool);

/// Where a view is, as Windows has it (the self-test).
pub fn placement(webview: &WebView, parent: HWND) -> Option<Placement> {
    use windows::Win32::{
        Foundation::POINT,
        Graphics::Gdi::ClientToScreen,
        UI::WindowsAndMessaging::{ChildWindowFromPointEx, CWP_SKIPINVISIBLE},
    };
    let mut rect = RECT::default();
    let mut origin = POINT::default();
    // SAFETY: both handles are live windows of this process; the out
    // parameters are valid.
    unsafe {
        GetWindowRect(webview.hwnd(), &mut rect).ok()?;
        if !ClientToScreen(parent, &mut origin).as_bool() {
            return None;
        }
        let (x, y) = (rect.left - origin.x, rect.top - origin.y);
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let middle = POINT {
            x: x + width / 2,
            y: y + height / 2,
        };
        let topmost = ChildWindowFromPointEx(parent, middle, CWP_SKIPINVISIBLE) == webview.hwnd();
        Some(((x, y, width, height), topmost))
    }
}

/// Wires what the window itself needs: its focus coming and going, its
/// closing, a crashed engine process, and permissions - decided on the
/// spot, since a window this short-lived gets no infobar of its own (see
/// `extension_window_permission`). Its downloads go through `attach_downloads`
/// instead, called separately in `attach_extension_popup`, since they are
/// kept and shown exactly like a tab's.
fn attach_extension_popup_events(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    let core = webview.webview();
    let controller = webview.controller();
    let mut token = 0i64;
    // SAFETY: event handlers of a live WebView.
    unsafe {
        let got_sink = sink.clone();
        controller.add_GotFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                got_sink.send(ViewEvent::Focused { by_browser: false });
                Ok(())
            })),
            &mut token,
        )?;
        let lost_sink = sink.clone();
        controller.add_LostFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                lost_sink.send(ViewEvent::FocusLost);
                Ok(())
            })),
            &mut token,
        )?;

        let close_sink = sink.clone();
        core.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                close_sink.send(ViewEvent::CloseRequested);
                Ok(())
            })),
            &mut token,
        )?;

        let perm_sink = sink.clone();
        let failed_sink = sink;
        core.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                failed_sink.send(ViewEvent::ProcessFailed {
                    kind: process_failed_kind_name(kind).to_string(),
                });
                Ok(())
            })),
            &mut token,
        )?;

        core.add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                    let _ = args3.SetSavesInProfile(false);
                }
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                args.PermissionKind(&mut kind)?;
                let user_initiated = com_bool(|v| args.IsUserInitiated(v));
                let kind = permission_kind_name(kind);
                let allowed = extension_window_permission(kind, user_initiated);
                if allowed && kind == "file_access" {
                    // Chromium answers this grant with its own native file
                    // dialog, which takes the focus next: not a reason to
                    // close the window (`on_extension_popup_event`).
                    perm_sink.send(ViewEvent::FileDialogOpening);
                }
                let state = if allowed {
                    COREWEBVIEW2_PERMISSION_STATE_ALLOW
                } else {
                    COREWEBVIEW2_PERMISSION_STATE_DENY
                };
                args.SetState(state)
            })),
            &mut token,
        )?;
    }
    Ok(())
}

fn attach_ui_context_menu(webview: &WebView) -> WinResult<()> {
    let core = webview.webview().cast::<ICoreWebView2_11>()?;
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView; the COM calls
    // inside it are made on objects the engine passes to the handler.
    unsafe {
        core.add_ContextMenuRequested(
            &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let target = args.ContextMenuTarget()?;
                if !com_bool(|v| target.IsEditable(v)) {
                    args.SetHandled(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    Ok(())
}

/// Lets the browser's own interface read the clipboard ("Paste and go" in
/// the address bar's menu). A UI view only ever shows the browser's own
/// documents (its navigation handler allows nothing else), so this is not a
/// grant to any site; everything else is left to the engine's defaults.
fn attach_ui_permissions(webview: &WebView) -> WinResult<()> {
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView.
    unsafe {
        webview.webview().add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                args.PermissionKind(&mut kind)?;
                if kind == COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ {
                    if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                        let _ = args3.SetSavesInProfile(false);
                    }
                    args.SetState(COREWEBVIEW2_PERMISSION_STATE_ALLOW)?;
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

pub fn attach_ui(webview: &WebView, sink: ViewSink) {
    log_failure("ui accelerators", attach_accelerators(webview, sink, true));
    log_failure("ui context menu", attach_ui_context_menu(webview));
    log_failure("ui permissions", attach_ui_permissions(webview));
}

/// Clips the window to the same rounded corners its own page draws around
/// itself, so the plain rectangle WebView2 gives a child control does not
/// show its sharp corners past that curve - all that was left visible
/// before, since only the page's own border was ever rounded. Call again
/// on every resize: a region fits one size, and a popup is resized as its
/// page is measured.
pub fn round_window_corners(webview: &WebView, radius_dip: f64) {
    // SAFETY: GDI calls against the live child HWND this webview owns.
    unsafe {
        let hwnd = webview.hwnd();
        let mut rect = RECT::default();
        if GetClientRect(hwnd, &mut rect).is_err() {
            return;
        }
        let dpi = GetDpiForWindow(hwnd);
        // The last two arguments of `CreateRoundRectRgn` are the full
        // width and height of the ellipse that rounds each corner, not
        // its radius - so twice the radius, in this window's own pixels.
        let ellipse = 2 * super::host::physical_radius_px(radius_dip, dpi);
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
        // `SetWindowRgn` takes ownership of the region once it accepts it;
        // only a region it refused is still this call's to free.
        if SetWindowRgn(hwnd, Some(region), true) == 0 {
            let _ = DeleteObject(HGDIOBJ::from(region));
        }
    }
}

pub fn stop(webview: &WebView) {
    // SAFETY: plain method call on a live WebView.
    log_failure("stop", unsafe { webview.webview().Stop() });
}

/// Reloads ignoring the HTTP cache. Returns false if the request could not
/// be issued (the caller then does a normal reload).
pub fn hard_reload(webview: &WebView) -> bool {
    // SAFETY: plain method call on a live WebView.
    unsafe {
        webview
            .webview()
            .CallDevToolsProtocolMethod(
                &HSTRING::from("Page.reload"),
                &HSTRING::from(r#"{"ignoreCache":true}"#),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(()))),
            )
            .is_ok()
    }
}

pub fn set_muted(webview: &WebView, muted: bool) -> bool {
    // SAFETY: plain method calls on a live WebView.
    unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_8>()
            .and_then(|w| w.SetIsMuted(muted))
            .is_ok()
    }
}

/// Asks WebView2 to suspend the page. Whether it did comes later, on this
/// thread, to `answered`: the engine refuses when the page must keep
/// running (it is visible, for one). Returns false when the request could
/// not be made at all; `answered` is then never called.
pub fn suspend(webview: &WebView, answered: impl FnOnce(bool) + 'static) -> bool {
    // SAFETY: plain method calls on a live WebView.
    unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_3>()
            .and_then(|w| {
                w.TrySuspend(&TrySuspendCompletedHandler::create(Box::new(
                    move |result, suspended| {
                        answered(result.is_ok() && suspended);
                        Ok(())
                    },
                )))
            })
            .is_ok()
    }
}

pub fn resume(webview: &WebView) {
    // SAFETY: plain method calls on a live WebView.
    unsafe {
        if let Ok(w) = webview.webview().cast::<ICoreWebView2_3>() {
            if com_bool(|v| w.IsSuspended(v)) {
                log_failure("resume", w.Resume());
            }
        }
    }
}

pub fn set_low_memory(webview: &WebView, low: bool) {
    let level = if low {
        wry::MemoryUsageLevel::Low
    } else {
        wry::MemoryUsageLevel::Normal
    };
    let _ = webview.set_memory_usage_level(level);
}

/// A view's outer rectangle `(x, y, width, height)` and its parent's client
/// size `(width, height)`, in physical pixels.
pub type Geometry = ((i32, i32, i32, i32), (i32, i32));

/// Outer rectangle of a WebView's container and the parent's client size, in
/// physical pixels (diagnostics and the self-test).
pub fn geometry(webview: &WebView, parent: HWND) -> Option<Geometry> {
    let mut rect = RECT::default();
    let mut client = RECT::default();
    // SAFETY: both handles are live windows of this process.
    unsafe {
        GetWindowRect(webview.hwnd(), &mut rect).ok()?;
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

/// Whether a view's window is visible (shown, and its parent too).
pub fn is_shown(webview: &WebView) -> bool {
    // SAFETY: a plain query on a live window of this process.
    unsafe { windows::Win32::UI::WindowsAndMessaging::IsWindowVisible(webview.hwnd()).as_bool() }
}

/// Largest favicon accepted from a page.
const MAX_FAVICON_BYTES: usize = 96 * 1024;

fn read_stream(stream: &IStream, limit: usize) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let mut buffer = [0u8; 4096];
    loop {
        let mut read = 0u32;
        // SAFETY: the buffer outlives the call and its length is passed.
        unsafe {
            stream
                .Read(
                    buffer.as_mut_ptr() as *mut _,
                    buffer.len() as u32,
                    Some(&mut read),
                )
                .ok()
                .ok()?;
        }
        if read == 0 {
            break;
        }
        out.extend_from_slice(&buffer[..read as usize]);
        if out.len() > limit {
            return None;
        }
    }
    Some(out)
}

/// WebView2 state owned by a content view.
pub struct ContentExtras {
    downloads: Rc<RefCell<HashMap<u64, ICoreWebView2DownloadOperation>>>,
    permissions: Rc<RefCell<HashMap<u64, PendingPermission>>>,
    menus: Rc<RefCell<HashMap<u64, PendingMenu>>>,
    /// Downloads waiting for the user to choose where they are saved.
    saves: PendingSaves,
    pub(super) filters: Rc<RequestFilters>,
    /// The text of the engine's find session in progress, if one is.
    find_term: RefCell<Option<String>>,
}

struct PendingPermission {
    args: ICoreWebView2PermissionRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

/// A page context menu the browser is showing in its own popup; the engine
/// waits for the choice.
struct PendingMenu {
    args: ICoreWebView2ContextMenuRequestedEventArgs,
    deferral: ICoreWebView2Deferral,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DownloadControl {
    Pause,
    Resume,
    Cancel,
    /// Changes nothing: is the download there?
    Check,
}

/// Calls `method` of the engine's DevTools protocol on `webview`, inside
/// the process - no debugging port is opened, nothing outside the browser
/// can reach it. Only the self-test uses it (a virtual authenticator to
/// test WebAuthn with); `done` gets the answer's JSON or the error.
pub fn devtools_call(
    webview: &WebView,
    method: &str,
    params: &str,
    done: impl FnOnce(std::result::Result<String, String>) + 'static,
) {
    let done = Rc::new(RefCell::new(Some(done)));
    let answered = done.clone();
    let handler = CallDevToolsProtocolMethodCompletedHandler::create(Box::new(
        move |result: windows::core::Result<()>, json: String| {
            if let Some(done) = answered.borrow_mut().take() {
                done(result.map(|()| json).map_err(|err| err.message()));
            }
            Ok(())
        },
    ));
    // SAFETY: a call on a live WebView; the strings live for the call.
    let asked = unsafe {
        webview.webview().CallDevToolsProtocolMethod(
            &HSTRING::from(method),
            &HSTRING::from(params),
            &handler,
        )
    };
    if let Err(err) = asked {
        if let Some(done) = done.borrow_mut().take() {
            done(Err(err.message()));
        }
    }
}

/// Is the engine's own downloads window open over `webview`? `None` if this
/// engine has none.
pub fn download_dialog_open(webview: &WebView) -> Option<bool> {
    // SAFETY: a plain property read on a live WebView.
    unsafe {
        let core = webview.webview().cast::<ICoreWebView2_9>().ok()?;
        Some(com_bool(|v| core.IsDefaultDownloadDialogOpen(v)))
    }
}

/// Closes the engine's own downloads window over `webview`, if it is open.
/// The browser no longer asks for it: should it still be opening (asked
/// for a moment ago), it is closed as it opens (see `DIALOG_ASKED`).
pub fn close_download_dialog(webview: &WebView) {
    DIALOG_ASKED.with(|asked| asked.set(false));
    // SAFETY: a plain call on a live WebView.
    unsafe {
        if let Ok(core) = webview.webview().cast::<ICoreWebView2_9>() {
            let was = com_bool(|v| core.IsDefaultDownloadDialogOpen(v));
            let result = core.CloseDefaultDownloadDialog();
            if was {
                note_dialog(format!(
                    "close asked: {}",
                    result.map_or_else(|err| err.message(), |()| "ok".into())
                ));
            }
        }
    }
}

/// What became of the engine's downloads window: since when, and each
/// thing with when it first happened and how many times in a row.
type DialogTrace = (Option<std::time::Instant>, Vec<(u128, String, u32)>);

thread_local! {
    /// What became of the engine's downloads window lately: asked open,
    /// asked closed, reported open or closed. For the self-test's report
    /// when that window does not do as asked.
    static DIALOG_TRACE: RefCell<DialogTrace> = const { RefCell::new((None, Vec::new())) };
}

fn note_dialog(what: String) {
    DIALOG_TRACE.with(|trace| {
        let mut trace = trace.borrow_mut();
        let start = *trace.0.get_or_insert_with(std::time::Instant::now);
        if let Some(last) = trace.1.last_mut().filter(|last| last.1 == what) {
            last.2 += 1;
            return;
        }
        if trace.1.len() >= 24 {
            trace.1.remove(0);
        }
        trace.1.push((start.elapsed().as_millis(), what, 1));
    });
}

/// The latest of what became of the engine's downloads window (see
/// `DIALOG_TRACE`).
pub fn download_dialog_trace() -> Vec<String> {
    DIALOG_TRACE.with(|trace| {
        trace
            .borrow()
            .1
            .iter()
            .map(|(at, what, times)| format!("{at} ms {what} x{times}"))
            .collect()
    })
}

thread_local! {
    /// The browser asked for the engine's own downloads window (the user's
    /// "Review"): the one time it opens, it stays. Opened by the engine of
    /// itself, as a program it holds for a decision starts downloading, it
    /// is closed at once - the browser's own downloads list is shown then,
    /// and two lists of downloads over each other were the result.
    static DIALOG_ASKED: Cell<bool> = const { Cell::new(false) };
}

/// Keeps the engine's own downloads window to the times the browser asks
/// for it (see `DIALOG_ASKED`).
fn keep_download_dialog_to_asked(webview: &ICoreWebView2) {
    // SAFETY: registering an event handler on a live WebView.
    unsafe {
        let Ok(core) = webview.cast::<ICoreWebView2_9>() else {
            return;
        };
        let mut token = 0i64;
        let _ = core.add_IsDefaultDownloadDialogOpenChanged(
            &IsDefaultDownloadDialogOpenChangedEventHandler::create(Box::new(|sender, _| {
                let Some(sender) = sender else {
                    return Ok(());
                };
                let Ok(core) = sender.cast::<ICoreWebView2_9>() else {
                    return Ok(());
                };
                let open = com_bool(|v| core.IsDefaultDownloadDialogOpen(v));
                note_dialog(format!(
                    "reported {}, asked for: {}",
                    if open { "open" } else { "closed" },
                    DIALOG_ASKED.with(Cell::get)
                ));
                if !open {
                    DIALOG_ASKED.with(|asked| asked.set(false));
                } else if !DIALOG_ASKED.with(Cell::get) {
                    let _ = core.CloseDefaultDownloadDialog();
                }
                Ok(())
            })),
            &mut token,
        );
    }
}

/// A picture of what `webview` shows, as PNG: `done` gets its bytes, or why
/// there are none. Only what the engine has drawn of the page - in the
/// view's size - and nothing is sent anywhere.
pub fn capture_png(
    webview: &WebView,
    done: impl FnOnce(std::result::Result<Vec<u8>, String>) + 'static,
) {
    use windows::Win32::System::Com::{IStream, STATFLAG_NONAME, STREAM_SEEK_SET};
    use windows::Win32::UI::Shell::SHCreateMemStream;
    // SAFETY: COM calls on a live WebView and on a stream made here, which
    // the completion handler keeps until it has read it.
    unsafe {
        let Some(stream): Option<IStream> = SHCreateMemStream(None) else {
            done(Err("no stream for the picture".into()));
            return;
        };
        let done = RefCell::new(Some(done));
        let kept = stream.clone();
        let handler = CapturePreviewCompletedHandler::create(Box::new(move |result| {
            let Some(done) = done.borrow_mut().take() else {
                return Ok(());
            };
            if let Err(err) = result {
                done(Err(err.message()));
                return Ok(());
            }
            let read = (|| -> windows::core::Result<Vec<u8>> {
                let mut stat = Default::default();
                kept.Stat(&mut stat, STATFLAG_NONAME)?;
                kept.Seek(0, STREAM_SEEK_SET, None)?;
                let size = usize::try_from(stat.cbSize).unwrap_or(0);
                let mut bytes = vec![0u8; size];
                let mut got = 0u32;
                kept.Read(bytes.as_mut_ptr().cast(), size as u32, Some(&mut got))
                    .ok()?;
                bytes.truncate(got as usize);
                Ok(bytes)
            })();
            done(read.map_err(|err| err.message()));
            Ok(())
        }));
        if let Err(err) = webview.webview().CapturePreview(
            COREWEBVIEW2_CAPTURE_PREVIEW_IMAGE_FORMAT_PNG,
            &stream,
            &handler,
        ) {
            tracing::warn!(error = %err.message(), "the page's picture could not be asked for");
        }
    }
}

/// Opens the engine's own downloads window over `webview` (see
/// `DownloadAction::Review`). False if this engine has none.
pub fn open_download_dialog(webview: &WebView) -> bool {
    DIALOG_ASKED.with(|asked| asked.set(true));
    note_dialog("open asked".into());
    // SAFETY: a plain call on a live WebView.
    unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_9>()
            .and_then(|core| core.OpenDefaultDownloadDialog())
            .is_ok()
    }
}

impl ContentExtras {
    /// Finds `text` in the page with the engine's own find (WebView2
    /// Runtime 1.0.2849 and later): every match highlighted, the next or
    /// previous one selected, and the count reported (`ViewEvent::
    /// FindResult`). The same text again moves on to the next match. False
    /// when the engine has no such find: the caller falls back.
    pub fn find(&self, webview: &WebView, text: &str, backwards: bool) -> bool {
        // SAFETY: plain method calls on a live WebView and its find session.
        let found = unsafe {
            (|| -> WinResult<()> {
                let find = webview.webview().cast::<ICoreWebView2_28>()?.Find()?;
                if self.find_term.borrow().as_deref() == Some(text) {
                    return if backwards {
                        find.FindPrevious()
                    } else {
                        find.FindNext()
                    };
                }
                let options = webview
                    .environment()
                    .cast::<ICoreWebView2Environment15>()?
                    .CreateFindOptions()?;
                options.SetFindTerm(&HSTRING::from(text))?;
                options.SetIsCaseSensitive(false)?;
                options.SetShouldMatchWord(false)?;
                options.SetShouldHighlightAllMatches(true)?;
                // The browser has its own find bar.
                options.SetSuppressDefaultFindDialog(true)?;
                find.Start(
                    &options,
                    &FindStartCompletedHandler::create(Box::new(|_| Ok(()))),
                )
            })()
        };
        match found {
            Ok(()) => {
                *self.find_term.borrow_mut() = Some(text.to_string());
                true
            }
            Err(_) => {
                *self.find_term.borrow_mut() = None;
                false
            }
        }
    }

    /// A new document: whatever find session there was ended with the old
    /// one, and the next find starts a new one.
    pub fn find_forget(&self) {
        self.find_term.borrow_mut().take();
    }

    /// Ends the engine's find session (its highlights go with it). False
    /// when there was none to end.
    pub fn find_stop(&self, webview: &WebView) -> bool {
        if self.find_term.borrow_mut().take().is_none() {
            return false;
        }
        // SAFETY: plain method calls on a live WebView and its find session.
        unsafe {
            webview
                .webview()
                .cast::<ICoreWebView2_28>()
                .and_then(|core| core.Find())
                .and_then(|find| find.Stop())
                .is_ok()
        }
    }

    pub fn control_download(&self, key: u64, action: DownloadControl) -> bool {
        let Some(operation) = self.downloads.borrow().get(&key).cloned() else {
            return false;
        };
        // SAFETY: plain method calls on a live download operation.
        unsafe {
            match action {
                DownloadControl::Pause => operation.Pause(),
                DownloadControl::Resume => operation.Resume(),
                DownloadControl::Cancel => operation.Cancel(),
                DownloadControl::Check => Ok(()),
            }
            .is_ok()
        }
    }

    pub fn has_active_downloads(&self) -> bool {
        !self.downloads.borrow().is_empty()
    }

    /// Settles a download waiting for its place: saved at `path`, or
    /// cancelled when the user closed the dialog (`None`).
    pub fn resolve_download_path(&self, request: u64, path: Option<PathBuf>) {
        let Some(pending) = self.saves.borrow_mut().remove(&request) else {
            return;
        };
        // SAFETY: the args and deferral are kept alive by `pending`, on the
        // engine's thread.
        unsafe {
            match path {
                Some(path) => {
                    let begun = pending.args.DownloadOperation().and_then(|operation| {
                        pending.tracker.begin(&pending.args, &operation, path)
                    });
                    if begun.is_err() {
                        let _ = pending.args.SetCancel(true);
                    }
                    log_failure("download start", begun);
                }
                None => log_failure("download cancel", pending.args.SetCancel(true)),
            }
            log_failure("download deferral", pending.deferral.Complete());
        }
    }

    /// Answers a pending permission request. `None` leaves the decision to
    /// the engine's default (deny for most kinds without a prompt).
    pub fn resolve_permission(&self, request: u64, allow: Option<bool>) {
        let Some(pending) = self.permissions.borrow_mut().remove(&request) else {
            return;
        };
        // SAFETY: the args and deferral are kept alive by `pending`.
        unsafe {
            let state = match allow {
                Some(true) => COREWEBVIEW2_PERMISSION_STATE_ALLOW,
                Some(false) => COREWEBVIEW2_PERMISSION_STATE_DENY,
                None => COREWEBVIEW2_PERMISSION_STATE_DEFAULT,
            };
            log_failure("permission state", pending.args.SetState(state));
            log_failure("permission deferral", pending.deferral.Complete());
        }
    }
}

impl ContentExtras {
    /// Settles a page context menu: `item` is the engine command the user
    /// chose, `None` when the menu was dismissed or the choice was one of
    /// the browser's own entries.
    pub fn select_context_menu_item(&self, request: u64, item: Option<i32>) {
        let Some(pending) = self.menus.borrow_mut().remove(&request) else {
            return;
        };
        // SAFETY: the args and deferral are kept alive by `pending`.
        unsafe {
            if let Some(id) = item {
                log_failure("menu command", pending.args.SetSelectedCommandId(id));
            }
            log_failure("menu deferral", pending.deferral.Complete());
        }
    }
}

impl Drop for ContentExtras {
    fn drop(&mut self) {
        // Never leave the engine waiting on a deferral.
        let pending: Vec<u64> = self.permissions.borrow().keys().copied().collect();
        for request in pending {
            self.resolve_permission(request, Some(false));
        }
        let menus: Vec<u64> = self.menus.borrow().keys().copied().collect();
        for request in menus {
            self.select_context_menu_item(request, None);
        }
        let saves: Vec<u64> = self.saves.borrow().keys().copied().collect();
        for request in saves {
            self.resolve_download_path(request, None);
        }
    }
}

fn permission_kind_name(kind: COREWEBVIEW2_PERMISSION_KIND) -> &'static str {
    match kind {
        COREWEBVIEW2_PERMISSION_KIND_MICROPHONE => "microphone",
        COREWEBVIEW2_PERMISSION_KIND_CAMERA => "camera",
        COREWEBVIEW2_PERMISSION_KIND_GEOLOCATION => "geolocation",
        COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS => "notifications",
        COREWEBVIEW2_PERMISSION_KIND_OTHER_SENSORS => "sensors",
        COREWEBVIEW2_PERMISSION_KIND_CLIPBOARD_READ => "clipboard_read",
        COREWEBVIEW2_PERMISSION_KIND_MULTIPLE_AUTOMATIC_DOWNLOADS => "automatic_downloads",
        COREWEBVIEW2_PERMISSION_KIND_FILE_READ_WRITE => "file_access",
        COREWEBVIEW2_PERMISSION_KIND_AUTOPLAY => "autoplay",
        COREWEBVIEW2_PERMISSION_KIND_LOCAL_FONTS => "local_fonts",
        COREWEBVIEW2_PERMISSION_KIND_MIDI_SYSTEM_EXCLUSIVE_MESSAGES => "midi",
        COREWEBVIEW2_PERMISSION_KIND_WINDOW_MANAGEMENT => "window_management",
        _ => "other",
    }
}

fn process_failed_kind_name(kind: COREWEBVIEW2_PROCESS_FAILED_KIND) -> &'static str {
    match kind {
        COREWEBVIEW2_PROCESS_FAILED_KIND_BROWSER_PROCESS_EXITED => "browser",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_EXITED => "renderer",
        COREWEBVIEW2_PROCESS_FAILED_KIND_RENDER_PROCESS_UNRESPONSIVE => "renderer_unresponsive",
        COREWEBVIEW2_PROCESS_FAILED_KIND_FRAME_RENDER_PROCESS_EXITED => "frame_renderer",
        COREWEBVIEW2_PROCESS_FAILED_KIND_GPU_PROCESS_EXITED => "gpu",
        COREWEBVIEW2_PROCESS_FAILED_KIND_UTILITY_PROCESS_EXITED => "utility",
        _ => "other",
    }
}

/// Wires the WebView2 events of a content view.
pub fn attach_content(
    webview: &WebView,
    shared: Rc<ContentShared>,
    sink: ViewSink,
    settings: &ContentSettings,
) -> ContentExtras {
    let extras = ContentExtras {
        downloads: Rc::new(RefCell::new(HashMap::new())),
        saves: Rc::new(RefCell::new(HashMap::new())),
        permissions: Rc::new(RefCell::new(HashMap::new())),
        menus: Rc::new(RefCell::new(HashMap::new())),
        filters: Rc::new(RequestFilters::new(webview)),
        find_term: RefCell::new(None),
    };
    log_failure("find", attach_find(webview, sink.clone()));
    // Individual features degrade independently: an older runtime that lacks
    // one interface must not cost the others.
    log_failure("settings", apply_settings(webview, settings));
    log_failure(
        "accelerators",
        attach_accelerators(webview, sink.clone(), false),
    );
    log_failure(
        "navigation events",
        attach_navigation(webview, shared.clone(), sink.clone()),
    );
    log_failure(
        "navigation kinds",
        attach_navigation_kind(webview, shared.clone(), sink.clone()),
    );
    log_failure(
        "page state events",
        attach_page_state(webview, shared.clone(), sink.clone()),
    );
    log_failure("favicon", attach_favicon(webview, sink.clone()));
    let blocking_shared = shared.clone();
    let external_shared = shared.clone();
    let shared_filter = shared.filter.clone();
    log_failure(
        "downloads",
        attach_downloads(
            webview,
            shared.download_dir.clone(),
            shared.ask_download_location.clone(),
            sink.clone(),
            extras.downloads.clone(),
            extras.saves.clone(),
        ),
    );
    log_failure(
        "permissions",
        attach_permissions(
            webview,
            sink.clone(),
            extras.permissions.clone(),
            settings.block_notification_requests,
        ),
    );
    let external = attach_external(webview, sink.clone());
    external_shared.external_policy.set(external.is_ok());
    log_failure("external protocols", external);
    log_failure("new windows", attach_new_window(webview, sink.clone()));
    log_failure(
        "context menu",
        attach_context_menu(webview, sink.clone(), extras.menus.clone()),
    );
    log_failure(
        "content filter",
        attach_blocking(webview, blocking_shared, sink.clone()),
    );
    extras.filters.start(&shared_filter);
    log_failure(
        "tracking prevention",
        set_tracking_prevention(webview, settings.tracking),
    );
    log_failure("runtime updates", attach_runtime_updates(webview, sink));
    extras
}

fn apply_settings(webview: &WebView, settings: &ContentSettings) -> WinResult<()> {
    let core = webview.webview();
    // SAFETY: plain property setters on a live WebView.
    unsafe {
        let s = core.Settings()?;
        // Show link targets on hover, like every browser.
        s.SetIsStatusBarEnabled(true)?;
        // The browser shows its own error page (see `NavResult`).
        s.SetIsBuiltInErrorPageEnabled(false)?;
        if let Ok(s4) = s.cast::<ICoreWebView2Settings4>() {
            s4.SetIsPasswordAutosaveEnabled(settings.password_autosave)?;
            s4.SetIsGeneralAutofillEnabled(settings.general_autofill)?;
        }
        if let Ok(s8) = s.cast::<ICoreWebView2Settings8>() {
            // SmartScreen reputation checks for sites and downloads stay on.
            s8.SetIsReputationCheckingRequired(true)?;
        }
        if let Ok(s9) = s.cast::<ICoreWebView2Settings9>() {
            // Web pages must not be able to declare parts of themselves as
            // window drag regions (wry enables this for every WebView).
            s9.SetIsNonClientRegionSupportEnabled(false)?;
        }
    }
    Ok(())
}

/// Completes the navigation policy with what only the engine knows: how a
/// navigation came about.
///
/// The policy itself runs in the handler wry registered when the view was
/// built, which is given the target address and nothing else. For one case
/// that is not enough: the address of an internal page this view has shown
/// before may be returned to by a step through the history or a reload, but
/// must not be reachable by a link, a script or a redirect. That handler
/// leaves the question open; this one, called right after it for the same
/// event (handlers run in the order they were added), answers it - and
/// cancels the navigation unless the engine says it is a return.
fn attach_navigation_kind(
    webview: &WebView,
    shared: Rc<ContentShared>,
    sink: ViewSink,
) -> WinResult<()> {
    let core = webview.webview();
    let mut token = 0i64;
    let handler_shared = shared.clone();
    // SAFETY: registering an event handler on a live WebView.
    unsafe {
        core.add_NavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut number = 0u64;
                if args.NavigationId(&mut number).is_ok() {
                    handler_shared.latest_navigation.set(number);
                }
                let target = com_string(|v| args.Uri(v));
                // Unreadable means "redirected": the cautious answer.
                let mut redirected = BOOL(1);
                if args.IsRedirected(&mut redirected).is_err() {
                    redirected = BOOL(1);
                }
                let kind = match args.cast::<ICoreWebView2NavigationStartingEventArgs3>() {
                    Ok(args3) => {
                        let mut kind = COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT;
                        match args3.NavigationKind(&mut kind) {
                            Ok(()) if kind == COREWEBVIEW2_NAVIGATION_KIND_BACK_OR_FORWARD => {
                                NavKind::BackOrForward
                            }
                            Ok(()) if kind == COREWEBVIEW2_NAVIGATION_KIND_RELOAD => {
                                NavKind::Reload
                            }
                            Ok(()) if kind == COREWEBVIEW2_NAVIGATION_KIND_NEW_DOCUMENT => {
                                NavKind::NewDocument
                            }
                            _ => NavKind::Unknown,
                        }
                    }
                    // A runtime older than the interface.
                    Err(_) => NavKind::Unknown,
                };
                if !handler_shared.confirm(&sink, &target, kind, redirected.as_bool()) {
                    args.SetCancel(true)?;
                }
                Ok(())
            })),
            &mut token,
        )?;
    }
    // Only now that the handler is in place does the policy leave anything
    // to it; without it, the policy decides alone, on the strict side.
    shared.attribution.set_kind_reported();
    Ok(())
}

fn attach_navigation(
    webview: &WebView,
    shared: Rc<ContentShared>,
    sink: ViewSink,
) -> WinResult<()> {
    let core = webview.webview();
    let mut token = 0i64;
    // SAFETY: registering event handlers on a live WebView.
    unsafe {
        let source_sink = sink.clone();
        let source_shared = shared;
        let changed_shared = source_shared.clone();
        core.add_SourceChanged(
            &SourceChangedEventHandler::create(Box::new(move |webview, _| {
                let Some(webview) = webview else {
                    return Ok(());
                };
                let url = com_string(|v| webview.Source(v));
                *changed_shared.current_url.borrow_mut() = url.clone();
                source_sink.send(ViewEvent::UrlChanged { url });
                Ok(())
            })),
            &mut token,
        )?;

        let history_sink = sink.clone();
        core.add_HistoryChanged(
            &HistoryChangedEventHandler::create(Box::new(move |webview, _| {
                let Some(webview) = webview else {
                    return Ok(());
                };
                history_sink.send(ViewEvent::HistoryChanged {
                    can_go_back: com_bool(|v| webview.CanGoBack(v)),
                    can_go_forward: com_bool(|v| webview.CanGoForward(v)),
                });
                Ok(())
            })),
            &mut token,
        )?;

        // What the engine shows for a navigation: the answer's document, or
        // its own error page when there is none to show. (Those pages are
        // switched off, so "error page" means a blank one; the browser puts
        // its own in its place.)
        let content_shared = source_shared.clone();
        core.add_ContentLoading(
            &ContentLoadingEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else {
                    return Ok(());
                };
                let mut number = 0u64;
                if args.NavigationId(&mut number).is_ok() {
                    let error_page = com_bool(|v| args.IsErrorPage(v));
                    content_shared.shown_content.set((number, error_page));
                }
                Ok(())
            })),
            &mut token,
        )?;

        let result_sink = sink.clone();
        let result_shared = source_shared.clone();
        core.add_NavigationCompleted(
            &NavigationCompletedEventHandler::create(Box::new(move |webview, args| {
                let (Some(webview), Some(args)) = (webview, args) else {
                    return Ok(());
                };
                let mut number = 0u64;
                let latest = result_shared.latest_navigation.get();
                let numbered = args.NavigationId(&mut number).is_ok();
                let superseded = numbered && latest != 0 && number != latest;
                let (shown, error_page) = result_shared.shown_content.get();
                let engine_error_page = numbered && shown == number && error_page;
                let success = com_bool(|v| args.IsSuccess(v));
                let mut error = COREWEBVIEW2_WEB_ERROR_STATUS_UNKNOWN;
                let _ = args.WebErrorStatus(&mut error);
                let mut http_status = 0i32;
                if let Ok(args2) = args.cast::<ICoreWebView2NavigationCompletedEventArgs2>() {
                    let _ = args2.HttpStatusCode(&mut http_status);
                }
                result_sink.send(ViewEvent::NavResult {
                    url: com_string(|v| webview.Source(v)),
                    success,
                    error_status: error.0,
                    http_status,
                    superseded,
                    engine_error_page,
                });
                Ok(())
            })),
            &mut token,
        )?;

        let close_sink = sink.clone();
        core.add_WindowCloseRequested(
            &WindowCloseRequestedEventHandler::create(Box::new(move |_, _| {
                close_sink.send(ViewEvent::CloseRequested);
                Ok(())
            })),
            &mut token,
        )?;

        if let Ok(core14) = core.cast::<ICoreWebView2_14>() {
            let cert_sink = sink;
            core14.add_ServerCertificateErrorDetected(
                &ServerCertificateErrorDetectedEventHandler::create(Box::new(move |_, args| {
                    let Some(args) = args else { return Ok(()) };
                    // The action is left at its default: WebView2 shows the
                    // standard certificate warning. The browser only records
                    // that the page's identity was not verified.
                    cert_sink.send(ViewEvent::CertificateError {
                        url: com_string(|v| args.RequestUri(v)),
                    });
                    Ok(())
                })),
                &mut token,
            )?;
        }
    }
    Ok(())
}

fn attach_page_state(
    webview: &WebView,
    shared: Rc<ContentShared>,
    sink: ViewSink,
) -> WinResult<()> {
    /// How long after the browser asked for the focus a report of it still
    /// counts as the answer to that request.
    const OWN_FOCUS: Duration = Duration::from_secs(1);
    let core = webview.webview();
    let controller = webview.controller();
    let mut token = 0i64;
    // SAFETY: registering event handlers on a live WebView.
    unsafe {
        let focus_sink = sink.clone();
        controller.add_GotFocus(
            &FocusChangedEventHandler::create(Box::new(move |_, _| {
                let by_browser = shared
                    .focus_requested
                    .take()
                    .is_some_and(|asked| asked.elapsed() < OWN_FOCUS);
                focus_sink.send(ViewEvent::Focused { by_browser });
                Ok(())
            })),
            &mut token,
        )?;

        let zoom_sink = sink.clone();
        controller.add_ZoomFactorChanged(
            &ZoomFactorChangedEventHandler::create(Box::new(move |controller, _| {
                let Some(controller) = controller else {
                    return Ok(());
                };
                let mut factor = 1.0f64;
                controller.ZoomFactor(&mut factor)?;
                zoom_sink.send(ViewEvent::Zoom { factor });
                Ok(())
            })),
            &mut token,
        )?;

        let fullscreen_sink = sink.clone();
        core.add_ContainsFullScreenElementChanged(
            &ContainsFullScreenElementChangedEventHandler::create(Box::new(move |webview, _| {
                let Some(webview) = webview else {
                    return Ok(());
                };
                fullscreen_sink.send(ViewEvent::Fullscreen {
                    on: com_bool(|v| webview.ContainsFullScreenElement(v)),
                });
                Ok(())
            })),
            &mut token,
        )?;

        let failed_sink = sink.clone();
        core.add_ProcessFailed(
            &ProcessFailedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PROCESS_FAILED_KIND::default();
                args.ProcessFailedKind(&mut kind)?;
                failed_sink.send(ViewEvent::ProcessFailed {
                    kind: process_failed_kind_name(kind).to_string(),
                });
                Ok(())
            })),
            &mut token,
        )?;

        if let Ok(core8) = core.cast::<ICoreWebView2_8>() {
            let audio_sink = sink.clone();
            core8.add_IsDocumentPlayingAudioChanged(
                &IsDocumentPlayingAudioChangedEventHandler::create(Box::new(move |webview, _| {
                    let Some(webview) = webview else {
                        return Ok(());
                    };
                    if let Ok(webview) = webview.cast::<ICoreWebView2_8>() {
                        audio_sink.send(ViewEvent::Audio {
                            audible: com_bool(|v| webview.IsDocumentPlayingAudio(v)),
                        });
                    }
                    Ok(())
                })),
                &mut token,
            )?;
            let muted_sink = sink;
            core8.add_IsMutedChanged(
                &IsMutedChangedEventHandler::create(Box::new(move |webview, _| {
                    let Some(webview) = webview else {
                        return Ok(());
                    };
                    if let Ok(webview) = webview.cast::<ICoreWebView2_8>() {
                        muted_sink.send(ViewEvent::Muted {
                            muted: com_bool(|v| webview.IsMuted(v)),
                        });
                    }
                    Ok(())
                })),
                &mut token,
            )?;
        }
    }
    Ok(())
}

/// Favicons are fetched *by the tab's own WebView* (through its network
/// context and proxy) and handed to the UI as image bytes. The toolbar never
/// requests a favicon URL itself - that would be a request outside the tab's
/// route.
fn attach_favicon(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    let core15 = webview.webview().cast::<ICoreWebView2_15>()?;
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView.
    unsafe {
        core15.add_FaviconChanged(
            &FaviconChangedEventHandler::create(Box::new(move |webview, _| {
                let Some(webview) = webview else {
                    return Ok(());
                };
                let Ok(webview) = webview.cast::<ICoreWebView2_15>() else {
                    return Ok(());
                };
                if com_string(|v| webview.FaviconUri(v)).is_empty() {
                    sink.send(ViewEvent::Favicon { data_url: None });
                    return Ok(());
                }
                let favicon_sink = sink.clone();
                webview.GetFavicon(
                    COREWEBVIEW2_FAVICON_IMAGE_FORMAT_PNG,
                    &GetFaviconCompletedHandler::create(Box::new(move |result, stream| {
                        let data_url = match (result, stream) {
                            (Ok(()), Some(stream)) => read_stream(&stream, MAX_FAVICON_BYTES)
                                .filter(|bytes| !bytes.is_empty())
                                .map(|bytes| {
                                    format!(
                                        "data:image/png;base64,{}",
                                        base64::engine::general_purpose::STANDARD.encode(bytes)
                                    )
                                }),
                            _ => None,
                        };
                        favicon_sink.send(ViewEvent::Favicon { data_url });
                        Ok(())
                    })),
                )
            })),
            &mut token,
        )
    }
}

/// What became of cookies handed to the engine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CookiesAdded {
    pub added: usize,
    pub refused: usize,
}

/// Puts cookies into the cookie store of the engine profile `webview` is in
/// (every tab of that profile sees them). A cookie that cannot even be made
/// is counted as refused; the engine does not say whether it kept the ones
/// it was given. `SameSite=None` without `Secure`, which the engine would
/// not have, and a cookie without the attribute are written as `Lax`.
pub fn add_cookies(webview: &WebView, cookies: &[crate::migration::Cookie]) -> CookiesAdded {
    use crate::migration::SameSite;
    let mut outcome = CookiesAdded::default();
    // SAFETY: plain calls on the live WebView of this thread.
    let manager = unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_2>()
            .and_then(|core| core.CookieManager())
    };
    let manager = match manager {
        Ok(manager) => manager,
        Err(err) => {
            tracing::warn!(%err, "the engine offers no cookie manager");
            outcome.refused = cookies.len();
            return outcome;
        }
    };
    for cookie in cookies {
        let same_site = match cookie.same_site {
            SameSite::Strict => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT,
            // The engine refuses "none" on a cookie that is not secure.
            SameSite::None if cookie.secure => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE,
            _ => COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX,
        };
        // Seconds since 1970; a session cookie lives until the browser is
        // closed, like it did in the other browser.
        let expires = cookie.expires_unix_s.map_or(-1.0, |seconds| seconds as f64);
        let path = if cookie.path.starts_with('/') {
            cookie.path.as_str()
        } else {
            "/"
        };
        // SAFETY: as above; the strings live through each call.
        let added = unsafe {
            manager
                .CreateCookie(
                    &HSTRING::from(cookie.name.as_str()),
                    &HSTRING::from(cookie.value.as_str()),
                    &HSTRING::from(cookie.host.as_str()),
                    &HSTRING::from(path),
                )
                .and_then(|made| {
                    made.SetIsSecure(cookie.secure)?;
                    made.SetIsHttpOnly(cookie.http_only)?;
                    made.SetSameSite(same_site)?;
                    made.SetExpires(expires)?;
                    manager.AddOrUpdateCookie(&made)
                })
        };
        match added {
            Ok(()) => outcome.added += 1,
            Err(_) => outcome.refused += 1,
        }
    }
    outcome
}

/// Reads back the cookies the engine profile of `webview` would send to
/// `uri`; `done` runs on this thread, at most once (and not at all if the
/// engine never answers).
pub fn read_cookies(
    webview: &WebView,
    uri: &str,
    done: impl FnOnce(std::result::Result<Vec<super::host::StoredCookie>, String>) + 'static,
) {
    type Answer = std::result::Result<Vec<super::host::StoredCookie>, String>;
    type Waiting = RefCell<Option<Box<dyn FnOnce(Answer)>>>;
    let done: Rc<Waiting> = Rc::new(RefCell::new(Some(Box::new(done))));
    let finish = {
        let done = done.clone();
        move |answer: Answer| {
            if let Some(done) = done.borrow_mut().take() {
                done(answer);
            }
        }
    };
    let finish = Rc::new(finish);
    let answered = finish.clone();
    let handler = GetCookiesCompletedHandler::create(Box::new(move |result, list| {
        let read = || -> std::result::Result<Vec<super::host::StoredCookie>, String> {
            result.map_err(|err| err.message())?;
            let Some(list) = list else {
                return Ok(Vec::new());
            };
            let mut cookies = Vec::new();
            let mut count = 0u32;
            // SAFETY: reading a list the engine handed to this callback.
            unsafe {
                list.Count(&mut count).map_err(|err| err.message())?;
                for index in 0..count {
                    let cookie = list.GetValueAtIndex(index).map_err(|err| err.message())?;
                    let path = com_string(|v| cookie.Path(v));
                    let is_session = com_bool(|v| cookie.IsSession(v));
                    let mut exp = -1.0f64;
                    let expires_unix_s = if !is_session
                        && cookie.Expires(&mut exp).is_ok()
                        && exp.is_finite()
                        && exp >= 0.0
                    {
                        Some(exp.round() as i64)
                    } else {
                        None
                    };
                    let mut ss = COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX;
                    let same_site = match cookie.SameSite(&mut ss) {
                        Ok(()) if ss == COREWEBVIEW2_COOKIE_SAME_SITE_KIND_STRICT => {
                            crate::migration::SameSite::Strict
                        }
                        Ok(()) if ss == COREWEBVIEW2_COOKIE_SAME_SITE_KIND_NONE => {
                            crate::migration::SameSite::None
                        }
                        Ok(()) if ss == COREWEBVIEW2_COOKIE_SAME_SITE_KIND_LAX => {
                            crate::migration::SameSite::Lax
                        }
                        _ => crate::migration::SameSite::Unspecified,
                    };
                    cookies.push(super::host::StoredCookie {
                        name: com_string(|v| cookie.Name(v)),
                        value: com_string(|v| cookie.Value(v)),
                        domain: com_string(|v| cookie.Domain(v)),
                        path: if path.is_empty() { "/".into() } else { path },
                        expires_unix_s,
                        is_session,
                        secure: com_bool(|v| cookie.IsSecure(v)),
                        http_only: com_bool(|v| cookie.IsHttpOnly(v)),
                        same_site,
                    });
                }
            }
            Ok(cookies)
        };
        answered(read());
        Ok(())
    }));
    // SAFETY: plain calls on the live WebView of this thread; the handler
    // keeps what it needs.
    let asked = unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_2>()
            .and_then(|core| core.CookieManager())
            .and_then(|manager| manager.GetCookies(&HSTRING::from(uri), &handler))
    };
    if let Err(err) = asked {
        finish(Err(err.message()));
    }
}

/// A download that waits for the user to choose where it is saved.
pub(super) struct PendingSave {
    args: ICoreWebView2DownloadStartingEventArgs,
    deferral: ICoreWebView2Deferral,
    tracker: Rc<DownloadTracker>,
}

pub(super) type PendingSaves = Rc<RefCell<HashMap<u64, PendingSave>>>;

/// What following a download takes once its path is known: where its
/// events go and the operations kept for pause, resume and cancel.
struct DownloadTracker {
    sink: ViewSink,
    operations: Rc<RefCell<HashMap<u64, ICoreWebView2DownloadOperation>>>,
    next_key: Cell<u64>,
}

impl DownloadTracker {
    /// Saves the download to `path` and reports it from now on. The name is
    /// released (`downloads::release_path`) when the download ends.
    ///
    /// A file that can run programs is left to the engine's own downloads
    /// window as well (`handled` false): the engine holds such a download,
    /// all its bytes received, until the user keeps it there - Windows'
    /// SmartScreen and the engine's check of the file's type ask only in
    /// that window, and there is no way to answer them otherwise. Hidden,
    /// the download would never end.
    ///
    /// # Safety
    /// `args` and `operation` are live objects of the engine, used on its
    /// thread.
    unsafe fn begin(
        &self,
        args: &ICoreWebView2DownloadStartingEventArgs,
        operation: &ICoreWebView2DownloadOperation,
        path: std::path::PathBuf,
    ) -> WinResult<()> {
        let url = com_string(|v| operation.Uri(v));
        let mime = com_string(|v| operation.MimeType(v));
        let mut total = -1i64;
        let _ = operation.TotalBytesToReceive(&mut total);
        args.SetResultFilePath(&HSTRING::from(path.as_os_str()))?;
        // The browser has its own downloads UI - but see above.
        let held = crate::downloads::engine_may_hold(&path.to_string_lossy());
        args.SetHandled(!held)?;

        let key = self.next_key.get();
        self.next_key.set(key + 1);
        self.operations.borrow_mut().insert(key, operation.clone());
        self.sink.send(ViewEvent::Download(DownloadEvent::Started {
            key,
            url,
            path: path.to_string_lossy().into_owned(),
            mime,
            total_bytes: total,
        }));
        // What arrived before the engine asked about the download (a small
        // file can arrive whole with its answer) is told now: no change of
        // the bytes received may follow to tell it, and a program the engine
        // holds for a decision would stay "starting" with every byte there.
        let mut received = 0i64;
        let _ = operation.BytesReceived(&mut received);
        if received > 0 {
            self.sink.send(ViewEvent::Download(DownloadEvent::Progress {
                key,
                received_bytes: received,
                total_bytes: total,
                paused: false,
                interrupted: None,
            }));
        }

        let mut inner_token = 0i64;
        let progress_sink = self.sink.clone();
        let last_report = Cell::new(Instant::now() - Duration::from_secs(1));
        operation.add_BytesReceivedChanged(
            &BytesReceivedChangedEventHandler::create(Box::new(move |operation, _| {
                let Some(operation) = operation else {
                    return Ok(());
                };
                let (mut received, mut total) = (0i64, -1i64);
                let _ = operation.BytesReceived(&mut received);
                let _ = operation.TotalBytesToReceive(&mut total);
                // Progress events arrive per network chunk; a few
                // updates per second are plenty for the UI - but the last
                // one, all bytes there, is always told.
                let all = total > 0 && received >= total;
                if !all && last_report.get().elapsed() < Duration::from_millis(120) {
                    return Ok(());
                }
                last_report.set(Instant::now());
                progress_sink.send(ViewEvent::Download(DownloadEvent::Progress {
                    key,
                    received_bytes: received,
                    total_bytes: total,
                    paused: false,
                    interrupted: None,
                }));
                Ok(())
            })),
            &mut inner_token,
        )?;

        let state_sink = self.sink.clone();
        let state_operations = self.operations.clone();
        let reserved = path.clone();
        operation.add_StateChanged(
            &StateChangedEventHandler::create(Box::new(move |operation, _| {
                let Some(operation) = operation else {
                    return Ok(());
                };
                let mut state = COREWEBVIEW2_DOWNLOAD_STATE::default();
                operation.State(&mut state)?;
                let (mut received, mut total) = (0i64, -1i64);
                let _ = operation.BytesReceived(&mut received);
                let _ = operation.TotalBytesToReceive(&mut total);
                if state == COREWEBVIEW2_DOWNLOAD_STATE_IN_PROGRESS {
                    state_sink.send(ViewEvent::Download(DownloadEvent::Progress {
                        key,
                        received_bytes: received,
                        total_bytes: total,
                        paused: false,
                        interrupted: None,
                    }));
                    return Ok(());
                }
                let mut reason = COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON::default();
                let _ = operation.InterruptReason(&mut reason);
                if state == COREWEBVIEW2_DOWNLOAD_STATE_INTERRUPTED
                    && com_bool(|v| operation.CanResume(v))
                {
                    // Still an active download that can be resumed - but
                    // the engine reports a network or server failure it
                    // could resume the same way as a pause the user asked
                    // for. Only the latter is a pause.
                    let interrupted = (reason
                        != COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_PAUSED)
                        .then(|| format!("interrupt_reason_{}", reason.0));
                    state_sink.send(ViewEvent::Download(DownloadEvent::Progress {
                        key,
                        received_bytes: received,
                        total_bytes: total,
                        paused: true,
                        interrupted,
                    }));
                    return Ok(());
                }
                state_operations.borrow_mut().remove(&key);
                let success = state == COREWEBVIEW2_DOWNLOAD_STATE_COMPLETED;
                let result_path = com_string(|v| operation.ResultFilePath(v));
                state_sink.send(ViewEvent::Download(DownloadEvent::Finished {
                    key,
                    path: success.then(|| result_path.clone()),
                    success,
                    cancelled: reason == COREWEBVIEW2_DOWNLOAD_INTERRUPT_REASON_USER_CANCELED,
                    error: (!success).then(|| format!("interrupt_reason_{}", reason.0)),
                    received_bytes: received,
                    total_bytes: total,
                }));
                crate::downloads::release_path(&reserved);
                // A partial file of a download that did not finish goes.
                let result = std::path::PathBuf::from(&result_path);
                if !success && !result_path.is_empty() {
                    let _ = std::fs::remove_file(&result);
                }
                Ok(())
            })),
            &mut inner_token,
        )?;
        Ok(())
    }
}

/// Wires real downloads: started from a tab, or from an extension's own
/// window (its popup, which has no `ContentShared` of its own - only the
/// one cell its downloads are saved under).
///
/// With `ask` on, a download waits (the engine's deferral) while the
/// browser asks the user where to save it; `pending` keeps it until
/// [`ContentExtras::resolve_download_path`] settles it.
fn attach_downloads(
    webview: &WebView,
    download_dir: Rc<RefCell<PathBuf>>,
    ask: Rc<Cell<bool>>,
    sink: ViewSink,
    operations: Rc<RefCell<HashMap<u64, ICoreWebView2DownloadOperation>>>,
    pending: PendingSaves,
) -> WinResult<()> {
    let core4 = webview.webview().cast::<ICoreWebView2_4>()?;
    keep_download_dialog_to_asked(&webview.webview());
    let tracker = Rc::new(DownloadTracker {
        sink: sink.clone(),
        operations,
        next_key: Cell::new(1),
    });
    let next_request = Cell::new(1u64);
    let mut token = 0i64;
    // SAFETY: registering event handlers on a live WebView / download.
    unsafe {
        core4.add_DownloadStarting(
            &DownloadStartingEventHandler::create(Box::new(move |sender, args| {
                let Some(args) = args else { return Ok(()) };
                let operation = args.DownloadOperation()?;
                let url = com_string(|v| operation.Uri(v));

                // The engine suggests a path in its default folder; keep only
                // the file name, sanitize it and place it in our folder.
                let suggested = com_string(|v| args.ResultFilePath(v));
                let file_name = Path::new(&suggested)
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_else(|| "download".to_string());

                // An extension asked for on a page of the store: installed
                // the browser's way, not saved (the engine would hold the
                // file back as one it does not install itself).
                let page_url = sender
                    .as_ref()
                    .map(|view| com_string(|v| view.Source(v)))
                    .unwrap_or_default();
                if let Some(package) =
                    crate::extensions::webstore::store_package(&url, &file_name, &page_url)
                {
                    args.SetCancel(true)?;
                    args.SetHandled(true)?;
                    sink.send(ViewEvent::Download(DownloadEvent::StorePackage {
                        id: package.id,
                        store: package.store,
                    }));
                    return Ok(());
                }
                let dir = download_dir.borrow().clone();
                if ask.get() {
                    // No engine dialog: the browser shows the system's own
                    // "Save as" and settles the download with the answer.
                    args.SetHandled(true)?;
                    let deferral = args.GetDeferral()?;
                    let request = next_request.get();
                    next_request.set(request + 1);
                    pending.borrow_mut().insert(
                        request,
                        PendingSave {
                            args: args.clone(),
                            deferral,
                            tracker: tracker.clone(),
                        },
                    );
                    sink.send(ViewEvent::Download(DownloadEvent::ChoosePath {
                        request,
                        suggested: dir.join(crate::downloads::sanitize_filename(&file_name)),
                    }));
                    return Ok(());
                }
                let _ = std::fs::create_dir_all(&dir);
                let path = crate::downloads::reserve_unique_path(&dir, &file_name);
                let begun = tracker.begin(&args, &operation, path.clone());
                if begun.is_err() {
                    crate::downloads::release_path(&path);
                }
                begun
            })),
            &mut token,
        )
    }
}

fn attach_permissions(
    webview: &WebView,
    sink: ViewSink,
    pending: Rc<RefCell<HashMap<u64, PendingPermission>>>,
    block_notifications: bool,
) -> WinResult<()> {
    // Request numbers are unique across all views of the process: a notice
    // that outlived its view must never be able to answer another view's
    // request that happens to carry the same number.
    static NEXT_REQUEST: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView.
    unsafe {
        webview.webview().add_PermissionRequested(
            &PermissionRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let mut kind = COREWEBVIEW2_PERMISSION_KIND::default();
                args.PermissionKind(&mut kind)?;
                // The browser keeps its own per-site permission store; do not
                // let the engine persist a second copy in the profile.
                if let Ok(args3) = args.cast::<ICoreWebView2PermissionRequestedEventArgs3>() {
                    let _ = args3.SetSavesInProfile(false);
                }
                if block_notifications && kind == COREWEBVIEW2_PERMISSION_KIND_NOTIFICATIONS {
                    return args.SetState(COREWEBVIEW2_PERMISSION_STATE_DENY);
                }
                let origin = com_string(|v| args.Uri(v));
                let user_initiated = com_bool(|v| args.IsUserInitiated(v));
                let deferral = args.GetDeferral()?;
                let request = NEXT_REQUEST.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                pending.borrow_mut().insert(
                    request,
                    PendingPermission {
                        args: args.clone(),
                        deferral,
                    },
                );
                sink.send(ViewEvent::Permission {
                    request,
                    origin,
                    kind: permission_kind_name(kind).to_string(),
                    user_initiated,
                });
                Ok(())
            })),
            &mut token,
        )
    }
}

/// Reports requests for a new window (a link with a target, `window.open`)
/// together with what wry's own handler does not pass on: whether a user
/// gesture is behind the request. The engine's popup blocker is off in a
/// WebView, so telling the two apart is up to the browser.
///
/// The request itself is settled by wry's handler (always "handled": popups
/// open as tabs, never as engine windows); this one only reports.
fn attach_new_window(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView.
    unsafe {
        webview.webview().add_NewWindowRequested(
            &NewWindowRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                // The browser decides what a new window becomes: a tab, a
                // notice, or nothing. The engine's own window would be none of
                // those, and it cannot show an address the browser does not serve.
                args.SetHandled(true)?;
                let url = com_string(|v| args.Uri(v));
                let user_gesture = com_bool(|v| args.IsUserInitiated(v));
                // Engine addresses are logged as they are (they name only an
                // extension); web addresses are not written to the log.
                if url.starts_with("edge://") || url.starts_with("chrome://") {
                    tracing::info!(%url, user_gesture, "the engine asked for a new window");
                } else {
                    tracing::debug!(user_gesture, "a page asked for a new window");
                }
                sink.send(ViewEvent::NewWindow {
                    url,
                    // Unreadable counts as "no gesture": the cautious side.
                    user_gesture,
                });
                Ok(())
            })),
            &mut token,
        )
    }
}

fn read_hkcr_default_string(subkey: &str) -> Option<String> {
    use windows::Win32::System::Registry::{RegGetValueW, HKEY_CLASSES_ROOT, RRF_RT_REG_SZ};
    let subkey_w = HSTRING::from(subkey);
    let mut bytes = 0u32;
    // SAFETY: querying the required buffer size for a registry string.
    let status = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            &subkey_w,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut bytes),
        )
    };
    if status.is_err() || !(2..=1024).contains(&bytes) {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let status = unsafe {
        RegGetValueW(
            HKEY_CLASSES_ROOT,
            &subkey_w,
            PCWSTR::null(),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr() as *mut _),
            Some(&mut bytes),
        )
    };
    if status.is_err() {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let text = String::from_utf16_lossy(&buf[..len]).trim().to_string();
    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn clean_app_label(raw: &str) -> String {
    raw.chars()
        .filter(|c| !c.is_control())
        .take(80)
        .collect::<String>()
        .trim()
        .to_string()
}

/// The name Windows itself gives the application registered for `scheme`
/// ("Telegram Desktop"), as Edge shows it.
fn friendly_protocol_app_name(scheme: &str) -> Option<String> {
    use windows::Win32::UI::Shell::{
        AssocQueryStringW, ASSOCF_IS_PROTOCOL, ASSOCF_NOTRUNCATE, ASSOCSTR_FRIENDLYAPPNAME,
    };
    let scheme_w = HSTRING::from(scheme);
    let mut buf = [0u16; 260];
    let mut len = buf.len() as u32;
    // SAFETY: the buffer and its length describe valid memory for the call.
    let result = unsafe {
        AssocQueryStringW(
            ASSOCF_IS_PROTOCOL | ASSOCF_NOTRUNCATE,
            ASSOCSTR_FRIENDLYAPPNAME,
            &scheme_w,
            PCWSTR::null(),
            Some(windows::core::PWSTR(buf.as_mut_ptr())),
            &mut len,
        )
    };
    if result.is_err() {
        return None;
    }
    let end = buf.iter().position(|&c| c == 0).unwrap_or(buf.len());
    let name = clean_app_label(&String::from_utf16_lossy(&buf[..end]));
    // Generic hosts say nothing about the application behind them.
    let generic = [
        "rundll32",
        "cmd",
        "windows command processor",
        "windows host process",
    ];
    (!name.is_empty() && !generic.iter().any(|g| name.eq_ignore_ascii_case(g))).then_some(name)
}

/// The name of the program that opens `scheme`'s links, as the user knows it.
pub(crate) fn resolve_protocol_app_name(scheme: &str) -> String {
    if let Some(name) = friendly_protocol_app_name(scheme) {
        return name;
    }
    if let Some(cmd) = read_hkcr_default_string(&format!("{scheme}\\shell\\open\\command")) {
        // Extract executable stem from `"C:\Path\App.exe" "%1"` or `App.exe %1`.
        let trimmed = cmd.trim();
        let exe_part = if let Some(rest) = trimmed.strip_prefix('"') {
            rest.split('"').next().unwrap_or("")
        } else {
            trimmed.split_whitespace().next().unwrap_or("")
        };
        if let Some(stem) = Path::new(exe_part).file_stem().and_then(|s| s.to_str()) {
            let cleaned = clean_app_label(stem);
            if !cleaned.is_empty()
                && !cleaned.eq_ignore_ascii_case("rundll32")
                && !cleaned.eq_ignore_ascii_case("cmd")
            {
                return cleaned;
            }
        }
    }
    if let Some(desc) = read_hkcr_default_string(scheme) {
        let stripped = desc
            .strip_prefix("URL:")
            .or_else(|| desc.strip_prefix("url:"))
            .unwrap_or(&desc);
        let cleaned = clean_app_label(stripped);
        if !cleaned.is_empty() && !cleaned.eq_ignore_ascii_case("URL Protocol") {
            return cleaned;
        }
    }
    let mut chars = scheme.chars();
    match chars.next() {
        Some(first) => format!("{}{}", first.to_uppercase(), chars.as_str()),
        None => String::new(),
    }
}

/// Applies the external-application policy. Every launch is cancelled in the
/// engine; those that pass the policy are reported to the browser, which asks
/// the user in its own bar (or follows a saved per-site decision) and starts
/// the application itself. Nothing is ever launched without consent.
fn attach_external(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    let core18 = webview.webview().cast::<ICoreWebView2_18>()?;
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView.
    unsafe {
        core18.add_LaunchingExternalUriScheme(
            &LaunchingExternalUriSchemeEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let url = com_string(|v| args.Uri(v));
                let origin = com_string(|v| args.InitiatingOrigin(v));
                let user_initiated = com_bool(|v| args.IsUserInitiated(v));
                if decide_external(&url, user_initiated) == ExternalDecision::Block {
                    args.SetCancel(true)?;
                    sink.send(ViewEvent::ExternalBlocked { url });
                    return Ok(());
                }
                let scheme = url
                    .split(':')
                    .next()
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                let app_name = resolve_protocol_app_name(&scheme);
                // The engine's own dialog is never shown: it would ask a
                // second time after the browser's bar (WebView2 shows it for
                // every launch that is not cancelled). The launch is cancelled
                // here at once - so the navigation ends right away and the
                // tab keeps its page - and the browser starts the application
                // itself through the shell once the user agrees.
                args.SetCancel(true)?;
                sink.send(ViewEvent::ExternalProtocol {
                    url,
                    origin,
                    scheme,
                    app_name,
                    user_initiated,
                });
                Ok(())
            })),
            &mut token,
        )
    }
}

/// Hands page context menus to the browser's own popup.
///
/// The engine's menu is not drawn: its entries are read, the request is
/// deferred, and the browser shows them - together with its own entries -
/// in its popup. The choice comes back through
/// [`ContentExtras::select_context_menu_item`].
fn attach_context_menu(
    webview: &WebView,
    sink: ViewSink,
    pending: Rc<RefCell<HashMap<u64, PendingMenu>>>,
) -> WinResult<()> {
    use crate::browser::context_menu::ContextTarget;
    use crate::webview::events::ContextMenuItem;

    let core = webview.webview().cast::<ICoreWebView2_11>()?;
    let hwnd = webview.hwnd();
    let next_request = Rc::new(Cell::new(1u64));
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live WebView; the COM calls
    // inside it are made on objects the engine passes to the handler.
    unsafe {
        core.add_ContextMenuRequested(
            &ContextMenuRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let collection = args.MenuItems()?;
                let mut count = 0u32;
                collection.Count(&mut count)?;
                let mut items = Vec::with_capacity(count as usize);
                for index in 0..count.min(64) {
                    let item = collection.GetValueAtIndex(index)?;
                    let mut kind = COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_COMMAND;
                    item.Kind(&mut kind)?;
                    let mut id = 0i32;
                    item.CommandId(&mut id)?;
                    items.push(ContextMenuItem {
                        id,
                        name: com_string(|v| item.Name(v)),
                        label: com_string(|v| item.Label(v)),
                        kind: match kind {
                            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_CHECK_BOX => "check",
                            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_RADIO => "radio",
                            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SEPARATOR => "separator",
                            COREWEBVIEW2_CONTEXT_MENU_ITEM_KIND_SUBMENU => "submenu",
                            _ => "command",
                        }
                        .to_string(),
                        enabled: com_bool(|v| item.IsEnabled(v)),
                        checked: com_bool(|v| item.IsChecked(v)),
                        shortcut: com_string(|v| item.ShortcutKeyDescription(v)),
                    });
                }
                let about = args.ContextMenuTarget()?;
                let mut target_kind = COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_PAGE;
                about.Kind(&mut target_kind)?;
                let text =
                    |has: bool, value: String| has.then_some(value).filter(|v| !v.is_empty());
                let target = ContextTarget {
                    link_url: text(
                        com_bool(|v| about.HasLinkUri(v)),
                        com_string(|v| about.LinkUri(v)),
                    ),
                    link_text: text(
                        com_bool(|v| about.HasLinkText(v)),
                        com_string(|v| about.LinkText(v)),
                    ),
                    source_url: text(
                        com_bool(|v| about.HasSourceUri(v)),
                        com_string(|v| about.SourceUri(v)),
                    ),
                    is_image: target_kind == COREWEBVIEW2_CONTEXT_MENU_TARGET_KIND_IMAGE,
                    selection: text(
                        com_bool(|v| about.HasSelection(v)),
                        com_string(|v| about.SelectionText(v)),
                    ),
                    choice_list: false,
                    is_editable: com_bool(|v| about.IsEditable(v)),
                };
                // Raw pixels from the view's corner; the browser lays out in
                // logical pixels.
                let mut point = windows::Win32::Foundation::POINT::default();
                args.Location(&mut point)?;
                let scale =
                    f64::from(windows::Win32::UI::HiDpi::GetDpiForWindow(hwnd).max(96)) / 96.0;
                let deferral = args.GetDeferral()?;
                args.SetHandled(true)?;
                let request = next_request.get();
                next_request.set(request + 1);
                // One menu at a time: an earlier one that is still pending
                // was abandoned.
                let stale: Vec<PendingMenu> =
                    pending.borrow_mut().drain().map(|(_, menu)| menu).collect();
                for menu in stale {
                    let _ = menu.deferral.Complete();
                }
                pending.borrow_mut().insert(
                    request,
                    PendingMenu {
                        args: args.clone(),
                        deferral,
                    },
                );
                sink.send(ViewEvent::ContextMenu {
                    request,
                    x: f64::from(point.x) / scale,
                    y: f64::from(point.y) / scale,
                    items,
                    target,
                });
                Ok(())
            })),
            &mut token,
        )
    }
}

/// Above this many blocked domains, one catch-all request filter is used
/// instead of two patterns per domain.
const MAX_DOMAIN_FILTERS: usize = 500;

/// The request filters of one view: which wildcard patterns are registered
/// with the engine, and which are still to come (see `privacy::plan` for
/// why they are not all registered when the view is created).
pub struct RequestFilters {
    core: ICoreWebView2,
    /// Covers requests made by workers too, where the runtime has it
    /// (WebView2 119+); otherwise only requests made by documents are seen.
    with_sources: Option<ICoreWebView2_22>,
    plan: RefCell<FilterPlan>,
    /// Time spent in calls into the engine, and when the first one began.
    spent: Cell<Duration>,
    began: Cell<Option<Instant>>,
}

impl RequestFilters {
    fn new(webview: &WebView) -> RequestFilters {
        let core = webview.webview();
        RequestFilters {
            with_sources: core.cast::<ICoreWebView2_22>().ok(),
            core,
            plan: RefCell::new(FilterPlan::default()),
            spent: Cell::new(Duration::ZERO),
            began: Cell::new(None),
        }
    }

    fn apply_one(&self, op: &FilterOp) -> WinResult<()> {
        let all = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
        let sources = COREWEBVIEW2_WEB_RESOURCE_REQUEST_SOURCE_KINDS_ALL;
        // SAFETY: registering or removing a request filter on a live WebView.
        unsafe {
            match (op, &self.with_sources) {
                (FilterOp::Add(pattern), Some(core)) => core
                    .AddWebResourceRequestedFilterWithRequestSourceKinds(
                        &HSTRING::from(pattern.as_str()),
                        all,
                        sources,
                    ),
                (FilterOp::Add(pattern), None) => self
                    .core
                    .AddWebResourceRequestedFilter(&HSTRING::from(pattern.as_str()), all),
                (FilterOp::Remove(pattern), Some(core)) => core
                    .RemoveWebResourceRequestedFilterWithRequestSourceKinds(
                        &HSTRING::from(pattern.as_str()),
                        all,
                        sources,
                    ),
                (FilterOp::Remove(pattern), None) => self
                    .core
                    .RemoveWebResourceRequestedFilter(&HSTRING::from(pattern.as_str()), all),
            }
        }
    }

    fn apply(&self, ops: &[FilterOp]) {
        if ops.is_empty() {
            return;
        }
        let started = Instant::now();
        if self.began.get().is_none() {
            self.began.set(Some(started));
        }
        for op in ops {
            log_failure("request filter", self.apply_one(op));
        }
        self.spent.set(self.spent.get() + started.elapsed());
        let plan = self.plan.borrow();
        if plan.is_settled() {
            if let Some(began) = self.began.take() {
                tracing::debug!(
                    patterns = plan.registered(),
                    sees_everything = plan.sees_everything(),
                    calls_ms = self.spent.get().as_secs_f64() * 1000.0,
                    over_ms = began.elapsed().as_millis() as u64,
                    "request filters settled"
                );
                self.spent.set(Duration::ZERO);
            }
        }
    }

    /// Covers the current block list, unless that has been done or blocking
    /// is switched off (then no request is shown to the browser at all).
    pub fn start(&self, filter: &crate::privacy::FilterShared) {
        if !filter.is_enabled() || self.plan.borrow().covers_anything() {
            return;
        }
        let set = filter.current();
        let domains: Vec<&str> = set.blocked_domains().collect();
        let (plan, ops) = FilterPlan::new(domains.into_iter(), MAX_DOMAIN_FILTERS);
        *self.plan.borrow_mut() = plan;
        self.apply(&ops);
    }

    /// Hosts were added to the list.
    pub fn watch(&self, domains: &[String]) {
        let ops = self
            .plan
            .borrow_mut()
            .add_domains(domains.iter().map(String::as_str));
        self.apply(&ops);
    }

    /// Registers a further portion. Returns the number of calls made into
    /// the engine.
    pub fn pump(&self, budget: usize) -> usize {
        let ops = self.plan.borrow_mut().next_ops(budget);
        self.apply(&ops);
        ops.len()
    }

    pub fn is_settled(&self) -> bool {
        self.plan.borrow().is_settled()
    }
}

/// Blocks requests to hosts on the filter list.
///
/// The engine is asked to raise `WebResourceRequested` only for the listed
/// hosts, so ordinary requests never leave the engine's own processes and
/// cost nothing here.
///
/// The document the user opens is never blocked: a document request is
/// filtered only when a child frame was seen starting a navigation to the
/// same address. A frame that slips through this test loads; a page the user
/// asked for is never replaced by an error.
fn attach_blocking(webview: &WebView, shared: Rc<ContentShared>, sink: ViewSink) -> WinResult<()> {
    let core = webview.webview();
    let environment = webview.environment();
    let mut token = 0i64;
    // SAFETY: registering event handlers on a live WebView.
    unsafe {
        let frames = shared.clone();
        core.add_FrameNavigationStarting(
            &NavigationStartingEventHandler::create(Box::new(move |_, args| {
                if let Some(args) = args {
                    frames.frame_navigations.note(&com_string(|v| args.Uri(v)));
                }
                Ok(())
            })),
            &mut token,
        )?;
        core.add_WebResourceRequested(
            &WebResourceRequestedEventHandler::create(Box::new(move |_, args| {
                let Some(args) = args else { return Ok(()) };
                let request = args.Request()?;
                let url = com_string(|v| request.Uri(v));
                // The browser's own pages are served through this event too
                // (`attach_bundle`); only web requests are of interest here.
                if !(url.starts_with("http://") || url.starts_with("https://"))
                    || crate::navigation::internal::is_internal_platform_url(shared.flavor, &url)
                {
                    return Ok(());
                }
                let mut context = COREWEBVIEW2_WEB_RESOURCE_CONTEXT_ALL;
                args.ResourceContext(&mut context)?;
                let kind = if context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_DOCUMENT
                    && !shared.frame_navigations.contains(&url)
                {
                    crate::privacy::filter::RequestKind::MainFrame
                } else {
                    crate::privacy::filter::RequestKind::Subresource
                };
                let current = shared.current_url.borrow();
                // Before the first commit the page is the one being loaded.
                let page = if current.is_empty() || current.starts_with("about:") {
                    crate::navigation::host_of(&shared.pending_url.borrow())
                } else {
                    crate::navigation::host_of(&current)
                };
                if shared
                    .filter
                    .blocks(&crate::navigation::host_of(&url), &page, kind)
                {
                    // A script the page waits on is answered with a harmless
                    // stand-in (see `privacy::surrogate`); anything else is
                    // refused.
                    let stand_in = (context == COREWEBVIEW2_WEB_RESOURCE_CONTEXT_SCRIPT)
                        .then(|| crate::privacy::surrogate::for_url(&url))
                        .flatten();
                    let response = match stand_in {
                        Some(script) => environment.CreateWebResourceResponse(
                            SHCreateMemStream(Some(script.as_bytes())).as_ref(),
                            200,
                            &HSTRING::from("OK"),
                            &HSTRING::from(
                                "Content-Type: text/javascript; charset=utf-8\r\nCache-Control: no-store",
                            ),
                        )?,
                        None => environment.CreateWebResourceResponse(
                            None,
                            403,
                            &HSTRING::from("Blocked"),
                            &HSTRING::from("Cache-Control: no-store"),
                        )?,
                    };
                    args.SetResponse(&response)?;
                    sink.send(ViewEvent::Blocked { url });
                }
                Ok(())
            })),
            &mut token,
        )
    }
}

/// Counts the engine's answers still awaited by [`sync_extensions`] and
/// hands the report over when the last one is in.
struct ExtensionSync {
    pending: Cell<usize>,
    report: RefCell<crate::extensions::EngineReport>,
    done: RefCell<Option<ExtensionsDone>>,
}

type ExtensionsDone = Box<dyn FnOnce(crate::extensions::EngineReport)>;

impl ExtensionSync {
    fn begin(&self) {
        self.pending.set(self.pending.get() + 1);
    }

    fn end(&self) {
        let left = self.pending.get().saturating_sub(1);
        self.pending.set(left);
        if left == 0 {
            if let Some(done) = self.done.borrow_mut().take() {
                done(std::mem::take(&mut *self.report.borrow_mut()));
            }
        }
    }

    fn present(&self, id: &str, enabled: bool) {
        self.report
            .borrow_mut()
            .present
            .push((id.to_string(), enabled));
    }

    fn refused(&self, id: &str, err: &windows::core::Error) {
        self.report.borrow_mut().refused.push((
            id.to_string(),
            format!("{} ({:#010x})", err.message(), err.code().0),
        ));
    }
}

/// Brings the extensions of the profile behind `webview` in line with the
/// plan: installs what is wanted and missing (or named in `renew`), removes
/// what the browser gave the engine and does not want any more, and enables
/// or disables the rest. The engine's own extensions are left as they are.
/// The plan's `done` is called once, with what the engine made of it.
pub fn sync_extensions(webview: &WebView, plan: super::host::ExtensionOrder) {
    let super::host::ExtensionOrder {
        wanted,
        renew,
        given_before,
        done,
    } = plan;
    let sync = Rc::new(ExtensionSync {
        pending: Cell::new(1),
        report: RefCell::new(crate::extensions::EngineReport::default()),
        done: RefCell::new(Some(done)),
    });
    let unavailable = |sync: &ExtensionSync, why: String| {
        sync.report.borrow_mut().unavailable = Some(why);
        sync.end();
    };
    // SAFETY: interface queries on a live WebView.
    let profile = unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_13>()
            .and_then(|core| core.Profile())
            .and_then(|profile| profile.cast::<ICoreWebView2Profile7>())
    };
    let profile = match profile {
        Ok(profile) => profile,
        Err(err) => {
            return unavailable(
                &sync,
                format!("this version of the engine has no extensions ({err})"),
            )
        }
    };
    let listed = sync.clone();
    let adder = profile.clone();
    let handler =
        ProfileGetBrowserExtensionsCompletedHandler::create(Box::new(move |result, list| {
            let sync = listed;
            let list = match (result, list) {
                (Ok(()), Some(list)) => list,
                (Err(err), _) => {
                    sync.report.borrow_mut().unavailable = Some(err.message());
                    sync.end();
                    return Ok(());
                }
                (Ok(()), None) => {
                    sync.report.borrow_mut().unavailable = Some("the engine listed nothing".into());
                    sync.end();
                    return Ok(());
                }
            };
            let mut have: Vec<(String, bool, ICoreWebView2BrowserExtension)> = Vec::new();
            let mut count = 0u32;
            // SAFETY: reading a list the engine handed to this callback.
            unsafe {
                list.Count(&mut count)?;
                for index in 0..count {
                    let extension = list.GetValueAtIndex(index)?;
                    let id = com_string(|v| extension.Id(v));
                    let enabled = com_bool(|v| extension.IsEnabled(v));
                    have.push((id, enabled, extension));
                }
            }
            sync.report.borrow_mut().listed = have.iter().map(|(id, ..)| id.clone()).collect();
            // What is there and not wanted goes - if the browser put it
            // there. The engine lists extensions of its own as well (its PDF
            // viewer, for one): they stay as they are.
            for (id, _, extension) in &have {
                if wanted.iter().any(|wanted| wanted.id == *id) {
                    continue;
                }
                if !given_before.contains(id) {
                    sync.report.borrow_mut().engines_own.push(id.clone());
                    continue;
                }
                let (removing, id) = (sync.clone(), id.clone());
                sync.begin();
                let on_removed = BrowserExtensionRemoveCompletedHandler::create(Box::new({
                    let id = id.clone();
                    move |result| {
                        match result {
                            Ok(()) => removing.report.borrow_mut().removed.push(id),
                            Err(err) => removing.refused(&id, &err),
                        }
                        removing.end();
                        Ok(())
                    }
                }));
                // SAFETY: a call on an extension object of the list.
                if let Err(err) = unsafe { extension.Remove(&on_removed) } {
                    sync.refused(&id, &err);
                    sync.end();
                }
            }
            for wanted in wanted {
                let existing = have
                    .iter()
                    .find(|(id, ..)| *id == wanted.id)
                    .filter(|_| !renew.contains(&wanted.id));
                if let Some((id, enabled, extension)) = existing {
                    if *enabled == wanted.enabled {
                        sync.present(id, *enabled);
                        continue;
                    }
                    set_extension_enabled(&sync, extension, id, wanted.enabled);
                    continue;
                }
                let adding = sync.clone();
                sync.begin();
                let (id, enabled) = (wanted.id.clone(), wanted.enabled);
                let on_added = ProfileAddBrowserExtensionCompletedHandler::create(Box::new(
                    move |result, extension| {
                        match (result, extension) {
                            (Ok(()), Some(extension)) => {
                                let actual = com_string(|v| unsafe { extension.Id(v) });
                                if actual != id {
                                    // Not the extension that was asked for,
                                    // whatever it is: it does not stay.
                                    adding.report.borrow_mut().refused.push((
                                        id.clone(),
                                        format!("the engine gave it the identifier {actual}"),
                                    ));
                                    let nothing = BrowserExtensionRemoveCompletedHandler::create(
                                        Box::new(|_| Ok(())),
                                    );
                                    // SAFETY: a call on the extension just added.
                                    let _ = unsafe { extension.Remove(&nothing) };
                                } else if enabled {
                                    adding.present(&id, true);
                                } else {
                                    set_extension_enabled(&adding, &extension, &id, false);
                                }
                            }
                            (Err(err), _) => adding.refused(&id, &err),
                            (Ok(()), None) => adding
                                .report
                                .borrow_mut()
                                .refused
                                .push((id.clone(), "the engine returned no extension".into())),
                        }
                        adding.end();
                        Ok(())
                    },
                ));
                // SAFETY: a call on the profile of a live WebView; the path
                // is a string owned for the duration of the call.
                let asked = unsafe {
                    adder.AddBrowserExtension(&HSTRING::from(wanted.path.as_os_str()), &on_added)
                };
                if let Err(err) = asked {
                    sync.refused(&wanted.id, &err);
                    sync.end();
                }
            }
            sync.end();
            Ok(())
        }));
    // SAFETY: a call on the profile of a live WebView.
    if let Err(err) = unsafe { profile.GetBrowserExtensions(&handler) } {
        unavailable(&sync, err.message());
    }
}

/// Enables or disables an extension the engine has, and notes the outcome.
fn set_extension_enabled(
    sync: &Rc<ExtensionSync>,
    extension: &ICoreWebView2BrowserExtension,
    id: &str,
    enabled: bool,
) {
    let (setting, owned) = (sync.clone(), id.to_string());
    sync.begin();
    let on_set = BrowserExtensionEnableCompletedHandler::create(Box::new(move |result| {
        match result {
            Ok(()) => setting.present(&owned, enabled),
            Err(err) => setting.refused(&owned, &err),
        }
        setting.end();
        Ok(())
    }));
    // SAFETY: a call on an extension object the engine handed out.
    if let Err(err) = unsafe { extension.Enable(enabled, &on_set) } {
        sync.refused(id, &err);
        sync.end();
    }
}

/// Sets the engine's own tracking prevention for the view's profile.
pub fn set_tracking_prevention(
    webview: &WebView,
    level: crate::settings::TrackingLevel,
) -> WinResult<()> {
    use crate::settings::TrackingLevel;
    let level = match level {
        TrackingLevel::Off => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_NONE,
        TrackingLevel::Basic => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BASIC,
        TrackingLevel::Balanced => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_BALANCED,
        TrackingLevel::Strict => COREWEBVIEW2_TRACKING_PREVENTION_LEVEL_STRICT,
    };
    // SAFETY: property access on a live WebView's profile.
    unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_13>()?
            .Profile()?
            .cast::<ICoreWebView2Profile3>()?
            .SetPreferredTrackingPreventionLevel(level)
    }
}

/// Clears browsing data of the view's profile (shared by every view of the
/// same network context). `done` runs on the UI thread with the outcome.
pub fn clear_browsing_data(
    webview: &WebView,
    kinds: DataKinds,
    done: impl FnOnce(std::result::Result<(), String>) + 'static,
) {
    let mut mask = COREWEBVIEW2_BROWSING_DATA_KINDS(0);
    if kinds.cookies {
        mask.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_COOKIES.0;
    }
    if kinds.cache {
        mask.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_DISK_CACHE.0
            | COREWEBVIEW2_BROWSING_DATA_KINDS_CACHE_STORAGE.0;
    }
    if kinds.site_storage {
        mask.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_ALL_DOM_STORAGE.0;
    }
    if kinds.saved_passwords {
        mask.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_PASSWORD_AUTOSAVE.0;
    }
    if kinds.autofill {
        mask.0 |= COREWEBVIEW2_BROWSING_DATA_KINDS_GENERAL_AUTOFILL.0;
    }
    if mask.0 == 0 {
        done(Ok(()));
        return;
    }
    let done = Rc::new(RefCell::new(Some(done)));
    let finish = done.clone();
    // SAFETY: method calls on a live WebView's profile; the handler keeps
    // itself alive until it has run.
    let started: WinResult<()> = unsafe {
        webview
            .webview()
            .cast::<ICoreWebView2_13>()
            .and_then(|core| core.Profile())
            .and_then(|profile| profile.cast::<ICoreWebView2Profile2>())
            .and_then(|profile| {
                profile.ClearBrowsingData(
                    mask,
                    &ClearBrowsingDataCompletedHandler::create(Box::new(move |result| {
                        if let Some(done) = finish.borrow_mut().take() {
                            done(result.map_err(|err| err.to_string()));
                        }
                        Ok(())
                    })),
                )
            })
    };
    if let Err(err) = started {
        if let Some(done) = done.borrow_mut().take() {
            done(Err(err.to_string()));
        }
    }
}

/// Sends a DevTools protocol command to the view. Returns whether it was
/// issued. Used by the built-in self-test to produce input the way a user
/// would (a synthetic right click).
pub fn devtools_command(webview: &WebView, method: &str, params: &serde_json::Value) -> bool {
    // SAFETY: plain method call on a live WebView.
    unsafe {
        webview
            .webview()
            .CallDevToolsProtocolMethod(
                &HSTRING::from(method),
                &HSTRING::from(params.to_string()),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(()))),
            )
            .is_ok()
    }
}

/// Clears what one origin has stored in the view's profile (local storage,
/// IndexedDB, cache storage, service workers and the like). Returns whether
/// the request was issued.
pub fn clear_origin_storage(webview: &WebView, origin: &str) -> bool {
    let params = serde_json::json!({ "origin": origin, "storageTypes": "all" }).to_string();
    // SAFETY: plain method call on a live WebView.
    unsafe {
        webview
            .webview()
            .CallDevToolsProtocolMethod(
                &HSTRING::from("Storage.clearDataForOrigin"),
                &HSTRING::from(params),
                &CallDevToolsProtocolMethodCompletedHandler::create(Box::new(|_, _| Ok(()))),
            )
            .is_ok()
    }
}

/// The Evergreen runtime updates itself in the background; a running
/// environment keeps using the version it started with. Tell the browser so
/// it can suggest a restart.
fn attach_runtime_updates(webview: &WebView, sink: ViewSink) -> WinResult<()> {
    let mut token = 0i64;
    // SAFETY: registering an event handler on a live environment.
    unsafe {
        webview.environment().add_NewBrowserVersionAvailable(
            &NewBrowserVersionAvailableEventHandler::create(Box::new(move |_, _| {
                sink.send(ViewEvent::RuntimeUpdated);
                Ok(())
            })),
            &mut token,
        )
    }
}

/// Version of the installed WebView2 Runtime, if any.
pub fn runtime_version() -> Option<String> {
    wry::webview_version().ok().filter(|v| !v.is_empty())
}

/// Roles of the engine's processes as WebView2 reports them: `(pid, kind)`.
/// Ends a process at once. The self-test's stand-in for the engine's browser
/// process crashing.
pub fn terminate_process(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::CloseHandle,
        System::Threading::{OpenProcess, TerminateProcess, PROCESS_TERMINATE},
    };
    // SAFETY: the handle is opened, used and closed here.
    unsafe {
        let Ok(handle) = OpenProcess(PROCESS_TERMINATE, false, pid) else {
            return false;
        };
        let ended = TerminateProcess(handle, 1).is_ok();
        let _ = CloseHandle(handle);
        ended
    }
}

pub fn process_kinds(environment: &ICoreWebView2Environment) -> Vec<(u32, String)> {
    let mut kinds = Vec::new();
    // SAFETY: plain method calls on a live environment.
    unsafe {
        let Ok(environment) = environment.cast::<ICoreWebView2Environment8>() else {
            return kinds;
        };
        let Ok(collection) = environment.GetProcessInfos() else {
            return kinds;
        };
        let mut count = 0u32;
        if collection.Count(&mut count).is_err() {
            return kinds;
        }
        for index in 0..count {
            let Ok(info) = collection.GetValueAtIndex(index) else {
                continue;
            };
            let mut pid = 0i32;
            let mut kind = COREWEBVIEW2_PROCESS_KIND::default();
            if info.ProcessId(&mut pid).is_err() || info.Kind(&mut kind).is_err() {
                continue;
            }
            let name = match kind {
                COREWEBVIEW2_PROCESS_KIND_BROWSER => "browser",
                COREWEBVIEW2_PROCESS_KIND_RENDERER => "renderer",
                COREWEBVIEW2_PROCESS_KIND_GPU => "gpu",
                COREWEBVIEW2_PROCESS_KIND_UTILITY => "utility",
                COREWEBVIEW2_PROCESS_KIND_SANDBOX_HELPER => "sandbox_helper",
                _ => "other",
            };
            kinds.push((pid as u32, name.to_string()));
        }
    }
    kinds
}
