//! An extension's window: the page an extension's toolbar button opens,
//! shown under that button (see `crate::extensions::toolbar`).
//!
//! The engine offers no such window of its own, so it is a WebView of the
//! browser's, made in the engine of the active tab - every engine keeps its
//! own copy of an extension, with its own settings, and the window is the
//! one of the copy that works on that tab. It stays hidden until its page
//! has loaded and been measured, then it is placed under the button the way
//! the browser's own popups are, as large as its page asks, up to the
//! 800 x 600 Chromium allows an extension's window. While it is hidden it
//! is kept at the least height, as Chromium measures from there: a page
//! as tall as its view then says how tall its content is.
//!
//! It closes when anything else gets the focus (the page, the toolbar,
//! another application), on Escape, when its page closes itself, when the
//! window changes size or another tab is shown, when another popup opens -
//! and when the extension may not run any more. Once its developer tools
//! have been opened (Inspect in its context menu, or their keys in it), a
//! loss of focus no longer closes it: they take the focus, and the engine
//! does not say when they are closed. From then on it closes on all the
//! rest - Escape or another of the browser's keys in it, its button again, a
//! click into the page, a tab switch, a change of the window's size or full
//! screen, another popup, its page closing it, a link it opens - but not on
//! a click on the toolbar or in another application.

use std::time::{Duration, Instant};

use serde_json::Value;

use super::{logical_size, BrowserWindow};
use crate::{
    app::shell::{Core, UserEvent},
    browser::{
        commands::Command,
        layout::{popup_rect, popup_room, PopupAlign, Rect},
    },
    tabs::{InsertAt, TabId},
    ui::ipc::CmdError,
    webview::{
        events::{ViewEvent, ViewId},
        host::{create_extension_popup_view, ExtensionPopupSpec, ExtensionPopupView},
    },
};

/// The smallest and the largest window Chromium gives an extension.
const MIN_SIZE: f64 = 25.0;
const MAX_WIDTH: f64 = 800.0;
const MAX_HEIGHT: f64 = 600.0;
/// A click on the button of the extension whose window has just closed
/// because that same click took the focus away closes it - it does not open
/// it again.
const SAME_CLICK: Duration = Duration::from_millis(400);
/// How often the page of an open window is measured again: it can grow or
/// shrink as it is used.
const REMEASURE: Duration = Duration::from_millis(400);
/// How long an answer of the page is waited for before it is asked again:
/// the engine drops a question it could not put, and its answer never
/// comes.
const ANSWER_LIMIT: Duration = Duration::from_secs(2);
/// How long the engine gets to show the page before the window is given up.
const LOAD_LIMIT: Duration = Duration::from_secs(10);
/// A loss of focus right after the window was shown is the focus being
/// handed to it, not taken away.
const SETTLE: Duration = Duration::from_millis(150);
/// A page that does not say its size this long after it loaded is shown at
/// the size most extensions' windows have.
const MEASURE_LIMIT: Duration = Duration::from_millis(1500);
const FALLBACK_SIZE: (f64, f64) = (360.0, 480.0);
/// Narrower than any extension's window is really designed to be. A page
/// built to fill whatever width it is given, not its own - a header of
/// icons around a spacer, an empty state, a custom element with none of
/// its component's styles applied yet - answers the measuring script
/// (see its own doc) with whatever that happened to collapse to, not a
/// width anyone chose. Answered this narrow, it is shown at the size most
/// extensions' windows have instead, the same as a page that did not
/// answer at all.
const MIN_PLAUSIBLE_WIDTH: f64 = 200.0;

/// Why a window closes for a reason that is not the user, or the window's
/// own page, acting on it directly - see `close_extension_popup`.
const INCIDENTAL_CLOSE: &[&str] = &[
    "the window was resized",
    "another tab was activated",
    "its tab was closed",
    "the tab moved to another engine",
    "a popup opens",
    "the window went full screen",
    "the extension may not run any more",
    "the page got the focus",
    "another extension's window opens",
];

/// Measures the page: the width it takes when nothing holds it in (the way
/// Chromium sizes an extension's window to its page), and the height it has
/// at the width it is shown with. The height is that of the page's root
/// element, of what overflows its body, or of the lowest of its first few
/// hundred absolutely placed elements - never the root's scrollHeight: in
/// Chromium that is at least the height of the view.
///
/// The view is at the least height while it is measured (see the module),
/// so a page taller than that would get a scroll bar that narrows it, and
/// its text would take more lines than it does in the window. While it is
/// measured it has none, as in Chromium's own measuring. Whatever the
/// script changes is put back before it returns - the root's style, and
/// where the page was scrolled to - so the page never shows it. (A root
/// that had no style attribute gets none: Chromium writes the attribute of
/// a style changed by script only when it is read, so it is read before it
/// is removed, or it would be written back empty.)
pub const MEASURE_SCRIPT: &str = r#"(() => {
  const d = document.documentElement, b = document.body;
  if (!d || !b) return [0, 0];
  const style = d.style;
  const keep = (name) => [name, style.getPropertyValue(name), style.getPropertyPriority(name)];
  const restore = ([name, value, priority]) => {
    if (value) style.setProperty(name, value, priority); else style.removeProperty(name);
  };
  const x = scrollX, y = scrollY, styled = d.hasAttribute('style');
  const width = keep('width'), bar = keep('scrollbar-width');
  let widthBack = false;
  try {
    style.setProperty('scrollbar-width', 'none', 'important');
    style.setProperty('width', 'max-content', 'important');
    const w = Math.ceil(Math.max(d.getBoundingClientRect().width, b.scrollWidth));
    restore(width);
    widthBack = true;
    const s = getComputedStyle(b);
    const margins = (parseFloat(s.marginTop) || 0) + (parseFloat(s.marginBottom) || 0);
    let low = 0;
    const all = b.getElementsByTagName('*');
    for (let i = 0, n = Math.min(all.length, 400); i < n; i++) {
      if (getComputedStyle(all[i]).position === 'absolute') low = Math.max(low, all[i].getBoundingClientRect().bottom + scrollY);
    }
    const h = Math.ceil(Math.max(d.getBoundingClientRect().height, b.scrollHeight + margins, low));
    // A framework may wait for animation frames before mounting its UI.
    if ((!w || !h) && document.readyState === 'complete' && document.hidden)
      return { needsFrame: true };
    return [w, h];
  } finally {
    if (!widthBack) restore(width);
    restore(bar);
    if (!styled && !style.length) {
      d.getAttribute('style');
      d.removeAttribute('style');
    }
    if (scrollX !== x || scrollY !== y) scrollTo(x, y);
  }
})()"#;

/// What the window's own `window.ipc` sends back when [`FILE_CLICK_SCRIPT`]
/// sees a click that may open a native file dialog - one of the only two
/// messages its page is ever let send, and only when its exact text
/// matches one of them (`is_dialog_open_signal`).
const FILE_CLICK_SIGNAL: &str = "velocity:file-dialog-opening";

/// The other of the two ([`WEBAUTHN_SCRIPT`]): its page is about to ask
/// Windows for a security key or passkey ceremony, which takes the focus
/// the same way a file dialog does, for as long as the user is in it.
const WEBAUTHN_SIGNAL: &str = "velocity:webauthn-ceremony";

/// Installed once per document: a capturing click listener that reports,
/// over the window's own (and only) IPC channel, a click that lands on its
/// page's own `<input type="file">` - the one DOM event that always occurs,
/// whatever led to it: a direct click, one a `<label>` forwards to the
/// input the native way, or a script's own call to the input's `.click()`
/// (an Import button wired to a hidden input through a ref, say). Nothing
/// opens a native file dialog without one. Capturing, so a page that stops
/// the event from bubbling does not hide it from here too; passive, since
/// nothing here ever calls `preventDefault`.
const FILE_CLICK_SCRIPT: &str = r#"(() => {
  if (window.__velocityFileClickHook) return;
  window.__velocityFileClickHook = true;
  document.addEventListener('click', (e) => {
    let el = e.target;
    for (let i = 0; el && i < 3; i++, el = el.parentElement) {
      if (el.tagName === 'INPUT' && el.type === 'file') {
        if (window.ipc && window.ipc.postMessage) {
          window.ipc.postMessage('velocity:file-dialog-opening');
        }
        break;
      }
    }
  }, { capture: true, passive: true });
})()"#;

/// Installed once per document, alongside [`FILE_CLICK_SCRIPT`]: wraps
/// `navigator.credentials.get`/`.create`, the only two calls that can ask
/// Windows for a security-key or passkey ceremony, so its page's own call
/// is reported the moment it is made - before Windows has had any chance
/// to take the focus for it. The call itself is untouched; its result (or
/// its rejection) is passed straight through.
///
/// Unlike `FILE_CLICK_SCRIPT`, which can defer its own `window.ipc` check
/// to the moment of a click (long after installing), the wrap here has to
/// happen at install time - so the done-once guard is only set once that
/// has actually succeeded. Re-evaluating this (`measure_extension_popup`
/// does, on every measurement) is how a page that was not quite ready
/// the first time around still gets wrapped once it is.
const WEBAUTHN_SCRIPT: &str = r#"(() => {
  if (window.__velocityWebAuthnHook) return;
  const creds = navigator.credentials;
  if (!creds || !window.ipc || !window.ipc.postMessage) return;
  window.__velocityWebAuthnHook = true;
  for (const name of ['get', 'create']) {
    const original = creds[name];
    if (typeof original !== 'function') continue;
    creds[name] = function (...args) {
      window.ipc.postMessage('velocity:webauthn-ceremony');
      return original.apply(creds, args);
    };
  }
})()"#;

/// What the window's page sends when its own script asks for the options page
/// (`OPTIONS_SCRIPT`): the engine would open that page in a window of its
/// own, which WebView2 does not report as a new window, so it is opened here,
/// as a tab, instead.
const OPTIONS_SIGNAL: &str = "velocity:options-page";

/// Installed once per document: `chrome.runtime.openOptionsPage()` of the
/// page is replaced by a message to the browser, which opens the extension's
/// own options page as a tab (`OPTIONS_SIGNAL`). The page's call is not
/// passed on to the engine at all; the browser decides what it becomes.
/// Nothing is installed where the page has no `chrome.runtime` to replace.
const OPTIONS_SCRIPT: &str = r#"(() => {
  if (window.__velocityOptionsHook) return;
  const runtime = window.chrome && window.chrome.runtime;
  if (!runtime || typeof runtime.openOptionsPage !== 'function') return;
  if (!window.ipc || !window.ipc.postMessage) return;
  window.__velocityOptionsHook = true;
  runtime.openOptionsPage = function (callback) {
    window.ipc.postMessage('velocity:options-page');
    if (typeof callback === 'function') callback();
    return Promise.resolve();
  };
})()"#;

/// Whether an IPC message from an extension's window counts as its own
/// page reporting that a native dialog ([`FILE_CLICK_SCRIPT`]) or a
/// security-key/passkey ceremony ([`WEBAUTHN_SCRIPT`]) is, or is about to
/// be, open - checked again here, not just by the exact text:
/// `create_extension_popup_view`'s own IPC handler already keeps out a
/// message from a page that got onto this origin some other way, but a
/// late message from a document this window has since moved on from
/// (another of the same extension's pages, opened by a link) is still
/// worth telling apart from one of the current page's own.
fn is_dialog_open_signal(body: &str, source_url: &str, current_url: &str) -> bool {
    (body == FILE_CLICK_SIGNAL || body == WEBAUTHN_SIGNAL) && source_url == current_url
}

/// How long a signal that a native file dialog, or a security-key/passkey
/// ceremony, is open is believed for, at the most. [`FILE_CLICK_SIGNAL`]
/// and [`WEBAUTHN_SIGNAL`] are the page's own word - unlike the engine's
/// own `file_access` permission event, nothing here can confirm either is
/// genuinely still up, since the message a real one sends and the one a
/// page's script could send on its own look exactly alike. Neither is
/// ever open anywhere near this long, so bounding it this way costs
/// nothing real, while keeping a page that sends either without cause -
/// or keeps sending it - from shutting every other extension's window out
/// for good (see [`dialog_open_is_active`]).
const DIALOG_OPEN_MAX: Duration = Duration::from_secs(300);

/// Whether a dialog-open signal received `elapsed` ago (`None`: none was
/// received, or it was already cleared) still counts.
fn dialog_open_is_active(elapsed: Option<Duration>) -> bool {
    elapsed.is_some_and(|elapsed| elapsed < DIALOG_OPEN_MAX)
}

/// An extension's window that is open (or opening) in a browser window.
pub(crate) struct ExtensionPopup {
    view: ExtensionPopupView,
    /// The extension's identifier.
    extension: String,
    /// The tab that was active when it opened: links open next to it.
    tab: Option<TabId>,
    /// The engine it was made in.
    context: String,
    /// Where it goes, how large it is, and when its page is next measured.
    sizing: Sizing,
    /// Has had the focus since it was shown.
    focused: bool,
    /// Its developer tools were opened.
    inspected: bool,
    /// A `file_access` request of its page was granted, or its page's own
    /// script reported a click that may have opened a native file dialog
    /// (Import/Export), or a security-key/passkey ceremony it is about to
    /// ask Windows for ([`is_dialog_open_signal`]): the focus loss that
    /// goes with any of these is not one to close the window for - until
    /// [`DIALOG_OPEN_MAX`] has passed, or the focus comes back, whichever
    /// first (see [`dialog_open_is_active`]).
    dialog_open_since: Option<Instant>,
    /// Sites its script asked for on its own, which were not opened.
    refused: u32,
}

/// What a site the page of an extension's window was to go to - a link, a
/// new window, a navigation its handler did not let make - becomes.
#[derive(Debug, PartialEq)]
enum SiteRequest {
    /// Not a site: it goes nowhere.
    Nothing,
    /// The user asked for it (a click): a tab.
    Tab,
    /// Its script asked on its own - on a timer, or while it loads: it is
    /// not opened, as a page's pop-up is not. Nor is it offered in the
    /// pop-up notice of the tab under the window: that notice names the
    /// tab's site, which asked for nothing.
    Refused,
}

fn site_request(url: &str, user_gesture: bool) -> SiteRequest {
    if !crate::navigation::is_web_url(url) {
        SiteRequest::Nothing
    } else if user_gesture {
        SiteRequest::Tab
    } else {
        SiteRequest::Refused
    }
}

/// Where an extension's window goes and how large it is, and when its page
/// is asked for its size: the rules, apart from the view they are carried
/// out on.
#[derive(Debug)]
struct Sizing {
    /// The button it hangs from, in window coordinates.
    anchor: Rect,
    /// Placed and revealed.
    shown: Option<Instant>,
    /// The size it was given, or is to have once it is shown.
    size: (f64, f64),
    /// Its width has been set from a measurement of its page.
    sized: bool,
    /// Numbers the questions, so that a late answer to an earlier one is
    /// not taken for the latest.
    generation: u64,
    /// Its page loaded and was asked for its size, when it was not shown yet.
    measuring_since: Option<Instant>,
    /// Its view was made, and began to load its page.
    opened: Instant,
    /// When its page is to be asked (again).
    next_measure: Option<Instant>,
}

/// What the view of the window is to do after its page answered.
#[derive(Debug, PartialEq)]
enum Measured {
    Nothing,
    /// Still hidden: given these bounds, and its page asked again.
    MeasureAgain(Rect),
    /// Shown, at these bounds.
    Reveal(Rect),
    /// Already shown: given these bounds.
    Resize(Rect),
}

/// What is due for the window at a moment.
#[derive(Debug, PartialEq)]
enum Due {
    Nothing,
    /// Its page never came: it is given up.
    GiveUp,
    /// Its page did not say its size: shown at these bounds, the size most
    /// extensions' windows have.
    Fallback(Rect),
    /// Its page is to be asked for its size.
    Measure,
}

/// What the end of a navigation of the window's view means for it.
#[derive(Debug, PartialEq)]
enum Loaded {
    /// A page of its extension is there: it is measured.
    Measure,
    /// Its page did not come, and it was never shown: it closes.
    Close,
    Nothing,
}

/// The largest window an extension gets under `anchor`.
fn largest(window: (f64, f64), anchor: Rect) -> (f64, f64) {
    let room = popup_room(window.1, anchor, PopupAlign::End);
    (
        MAX_WIDTH.min(window.0 - 12.0).max(MIN_SIZE),
        MAX_HEIGHT.min(room).max(MIN_SIZE),
    )
}

impl Sizing {
    /// A window opening under `anchor`, and the bounds its view is made
    /// with: as wide as it may be, so that its page takes the width it
    /// wants, and as low as it may be.
    fn new(window: (f64, f64), anchor: Rect, now: Instant) -> (Sizing, Rect) {
        let largest = largest(window, anchor);
        let sizing = Sizing {
            anchor,
            shown: None,
            size: largest,
            sized: false,
            generation: 0,
            measuring_since: None,
            opened: now,
            next_measure: None,
        };
        let bounds = popup_rect(window, anchor, (largest.0, MIN_SIZE), PopupAlign::End);
        (sizing, bounds)
    }

    /// Its view was made and begins to load its page `now`: the time the
    /// page gets ([`LOAD_LIMIT`]) counts from then. Making the view can take
    /// seconds on a busy machine, and its page has none of them.
    fn started(&mut self, now: Instant) {
        self.opened = now;
    }

    fn bounds(&self, window: (f64, f64)) -> Rect {
        popup_rect(window, self.anchor, self.size, PopupAlign::End)
    }

    /// Its page is asked for its size: the number of the question.
    fn ask(&mut self, now: Instant) -> u64 {
        self.generation += 1;
        if self.shown.is_none() {
            self.measuring_since.get_or_insert(now);
        }
        // Should the answer never come, the page is asked again.
        self.next_measure = Some(now + ANSWER_LIMIT);
        self.generation
    }

    /// The question could not be put to the page: it is put again later.
    fn not_asked(&mut self, now: Instant) {
        self.next_measure = Some(now + REMEASURE);
    }

    /// The page answered question `generation`.
    fn answered(
        &mut self,
        generation: u64,
        answer: &str,
        window: (f64, f64),
        now: Instant,
    ) -> Measured {
        if generation != self.generation {
            return Measured::Nothing;
        }
        if self.shown.is_none()
            && answer.contains("needsFrame")
            && serde_json::from_str::<serde_json::Value>(answer)
                .is_ok_and(|v| v["needsFrame"] == true)
        {
            // Hidden Chromium pages cannot reliably receive animation frames.
            // Reveal at bounded dimensions and keep measuring after the first paint.
            return Measured::Reveal(self.initial_bounds(window));
        }
        let Some((width, height)) = parse_size(answer) else {
            // Nothing to go by - a page with nothing in it yet, say: it is
            // asked again, shown or not, as it may fill up.
            self.next_measure = Some(now + REMEASURE);
            return Measured::Nothing;
        };
        let largest = largest(window, self.anchor);
        // A width this narrow is never one a page's design chose - see
        // MIN_PLAUSIBLE_WIDTH.
        let width = if width < MIN_PLAUSIBLE_WIDTH {
            FALLBACK_SIZE.0
        } else {
            width
        };
        let size = (
            width.clamp(MIN_SIZE, largest.0),
            height.clamp(MIN_SIZE, largest.1),
        );
        let changed = (size.0 - self.size.0).abs() > 1.0 || (size.1 - self.size.1).abs() > 1.0;
        if self.shown.is_some() {
            self.next_measure = Some(now + REMEASURE);
            return if changed {
                self.size = size;
                Measured::Resize(self.bounds(window))
            } else {
                Measured::Nothing
            };
        }
        self.size = size;
        if !self.sized {
            // The height was read at the largest width: it is read again at
            // the width the window has now - still at the least height.
            self.sized = true;
            return Measured::MeasureAgain(popup_rect(
                window,
                self.anchor,
                (size.0, MIN_SIZE),
                PopupAlign::End,
            ));
        }
        Measured::Reveal(self.bounds(window))
    }

    fn revealed(&mut self, now: Instant) {
        self.shown = Some(now);
        self.next_measure = Some(now + REMEASURE);
    }

    fn initial_bounds(&mut self, window: (f64, f64)) -> Rect {
        let largest = largest(window, self.anchor);
        self.size = (
            FALLBACK_SIZE.0.min(largest.0),
            FALLBACK_SIZE.1.min(largest.1),
        );
        self.bounds(window)
    }

    /// What is due at `now`.
    fn tick(&mut self, now: Instant, window: impl FnOnce() -> (f64, f64)) -> Due {
        if self.shown.is_none() && now.duration_since(self.opened) >= LOAD_LIMIT {
            return Due::GiveUp;
        }
        if self.shown.is_none()
            && self
                .measuring_since
                .is_some_and(|since| now.duration_since(since) >= MEASURE_LIMIT)
        {
            return Due::Fallback(self.initial_bounds(window()));
        }
        if self.next_measure.is_some_and(|due| now >= due) {
            self.next_measure = None;
            return Due::Measure;
        }
        Due::Nothing
    }

    /// When the window next wants attention.
    fn due(&self) -> Option<Instant> {
        let limit = (self.shown.is_none()).then_some(self.opened + LOAD_LIMIT);
        let measured = self
            .measuring_since
            .filter(|_| self.shown.is_none())
            .map(|since| since + MEASURE_LIMIT);
        [self.next_measure, limit, measured]
            .into_iter()
            .flatten()
            .min()
    }
}

/// What a navigation of the window's view that ended means for it.
/// `superseded`: it is not the navigation the view is busy with - a newer
/// one replaced it (its page went on to another of its pages while it
/// loaded, say), or it was never let start (a page of somewhere else); its
/// failure says nothing of the page the window is loading, which is given
/// up only when it fails itself or takes too long.
fn after_navigation(own_page: bool, success: bool, superseded: bool, shown: bool) -> Loaded {
    if success && own_page {
        Loaded::Measure
    } else if shown || (!success && superseded) {
        Loaded::Nothing
    } else {
        Loaded::Close
    }
}

/// Whether an extension's own window (its popup, not a tab) may have what
/// it is asking for. It gets no infobar of its own - a prompt over a
/// 25x600px window a click away from closing would be unusable, and the
/// engine offers no deferral path that still resolves once the window is
/// gone - so the decision is made on the spot, from the kind alone.
///
/// Only what a user's own click can trigger is allowed, same as real
/// Chromium needs no extra prompt for: reading back what that click just
/// put on the clipboard, and `showOpenFilePicker`/`showSaveFilePicker`,
/// whose native file dialog is itself the consent the user gives (the
/// engine's `file_access` kind). Everything else - camera, microphone,
/// geolocation, notifications, autoplay, sensors - stays denied: an
/// extension's own window has no business asking a site visitor for those,
/// and a kind that is not user-initiated is never a reaction to a click to
/// begin with.
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn extension_window_permission(kind: &str, user_initiated: bool) -> bool {
    user_initiated && matches!(kind, "clipboard_read" | "file_access")
}

/// Why an extension's window is not opened.
fn unavailable() -> CmdError {
    CmdError::new(
        "extension_page_unavailable",
        "this extension has no window, or does not run",
    )
}

/// The page of extension `id`'s window, if the window may open now. Not for
/// an extension the engine refused: it has none of its pages, and its button
/// opens its menu instead, which says why.
fn popup_url(core: &Core, id: &str) -> Option<String> {
    if core.extension_problems.contains_key(id) {
        return None;
    }
    core.extension_popup_url(id)
}

impl BrowserWindow {
    /// Opens the window of extension `id` under `anchor`, or closes it if it
    /// is open - the button works both ways.
    pub fn open_extension_popup(
        &mut self,
        core: &mut Core,
        id: &str,
        anchor: Rect,
    ) -> Result<(), CmdError> {
        if !anchor.is_finite() {
            return Err(CmdError::invalid("the anchor is not a rectangle"));
        }
        if self.private {
            return Err(CmdError::new(
                "extension_private",
                "extensions do not run in private windows",
            ));
        }
        if self
            .extension_popup
            .as_ref()
            .is_some_and(|open| open.extension == id)
        {
            self.close_extension_popup("its button was pressed again", true);
            return Ok(());
        }
        if self
            .extension_popup_closed
            .take()
            .is_some_and(|(closed, at)| closed == id && at.elapsed() < SAME_CLICK)
        {
            return Ok(());
        }
        if !cfg!(windows) {
            // Only WebView2 runs extensions.
            return Err(unavailable());
        }
        let url = popup_url(core, id).ok_or_else(unavailable)?;
        let tab = self.strip.active_id();
        let context = self.context_of(tab);
        // One popup at a time: the browser's own goes, without handing the
        // focus back to the page - the extension's window takes it. Not
        // when the one already open may have a native file dialog up -
        // destroying its view out from under that is worse than leaving
        // this click without effect.
        self.hide_overlay(core, "an extension's window opens");
        if !self.close_extension_popup("another extension's window opens", false) {
            return Err(CmdError::new(
                "extension_dialog_open",
                "another extension's window has a file dialog open",
            ));
        }
        core.ensure_context(&context).map_err(CmdError::internal)?;

        let (mut sizing, bounds) = Sizing::new(logical_size(&self.window), anchor, Instant::now());
        let view_id = core.allocate_view_id();
        let sink = core.sink(self.window.id(), view_id);
        let spec = ExtensionPopupSpec {
            id: view_id,
            url: url.clone(),
            bounds,
            appearance: core.appearance(),
            devtools: core.settings.devtools_enabled,
            general_autofill: core.settings.general_autofill,
            password_autosave: core.settings.password_autosave,
            download_dir: core.download_dir(),
            windows: core
                .windowed_extensions
                .get(&context)
                .is_some_and(|ids| ids.contains(id)),
        };
        let created = {
            let parent = self.parent();
            let Some(engine) = core.contexts.get_mut(&context) else {
                return Err(unavailable());
            };
            create_extension_popup_view(&parent, engine, spec, sink)
        };
        let view = created.map_err(|err| {
            tracing::warn!(%err, "an extension's window could not be made");
            CmdError::internal("the extension's window could not be made")
        })?;
        // Its page begins to load only now (making the view waits for the
        // engine, and the window's thread with it).
        sizing.started(Instant::now());
        tracing::debug!(extension = id, %context, "an extension's window opens");
        self.extension_popup = Some(ExtensionPopup {
            view,
            extension: id.to_string(),
            tab,
            context,
            sizing,
            focused: false,
            inspected: false,
            dialog_open_since: None,
            refused: 0,
        });
        Ok(())
    }

    /// Closes the extension's window, if one is open. `refocus`: the page
    /// gets the focus back (the window was closed with Escape, or closed
    /// itself); not when something else was clicked, which has it now - nor
    /// when the window was never shown, as it never had the focus to give
    /// back, and what has it now keeps it.
    ///
    /// `why` names an automatic side effect of something else
    /// ([`INCIDENTAL_CLOSE`]) - a tab switch, a resize, the extension
    /// itself going away - and a native file dialog, or a security-key or
    /// passkey ceremony, may genuinely still be open
    /// ([`dialog_open_is_active`]): the window is left alone instead,
    /// since a user or the window's own page acting directly on it
    /// (Escape, its button pressed again, its own page closing it) could
    /// not really have happened at the same time anyway, and destroying
    /// the view a dialog or a ceremony may still depend on is worse than a
    /// window that outlives its reason to close by a moment (at most
    /// [`DIALOG_OPEN_MAX`], including for a page that only claims one is
    /// open). Returns whether the window is closed
    /// (nothing was open counts) - false only when left open for this.
    pub fn close_extension_popup(&mut self, why: &'static str, refocus: bool) -> bool {
        let dialog_open = dialog_open_is_active(
            self.extension_popup
                .as_ref()
                .and_then(|open| open.dialog_open_since)
                .map(|since| since.elapsed()),
        );
        if dialog_open && INCIDENTAL_CLOSE.contains(&why) {
            return false;
        }
        let Some(open) = self.extension_popup.take() else {
            return true;
        };
        tracing::debug!(extension = %open.extension, why, "an extension's window closes");
        self.extension_popup_last_close = Some(why);
        open.view.set_visible(false);
        if !refocus {
            self.extension_popup_closed = Some((open.extension, Instant::now()));
        }
        let refocus = refocus && open.sizing.shown.is_some();
        // A download its page started (an extension's "Export", say) keeps
        // the view alive, hidden, until it finishes - exactly like a closed
        // tab's view (`remove_view`) - instead of destroying it, and the
        // transfer with it, the moment anything else takes the focus.
        if open.view.has_active_downloads() {
            self.detached_extension_popups
                .insert(open.view.id, open.view);
        } else {
            drop(open.view);
        }
        if refocus {
            if let Some(view) = self.active_view() {
                view.focus();
            }
        }
        true
    }

    /// The identifier of the extension whose window is open.
    pub fn extension_popup_of(&self) -> Option<&str> {
        self.extension_popup
            .as_ref()
            .map(|open| open.extension.as_str())
    }

    /// Is the extension's window placed and visible?
    pub fn extension_popup_shown(&self) -> bool {
        self.extension_popup_shown_for().is_some()
    }

    /// How long the extension's window has been shown, if it is.
    pub fn extension_popup_shown_for(&self) -> Option<Duration> {
        self.extension_popup
            .as_ref()
            .and_then(|open| open.sizing.shown)
            .map(|shown| shown.elapsed())
    }

    /// Has the extension's window had the focus since it was shown?
    pub fn extension_popup_focused(&self) -> bool {
        self.extension_popup
            .as_ref()
            .is_some_and(|open| open.sizing.shown.is_some() && open.focused)
    }

    /// The view of the open extension's window.
    /// Why the last extension's window closed (the self-test's report).
    pub fn extension_popup_last_close(&self) -> Option<&'static str> {
        self.extension_popup_last_close
    }

    pub fn extension_popup_view(&self) -> Option<&ExtensionPopupView> {
        self.extension_popup.as_ref().map(|open| &open.view)
    }

    /// The extension window's view with this id - open, or kept only to
    /// finish a download its page started after being closed (see
    /// `close_extension_popup`, `detached_extension_popups`).
    pub fn extension_popup_view_by_id(&self, view: ViewId) -> Option<&ExtensionPopupView> {
        self.extension_popup_view()
            .filter(|popup| popup.id == view)
            .or_else(|| self.detached_extension_popups.get(&view))
    }

    /// The rectangle the extension's window was last given, and the button
    /// it hangs from.
    pub fn extension_popup_placement(&self) -> Option<(Rect, Rect)> {
        let open = self.extension_popup.as_ref()?;
        let size = logical_size(&self.window);
        Some((open.sizing.bounds(size), open.sizing.anchor))
    }

    /// What the extensions menu shows in this window.
    pub fn extensions_menu_data(&self, core: &Core) -> Value {
        crate::extensions::toolbar::menu(
            &core.extensions_installed,
            &core.extension_problems,
            core.extension_state(),
            self.private,
            self.active_page_kind(),
        )
    }

    /// What the menu of extension `id`'s button shows in this window.
    pub fn extension_menu_data(&self, core: &Core, id: &str) -> Value {
        crate::extensions::toolbar::item_menu(
            &core.extensions_installed,
            &core.extension_problems,
            core.extension_state(),
            self.private,
            self.active_page_kind(),
            id,
        )
    }

    fn active_page_kind(&self) -> &'static str {
        self.strip
            .active()
            .map(|tab| crate::extensions::toolbar::page_kind(&tab.url))
            .unwrap_or("other")
    }

    /// The extensions changed while their menu is open: it is told.
    pub fn extensions_menu_changed(&self, core: &Core) {
        if self.overlay_kind() == Some("extensions_menu") {
            self.overlay_event("extensions.update", &self.extensions_menu_data(core));
        }
    }

    /// The extensions changed: an open window whose page may not be shown
    /// any more (turned off, removed, held back, refused by the engine)
    /// closes.
    pub fn check_extension_popup(&mut self, core: &Core) {
        let gone = self
            .extension_popup
            .as_ref()
            .is_some_and(|open| popup_url(core, &open.extension).is_none());
        if gone {
            self.close_extension_popup("the extension may not run any more", false);
        }
    }

    /// An event of the extension's window.
    pub(crate) fn on_extension_popup_event(&mut self, core: &mut Core, event: ViewEvent) {
        let Some(open) = self.extension_popup.as_mut() else {
            return;
        };
        match event {
            // A page of the extension is there (the first, or one it went
            // on to): measure it.
            ViewEvent::NavResult {
                url,
                success,
                superseded,
                ..
            } => {
                let own_page =
                    crate::extensions::id::extension_of_url(&url) == Some(open.extension.as_str());
                match after_navigation(own_page, success, superseded, open.sizing.shown.is_some()) {
                    Loaded::Measure => self.measure_extension_popup(core),
                    Loaded::Close => {
                        tracing::warn!(extension = %open.extension, "an extension's window did not load");
                        self.close_extension_popup("its page did not load", true);
                    }
                    Loaded::Nothing => {}
                }
            }
            ViewEvent::LoadFinished { url } => {
                if crate::extensions::id::extension_of_url(&url) == Some(open.extension.as_str()) {
                    self.measure_extension_popup(core);
                }
            }
            ViewEvent::Focused { .. } => {
                open.focused = true;
                open.dialog_open_since = None;
            }
            ViewEvent::FocusLost => {
                let settled = open
                    .sizing
                    .shown
                    .is_some_and(|shown| shown.elapsed() >= SETTLE);
                let dialog_open =
                    dialog_open_is_active(open.dialog_open_since.map(|since| since.elapsed()));
                if settled && open.focused && !open.inspected && !dialog_open {
                    self.close_extension_popup("something else got the focus", false);
                }
            }
            // Its own file dialog is about to take the focus (see
            // `attach_extension_popup_events`): not a reason to close it.
            ViewEvent::FileDialogOpening => open.dialog_open_since = Some(Instant::now()),
            // The page itself reports the same: a native file dialog
            // (`FILE_CLICK_SCRIPT`) or a security-key/passkey ceremony
            // (`WEBAUTHN_SCRIPT`) about to take the focus the same way.
            ViewEvent::Ipc { source_url, body } => {
                if body == OPTIONS_SIGNAL && source_url == open.view.url() {
                    // Its own page asked for its options page: a tab, as
                    // "See All Options" should give, and this window goes.
                    let extension = open.extension.clone();
                    let context = open.context.clone();
                    self.close_extension_popup("it opened an options page", false);
                    crate::extensions::commands::open_options_tab(self, core, &extension, &context);
                } else if is_dialog_open_signal(&body, &source_url, &open.view.url()) {
                    open.dialog_open_since = Some(Instant::now());
                }
            }
            ViewEvent::CloseRequested => {
                self.close_extension_popup("its page closed it", true);
            }
            ViewEvent::ProcessFailed { kind } => {
                tracing::warn!(%kind, "the engine process of an extension's window failed");
                self.close_extension_popup("its engine process failed", true);
            }
            ViewEvent::Command(Command::Escape) => {
                self.close_extension_popup("Escape", true);
            }
            // Inspect, from its menu or its keys: the developer tools of this
            // window, not of the tab under it. They are a window of their
            // own and take the focus, which does not close this one from
            // then on.
            ViewEvent::Command(Command::DevTools) => {
                if core.settings.devtools_enabled {
                    open.inspected = true;
                    open.view.open_devtools();
                }
            }
            ViewEvent::Command(command) => {
                // The browser's shortcuts work in it, as anywhere.
                self.close_extension_popup("a shortcut was used", true);
                self.run_command(core, command);
            }
            // "See All Options" in the window's own menu: the options page, as
            // a tab. Not for a script that asks on its own.
            // A link to a site: a tab, next to the one it was opened over.
            ViewEvent::NewWindow {
                url, user_gesture, ..
            } => {
                if let Some(extension) = crate::extensions::id::options_request_of(&url) {
                    if user_gesture {
                        let context = open.context.clone();
                        self.close_extension_popup("it opened an options page", false);
                        crate::extensions::commands::open_options_tab(
                            self, core, extension, &context,
                        );
                    } else {
                        tracing::info!(
                            user_gesture,
                            "an options page was asked for in a popup without a user gesture; not opened"
                        );
                    }
                    return;
                }
                match site_request(&url, user_gesture) {
                    SiteRequest::Nothing => {}
                    SiteRequest::Refused => {
                        open.refused = open.refused.saturating_add(1);
                        // Said once a window in the log: a script on a timer
                        // would fill it. The address is not written down.
                        if open.refused == 1 {
                            tracing::info!(
                                extension = %open.extension,
                                "the script of an extension's window asked for a site on its own: not opened"
                            );
                        } else {
                            tracing::debug!(extension = %open.extension, refused = open.refused, "a site was not opened");
                        }
                    }
                    SiteRequest::Tab => {
                        let (tab, context) = (open.tab, open.context.clone());
                        let tab = tab.filter(|tab| self.strip.get(*tab).is_some());
                        if tab.is_some_and(|tab| !self.popup_allowance(tab)) {
                            return;
                        }
                        self.close_extension_popup("it opened a tab", false);
                        let at = tab.map(InsertAt::AfterOpener).unwrap_or(InsertAt::End);
                        self.open_tab(core, &url, at, true, tab, &context);
                    }
                }
            }
            // A file its own page saved (its "Export", say): a real
            // download, tracked and shown exactly like a tab's.
            ViewEvent::Download(download_event) => {
                let id = open.view.id;
                self.on_download_event(core, id, download_event);
            }
            _ => {}
        }
    }

    /// Asks the page of the extension's window for its size.
    fn measure_extension_popup(&mut self, core: &Core) {
        let Some(open) = self.extension_popup.as_mut() else {
            return;
        };
        // Idempotent on the page's side: harmless to ask again on every
        // measurement, and this keeps it installed across a page that
        // replaces its own content without a fresh navigation.
        open.view.eval(FILE_CLICK_SCRIPT);
        open.view.eval(WEBAUTHN_SCRIPT);
        open.view.eval(OPTIONS_SCRIPT);
        let generation = open.sizing.ask(Instant::now());
        let view = open.view.id;
        let window = self.window.id();
        let events = core.events.clone();
        let asked = open.view.eval_with_result(MEASURE_SCRIPT, move |answer| {
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                if let Some(win) = app.windows.get_mut(&window) {
                    win.extension_popup_measured(&app.core, view, generation, &answer);
                }
            })));
        });
        if !asked {
            open.sizing.not_asked(Instant::now());
        }
    }

    /// The page of the extension's window said how large it is: the window
    /// takes that size (within limits), under its button, and is shown.
    pub(crate) fn extension_popup_measured(
        &mut self,
        core: &Core,
        view: ViewId,
        generation: u64,
        answer: &str,
    ) {
        let window = logical_size(&self.window);
        let Some(open) = self.extension_popup.as_mut() else {
            return;
        };
        // Not necessarily still the window this was asked for at all: it
        // may have closed and a different popup - another click of the
        // same button, or of a different extension's - opened since, with
        // a generation of its own that this stale answer's could collide
        // with by coincidence.
        if open.view.id != view {
            return;
        }
        match open
            .sizing
            .answered(generation, answer, window, Instant::now())
        {
            Measured::Nothing => {}
            Measured::Resize(bounds) => open.view.set_bounds(bounds),
            Measured::MeasureAgain(bounds) => {
                open.view.set_bounds(bounds);
                self.measure_extension_popup(core);
            }
            Measured::Reveal(bounds) => {
                open.view.set_bounds(bounds);
                self.reveal_extension_popup();
            }
        }
    }

    /// Shows the extension's window where it was placed, and gives it the
    /// focus.
    fn reveal_extension_popup(&mut self) {
        let Some(open) = self.extension_popup.as_mut() else {
            return;
        };
        open.view.raise();
        open.view.set_visible(true);
        open.view.focus();
        open.sizing.revealed(Instant::now());
        self.focus_later.set(false);
        tracing::debug!(
            width = open.sizing.size.0,
            height = open.sizing.size.1,
            "an extension's window is shown"
        );
    }

    /// Measures an open extension's window again when it is time, and gives
    /// up on one whose page never came.
    pub fn extension_popup_tick(&mut self, core: &Core, now: Instant) {
        let Some(open) = self.extension_popup.as_mut() else {
            return;
        };
        let window = &self.window;
        match open.sizing.tick(now, || logical_size(window)) {
            Due::Nothing => {}
            Due::GiveUp => {
                tracing::warn!(extension = %open.extension, "an extension's window took too long to load");
                self.close_extension_popup("its page took too long", true);
            }
            Due::Fallback(bounds) => {
                tracing::warn!(extension = %open.extension, "the page of an extension's window did not say its size");
                open.view.set_bounds(bounds);
                self.reveal_extension_popup();
            }
            Due::Measure => self.measure_extension_popup(core),
        }
    }

    /// When the extension's window next wants attention.
    pub fn extension_popup_due(&self) -> Option<Instant> {
        self.extension_popup.as_ref()?.sizing.due()
    }
}

/// Reads `[width, height]` as the measuring script answers.
fn parse_size(answer: &str) -> Option<(f64, f64)> {
    let value: serde_json::Value = serde_json::from_str(answer).ok()?;
    let width = value.get(0)?.as_f64()?;
    let height = value.get(1)?.as_f64()?;
    (width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0)
        .then_some((width, height))
}

#[cfg(test)]
mod tests {
    use super::*;

    const WINDOW: (f64, f64) = (1280.0, 800.0);
    /// A button on the toolbar, near the window's right edge.
    const BUTTON: Rect = Rect::new(1100.0, 44.0, 32.0, 32.0);

    #[test]
    fn the_size_a_page_answers_is_read() {
        assert_eq!(parse_size("[320, 480]"), Some((320.0, 480.0)));
        assert_eq!(parse_size("[0, 0]"), None);
        assert_eq!(parse_size("null"), None);
        assert_eq!(parse_size("\"[1,2]\""), None);
        assert_eq!(parse_size("[1e400, 3]"), None);
    }

    #[test]
    fn a_window_is_measured_at_the_least_height_and_shown_at_the_size_of_its_page() {
        let now = Instant::now();
        let (mut sizing, made) = Sizing::new(WINDOW, BUTTON, now);
        // Made as wide as an extension's window may be, and as low.
        assert_eq!((made.width, made.height), (800.0, MIN_SIZE));
        assert_eq!(made.y, BUTTON.bottom() + 4.0);
        // The page takes 300 px; at 800 px it is not as tall as it will be.
        let first = sizing.ask(now);
        let again = sizing.answered(first, "[300, 120]", WINDOW, now);
        // Measured again at its own width - and still at the least height,
        // so that a page as tall as its view is not taken to be that tall.
        let Measured::MeasureAgain(bounds) = again else {
            panic!("the window was not measured again: {again:?}");
        };
        assert_eq!((bounds.width, bounds.height), (300.0, MIN_SIZE));
        assert_eq!(bounds.right(), BUTTON.right());
        assert!(sizing.shown.is_none());
        let second = sizing.ask(now);
        let shown = sizing.answered(second, "[300, 180]", WINDOW, now);
        assert_eq!(
            shown,
            Measured::Reveal(Rect::new(832.0, BUTTON.bottom() + 4.0, 300.0, 180.0))
        );
        sizing.revealed(now);
        // Shown, it follows its page: larger, then smaller again.
        let third = sizing.ask(now);
        assert!(matches!(
            sizing.answered(third, "[300, 240]", WINDOW, now),
            Measured::Resize(bounds) if bounds.height == 240.0
        ));
        let fourth = sizing.ask(now);
        assert!(matches!(
            sizing.answered(fourth, "[300, 180]", WINDOW, now),
            Measured::Resize(bounds) if bounds.height == 180.0
        ));
        let fifth = sizing.ask(now);
        assert_eq!(
            sizing.answered(fifth, "[300, 180]", WINDOW, now),
            Measured::Nothing
        );
    }

    #[test]
    fn a_window_is_no_larger_than_chromium_allows_nor_than_the_room_under_its_button() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new((1280.0, 400.0), BUTTON, now);
        let first = sizing.ask(now);
        let Measured::MeasureAgain(bounds) =
            sizing.answered(first, "[2000, 900]", (1280.0, 400.0), now)
        else {
            panic!("not measured again");
        };
        assert_eq!((bounds.width, bounds.height), (800.0, MIN_SIZE));
        let second = sizing.ask(now);
        let Measured::Reveal(bounds) = sizing.answered(second, "[2000, 900]", (1280.0, 400.0), now)
        else {
            panic!("not shown");
        };
        // The room under the button: 400 - 80 (its bottom and the gap) - 6.
        assert_eq!((bounds.width, bounds.height), (800.0, 314.0));
    }

    #[test]
    fn a_width_too_narrow_to_be_anyone_s_design_is_shown_at_the_fallback_width() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        // A header of icons around a spacer, say, measured in real
        // Chromium: nothing of its own width to answer with, so the page
        // answers with whatever that collapsed to - not a design anyone
        // chose.
        let first = sizing.ask(now);
        let Measured::MeasureAgain(bounds) = sizing.answered(first, "[88, 340]", WINDOW, now)
        else {
            panic!("not measured again");
        };
        // The fallback width, not the answer - its height is kept, since
        // only a page's width can be measured this way.
        assert_eq!((bounds.width, bounds.height), (FALLBACK_SIZE.0, MIN_SIZE));
        let second = sizing.ask(now);
        let Measured::Reveal(bounds) = sizing.answered(second, "[88, 340]", WINDOW, now) else {
            panic!("not shown");
        };
        assert_eq!((bounds.width, bounds.height), (FALLBACK_SIZE.0, 340.0));
    }

    #[test]
    fn a_width_right_at_the_edge_of_plausible_is_kept() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        let first = sizing.ask(now);
        let Measured::MeasureAgain(bounds) = sizing.answered(first, "[200, 150]", WINDOW, now)
        else {
            panic!("not measured again");
        };
        assert_eq!((bounds.width, bounds.height), (200.0, MIN_SIZE));
    }

    #[test]
    fn a_late_answer_is_not_taken_for_the_latest() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        let first = sizing.ask(now);
        let second = sizing.ask(now);
        assert_eq!(
            sizing.answered(first, "[300, 180]", WINDOW, now),
            Measured::Nothing
        );
        assert!(!sizing.sized);
        assert!(matches!(
            sizing.answered(second, "[300, 180]", WINDOW, now),
            Measured::MeasureAgain(_)
        ));
    }

    #[test]
    fn hidden_loaded_popup_can_paint_before_reporting_its_size() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        let first = sizing.ask(now);
        assert!(matches!(
            sizing.answered(first, r#"{"needsFrame":true}"#, WINDOW, now),
            Measured::Reveal(_)
        ));
        sizing.revealed(now);
        let next = sizing.ask(now);
        assert!(matches!(
            sizing.answered(next, "[310,410]", WINDOW, now),
            Measured::Resize(_)
        ));
    }

    #[test]
    fn a_page_that_answers_with_nothing_is_asked_again_shown_or_not() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        // Hidden: an empty page answers [0, 0].
        let first = sizing.ask(now);
        assert_eq!(
            sizing.answered(first, "[0, 0]", WINDOW, now),
            Measured::Nothing
        );
        assert_eq!(sizing.next_measure, Some(now + REMEASURE));
        assert_eq!(sizing.tick(now + REMEASURE, || WINDOW), Due::Measure);
        // Shown at the size most windows have, as it never said its own.
        let second = sizing.ask(now + REMEASURE);
        sizing.answered(second, "[0, 0]", WINDOW, now + REMEASURE);
        let Due::Fallback(bounds) = sizing.tick(now + MEASURE_LIMIT, || WINDOW) else {
            panic!("not shown at the fallback size");
        };
        assert_eq!((bounds.width, bounds.height), FALLBACK_SIZE);
        sizing.revealed(now + MEASURE_LIMIT);
        // Shown: an unreadable answer, or one that never comes, does not end
        // the measuring - the page is asked until it says its size.
        let mut at = now + MEASURE_LIMIT;
        for answer in ["[0, 0]", "null", ""] {
            at += REMEASURE;
            assert_eq!(sizing.tick(at, || WINDOW), Due::Measure);
            let asked = sizing.ask(at);
            assert_eq!(
                sizing.answered(asked, answer, WINDOW, at),
                Measured::Nothing
            );
            assert_eq!(sizing.due(), Some(at + REMEASURE));
        }
        at += REMEASURE;
        assert_eq!(sizing.tick(at, || WINDOW), Due::Measure);
        sizing.ask(at);
        // No answer at all.
        assert_eq!(sizing.tick(at + REMEASURE, || WINDOW), Due::Nothing);
        assert_eq!(sizing.tick(at + ANSWER_LIMIT, || WINDOW), Due::Measure);
        // A question that could not be put.
        sizing.not_asked(at + ANSWER_LIMIT);
        assert_eq!(sizing.due(), Some(at + ANSWER_LIMIT + REMEASURE));
        // And once it has content, it gets its size.
        at += ANSWER_LIMIT + REMEASURE;
        assert_eq!(sizing.tick(at, || WINDOW), Due::Measure);
        let asked = sizing.ask(at);
        assert!(matches!(
            sizing.answered(asked, "[300, 150]", WINDOW, at),
            Measured::Resize(bounds) if (bounds.width, bounds.height) == (300.0, 150.0)
        ));
    }

    #[test]
    fn a_page_that_never_comes_is_given_up() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        let unused_size = || panic!("window size queried outside fallback");
        assert_eq!(sizing.due(), Some(now + LOAD_LIMIT));
        assert_eq!(sizing.tick(now + SETTLE, unused_size), Due::Nothing);
        assert_eq!(sizing.tick(now + LOAD_LIMIT, unused_size), Due::GiveUp);
    }

    #[test]
    fn the_page_gets_its_time_from_when_its_view_exists() {
        // Asked for, and its view took 12 s to make on a busy machine: its
        // page has had none of its time yet.
        let asked = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, asked);
        let made = asked + Duration::from_secs(12);
        sizing.started(made);
        assert_eq!(sizing.due(), Some(made + LOAD_LIMIT));
        assert_eq!(sizing.tick(made, || WINDOW), Due::Nothing);
        assert_eq!(
            sizing.tick(made + LOAD_LIMIT - Duration::from_millis(1), || WINDOW),
            Due::Nothing
        );
        assert_eq!(sizing.tick(made + LOAD_LIMIT, || WINDOW), Due::GiveUp);
    }

    #[test]
    fn a_site_the_script_asks_for_on_its_own_is_not_opened_nor_put_on_the_tab() {
        assert_eq!(
            site_request("https://ads.example/x", true),
            SiteRequest::Tab
        );
        // On a timer, or while the page loads: refused - not a pop-up the
        // site of the tab under the window would be said to have tried.
        assert_eq!(
            site_request("https://ads.example/x", false),
            SiteRequest::Refused
        );
        // Not a site: nowhere, clicked or not.
        for url in ["velocity://settings", "file:///C:/x", "javascript:alert(1)"] {
            assert_eq!(site_request(url, true), SiteRequest::Nothing, "{url}");
            assert_eq!(site_request(url, false), SiteRequest::Nothing, "{url}");
        }
    }

    #[test]
    fn only_the_failure_of_the_page_it_is_loading_closes_a_window_never_shown() {
        // A page of its own extension is there: measured, shown or not.
        assert_eq!(after_navigation(true, true, false, false), Loaded::Measure);
        assert_eq!(after_navigation(true, true, true, true), Loaded::Measure);
        // Its page went on to another of its pages while it loaded, or tried
        // to go somewhere it may not: the end of that navigation is not the
        // end of the page it is loading.
        assert_eq!(after_navigation(true, false, true, false), Loaded::Nothing);
        assert_eq!(after_navigation(false, false, true, false), Loaded::Nothing);
        // Its own page failed: it closes, if it was never shown.
        assert_eq!(after_navigation(true, false, false, false), Loaded::Close);
        assert_eq!(after_navigation(false, true, false, false), Loaded::Close);
        assert_eq!(after_navigation(true, false, false, true), Loaded::Nothing);
    }

    #[test]
    fn an_extension_window_only_gets_what_a_click_of_its_own_can_ask_for() {
        // Reading the clipboard back, or its own file dialog opening: both
        // are what let an Import/Export button in an extension's window
        // (a password or cookie manager, say) work at all - but only as the
        // reaction to the click that is asking.
        assert!(extension_window_permission("clipboard_read", true));
        assert!(extension_window_permission("file_access", true));
        // The same kinds, without a click behind them: never allowed - a
        // kind that is not user-initiated is not a reaction to one.
        assert!(!extension_window_permission("clipboard_read", false));
        assert!(!extension_window_permission("file_access", false));
        // Everything else stays denied, clicked or not: a window this
        // short-lived has no business asking a site visitor for a camera,
        // a microphone, their location, notifications, autoplay, fonts,
        // MIDI, window placement, or any kind the engine does not name.
        for kind in [
            "camera",
            "microphone",
            "geolocation",
            "notifications",
            "sensors",
            "automatic_downloads",
            "autoplay",
            "local_fonts",
            "midi",
            "window_management",
            "other",
        ] {
            assert!(!extension_window_permission(kind, true), "{kind}");
            assert!(!extension_window_permission(kind, false), "{kind}");
        }
    }

    #[test]
    fn the_options_request_is_its_own_signal_and_not_a_dialog_one() {
        assert!(!is_dialog_open_signal(
            OPTIONS_SIGNAL,
            "https://ext/popup.html",
            "https://ext/popup.html",
        ));
        assert!(OPTIONS_SCRIPT.contains(OPTIONS_SIGNAL));
        assert!(!OPTIONS_SCRIPT.contains(FILE_CLICK_SIGNAL));
        assert!(!OPTIONS_SCRIPT.contains(WEBAUTHN_SIGNAL));
    }

    #[test]
    fn a_dialog_open_signal_is_only_believed_from_the_page_now_shown() {
        for signal in [FILE_CLICK_SIGNAL, WEBAUTHN_SIGNAL] {
            assert!(is_dialog_open_signal(
                signal,
                "https://ext/popup.html",
                "https://ext/popup.html",
            ));
            // The right text, but from a page the window has since moved
            // on from - a link to another page of the same extension, say.
            assert!(!is_dialog_open_signal(
                signal,
                "https://ext/popup.html",
                "https://ext/settings.html",
            ));
        }
        // The wrong text: a page's own script could send anything else
        // over the same channel.
        assert!(!is_dialog_open_signal(
            "something else",
            "https://ext/popup.html",
            "https://ext/popup.html",
        ));
    }

    #[test]
    fn the_click_and_webauthn_scripts_each_send_exactly_the_text_looked_for() {
        assert!(FILE_CLICK_SCRIPT.contains(FILE_CLICK_SIGNAL));
        assert!(WEBAUTHN_SCRIPT.contains(WEBAUTHN_SIGNAL));
        // Neither script answers to the other's signal.
        assert!(!FILE_CLICK_SCRIPT.contains(WEBAUTHN_SIGNAL));
        assert!(!WEBAUTHN_SCRIPT.contains(FILE_CLICK_SIGNAL));
    }

    #[test]
    fn the_webauthn_hook_is_only_marked_done_once_it_could_actually_wrap() {
        // Unlike FILE_CLICK_SCRIPT (whose `window.ipc` check waits for a
        // real click), the wrap here must happen at install time - so a
        // page not yet ready for it must not be marked done, or a later,
        // ready re-eval (`measure_extension_popup` tries on every
        // measurement) would never try again.
        let readiness_check = WEBAUTHN_SCRIPT.find("!window.ipc").unwrap();
        let guard_set = WEBAUTHN_SCRIPT
            .find("__velocityWebAuthnHook = true")
            .unwrap();
        assert!(readiness_check < guard_set);
    }

    #[test]
    fn a_dialog_open_signal_stops_being_believed_once_it_has_run_long_enough() {
        // Nothing was signalled.
        assert!(!dialog_open_is_active(None));
        // Well within the time a real dialog could still be up.
        assert!(dialog_open_is_active(Some(Duration::from_secs(5))));
        // `FILE_CLICK_SIGNAL`/`WEBAUTHN_SIGNAL` are the page's own word,
        // not something the engine confirms (`is_dialog_open_signal` only
        // tells apart which page sent it, not whether it is true) - a
        // page that sent one without a real dialog or ceremony ever
        // opening, or that keeps repeating it, must not be able to shut
        // every other extension's window out forever.
        assert!(!dialog_open_is_active(Some(DIALOG_OPEN_MAX)));
        assert!(!dialog_open_is_active(Some(
            DIALOG_OPEN_MAX + Duration::from_secs(1)
        )));
    }

    #[test]
    fn subpixel_changes_when_shown_do_not_drift_tracked_size() {
        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        let first = sizing.ask(now);
        assert!(matches!(
            sizing.answered(first, "[300, 200]", WINDOW, now),
            Measured::MeasureAgain(_)
        ));
        let second = sizing.ask(now);
        assert!(matches!(
            sizing.answered(second, "[300, 200]", WINDOW, now),
            Measured::Reveal(_)
        ));
        sizing.revealed(now);

        // Two consecutive 0.6 px nudges must accumulate against the actual
        // rendered size (200.0), not silently drift without resizing.
        let third = sizing.ask(now);
        assert_eq!(
            sizing.answered(third, "[300, 200.6]", WINDOW, now),
            Measured::Nothing
        );
        assert_eq!(sizing.size, (300.0, 200.0));

        let fourth = sizing.ask(now);
        assert!(matches!(
            sizing.answered(fourth, "[300, 201.2]", WINDOW, now),
            Measured::Resize(bounds) if (bounds.height - 201.0).abs() < 0.01
        ));
        assert_eq!(sizing.size, (300.0, 201.2));
    }

    #[test]
    fn site_request_and_stale_generation_answers_are_guarded() {
        assert_eq!(
            site_request("https://example.com/help", true),
            SiteRequest::Tab
        );
        assert_eq!(
            site_request("https://example.com/help", false),
            SiteRequest::Refused
        );
        for non_web in [
            "javascript:alert(1)",
            "data:text/html,x",
            "velocity://settings",
            "https://velocity-internal.localhost/pages/settings.html",
            "file:///C:/a.html",
            "",
        ] {
            assert_eq!(
                site_request(non_web, true),
                SiteRequest::Nothing,
                "{non_web}"
            );
            assert_eq!(
                site_request(non_web, false),
                SiteRequest::Nothing,
                "{non_web}"
            );
        }
        assert!(dialog_open_is_active(Some(
            DIALOG_OPEN_MAX - Duration::from_nanos(1)
        )));

        let now = Instant::now();
        let (mut sizing, _) = Sizing::new(WINDOW, BUTTON, now);
        let stale = sizing.ask(now);
        let _latest = sizing.ask(now);
        assert_eq!(
            sizing.answered(stale, "[500, 400]", WINDOW, now),
            Measured::Nothing
        );
    }

    #[test]
    fn parse_size_accepts_positive_finite_pairs_and_rejects_malformed_inputs() {
        assert_eq!(parse_size("[120.5, 240]"), Some((120.5, 240.0)));
        assert_eq!(parse_size("[300, 200, 999]"), Some((300.0, 200.0)));
        for bad in [
            "",
            "[]",
            "[300]",
            "[0, 200]",
            "[300, -10]",
            "[\"300\", 200]",
            "{\"w\":300,\"h\":200}",
            "null",
            "{\"needsFrame\":true}",
        ] {
            assert_eq!(parse_size(bad), None, "{bad}");
        }
    }
}
