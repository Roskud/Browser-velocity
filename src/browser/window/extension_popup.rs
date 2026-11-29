//! An extension's window: the page an extension's toolbar button opens,
//! shown under that button (see `crate::extensions::toolbar`).
//!
//! The engine offers no such window of its own, so it is a WebView of the
//! browser's, made in the engine of the active tab - every engine keeps its
//! own copy of an extension, with its own settings, and the window is the
//! one of the copy that works on that tab. It stays hidden until its page
//! has loaded and been measured, then it is placed under the button the way
//! the browser's own popups are, as large as its page asks, up to the
//! 800 x 600 Chromium allows an extension's window.
//!
//! It closes when anything else gets the focus (the page, the toolbar,
//! another application), on Escape, when its page closes itself, when the
//! window changes size or another tab is shown, when another popup opens -
//! and when the extension may not run any more.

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
        events::ViewEvent,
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
/// How long the engine gets to show the page before the window is given up.
const LOAD_LIMIT: Duration = Duration::from_secs(10);
/// A loss of focus right after the window was shown is the focus being
/// handed to it, not taken away.
const SETTLE: Duration = Duration::from_millis(150);
/// A page that does not say its size this long after it loaded is shown at
/// the size most extensions' windows have.
const MEASURE_LIMIT: Duration = Duration::from_millis(1500);
const FALLBACK_SIZE: (f64, f64) = (360.0, 480.0);

/// Measures the page: the width it takes when nothing holds it in (the way
/// Chromium sizes an extension's window to its page), and the height it has
/// at the width it is shown with. The height is that of the page's root
/// element, of what overflows its body, or of the lowest of its first few
/// hundred absolutely placed elements - never the root's scrollHeight: in
/// Chromium that is at least the height of the view, and the view is still
/// at its largest when it is first measured, so every window came out 600 px
/// tall.
pub const MEASURE_SCRIPT: &str = r#"(() => {
  const d = document.documentElement, b = document.body;
  if (!d || !b) return [0, 0];
  const style = d.style;
  const width = style.getPropertyValue('width');
  const priority = style.getPropertyPriority('width');
  style.setProperty('width', 'max-content', 'important');
  const w = Math.ceil(Math.max(d.getBoundingClientRect().width, b.scrollWidth));
  if (width) style.setProperty('width', width, priority); else style.removeProperty('width');
  const s = getComputedStyle(b);
  const margins = (parseFloat(s.marginTop) || 0) + (parseFloat(s.marginBottom) || 0);
  let low = 0;
  const all = b.getElementsByTagName('*');
  for (let i = 0, n = Math.min(all.length, 400); i < n; i++) {
    if (getComputedStyle(all[i]).position === 'absolute') low = Math.max(low, all[i].getBoundingClientRect().bottom + scrollY);
  }
  const h = Math.ceil(Math.max(d.getBoundingClientRect().height, b.scrollHeight + margins, low));
  return [w, h];
})()"#;

/// An extension's window that is open (or opening) in a browser window.
pub(crate) struct ExtensionPopup {
    view: ExtensionPopupView,
    /// The extension's identifier.
    extension: String,
    /// The tab that was active when it opened: links open next to it.
    tab: Option<TabId>,
    /// The engine it was made in.
    context: String,
    /// The button it hangs from, in window coordinates.
    anchor: Rect,
    /// Placed and revealed.
    shown: Option<Instant>,
    /// Has had the focus since it was shown.
    focused: bool,
    /// The size it was last given.
    size: (f64, f64),
    /// Its width has been set from a measurement of its page.
    sized: bool,
    /// Numbers the measurements, so that a late answer of an earlier one is
    /// not taken for the latest.
    generation: u64,
    /// Its page loaded and was asked for its size, when it was not shown yet.
    measuring_since: Option<Instant>,
    opened: Instant,
    next_measure: Option<Instant>,
}

/// Why an extension's window is not opened.
fn unavailable() -> CmdError {
    CmdError::new(
        "extension_page_unavailable",
        "this extension has no window, or does not run",
    )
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
        let url = core.extension_popup_url(id).ok_or_else(unavailable)?;
        let tab = self.strip.active_id();
        let context = self.context_of(tab);
        // One popup at a time: the browser's own goes, without handing the
        // focus back to the page - the extension's window takes it.
        self.hide_overlay(core, "an extension's window opens");
        self.close_extension_popup("another extension's window opens", false);
        core.ensure_context(&context).map_err(CmdError::internal)?;

        let size = logical_size(&self.window);
        let room = popup_room(size.1, anchor, PopupAlign::End);
        let largest = (
            MAX_WIDTH.min(size.0 - 12.0).max(MIN_SIZE),
            MAX_HEIGHT.min(room).max(MIN_SIZE),
        );
        let bounds = popup_rect(size, anchor, largest, PopupAlign::End);
        let view_id = core.allocate_view_id();
        let sink = core.sink(self.window.id(), view_id);
        let spec = ExtensionPopupSpec {
            id: view_id,
            url: url.clone(),
            bounds,
            appearance: core.appearance(),
            devtools: core.settings.devtools_enabled,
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
        tracing::debug!(extension = id, %context, "an extension's window opens");
        let now = Instant::now();
        self.extension_popup = Some(ExtensionPopup {
            view,
            extension: id.to_string(),
            tab,
            context,
            anchor,
            shown: None,
            focused: false,
            size: largest,
            sized: false,
            generation: 0,
            measuring_since: None,
            opened: now,
            next_measure: None,
        });
        Ok(())
    }

    /// Closes the extension's window, if one is open. `refocus`: the page
    /// gets the focus back (the window was closed with Escape, or closed
    /// itself); not when something else was clicked, which has it now.
    pub fn close_extension_popup(&mut self, why: &'static str, refocus: bool) {
        let Some(open) = self.extension_popup.take() else {
            return;
        };
        tracing::debug!(extension = %open.extension, why, "an extension's window closes");
        open.view.set_visible(false);
        if !refocus {
            self.extension_popup_closed = Some((open.extension.clone(), Instant::now()));
        }
        drop(open);
        if refocus {
            if let Some(view) = self.active_view() {
                view.focus();
            }
        }
    }

    /// The identifier of the extension whose window is open.
    pub fn extension_popup_of(&self) -> Option<&str> {
        self.extension_popup
            .as_ref()
            .map(|open| open.extension.as_str())
    }

    /// Is the extension's window placed and visible?
    pub fn extension_popup_shown(&self) -> bool {
        self.extension_popup
            .as_ref()
            .is_some_and(|open| open.shown.is_some())
    }

    /// Has the extension's window had the focus since it was shown?
    pub fn extension_popup_focused(&self) -> bool {
        self.extension_popup
            .as_ref()
            .is_some_and(|open| open.shown.is_some() && open.focused)
    }

    /// The view of the open extension's window.
    pub fn extension_popup_view(&self) -> Option<&ExtensionPopupView> {
        self.extension_popup.as_ref().map(|open| &open.view)
    }

    /// The rectangle the extension's window was last given, and the button
    /// it hangs from.
    pub fn extension_popup_placement(&self) -> Option<(Rect, Rect)> {
        let open = self.extension_popup.as_ref()?;
        let size = logical_size(&self.window);
        Some((
            popup_rect(size, open.anchor, open.size, PopupAlign::End),
            open.anchor,
        ))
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
    /// any more (turned off, removed, held back) closes.
    pub fn check_extension_popup(&mut self, core: &Core) {
        let gone = self
            .extension_popup
            .as_ref()
            .is_some_and(|open| core.extension_popup_url(&open.extension).is_none());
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
            ViewEvent::NavResult { url, success, .. } => {
                if success
                    && crate::extensions::id::extension_of_url(&url)
                        == Some(open.extension.as_str())
                {
                    open.next_measure = None;
                    self.measure_extension_popup(core);
                } else if open.shown.is_none() {
                    tracing::warn!(extension = %open.extension, "an extension's window did not load");
                    self.close_extension_popup("its page did not load", true);
                }
            }
            ViewEvent::LoadFinished { url } => {
                if crate::extensions::id::extension_of_url(&url) == Some(open.extension.as_str()) {
                    self.measure_extension_popup(core);
                }
            }
            ViewEvent::Focused { .. } => open.focused = true,
            ViewEvent::FocusLost => {
                let settled = open.shown.is_some_and(|shown| shown.elapsed() >= SETTLE);
                if settled && open.focused {
                    self.close_extension_popup("something else got the focus", false);
                }
            }
            ViewEvent::CloseRequested => self.close_extension_popup("its page closed it", true),
            ViewEvent::ProcessFailed { kind } => {
                tracing::warn!(%kind, "the engine process of an extension's window failed");
                self.close_extension_popup("its engine process failed", true);
            }
            ViewEvent::Command(Command::Escape) => self.close_extension_popup("Escape", true),
            ViewEvent::Command(command) => {
                // The browser's shortcuts work in it, as anywhere.
                self.close_extension_popup("a shortcut was used", true);
                self.run_command(core, command);
            }
            // A link to a site: a tab, next to the one it was opened over.
            ViewEvent::NewWindow { url, user_gesture } => {
                let (tab, context) = (open.tab, open.context.clone());
                if !user_gesture || !crate::navigation::is_web_url(&url) {
                    return;
                }
                let tab = tab.filter(|tab| self.strip.get(*tab).is_some());
                if tab.is_some_and(|tab| !self.popup_allowance(tab)) {
                    return;
                }
                self.close_extension_popup("it opened a tab", false);
                let at = tab.map(InsertAt::AfterOpener).unwrap_or(InsertAt::End);
                self.open_tab(core, &url, at, true, tab, &context);
            }
            _ => {}
        }
    }

    /// Asks the page of the extension's window for its size.
    fn measure_extension_popup(&mut self, core: &Core) {
        let Some(open) = self.extension_popup.as_mut() else {
            return;
        };
        open.generation += 1;
        if open.shown.is_none() {
            open.measuring_since.get_or_insert_with(Instant::now);
        }
        let generation = open.generation;
        let window = self.window.id();
        let events = core.events.clone();
        open.view.eval_with_result(MEASURE_SCRIPT, move |answer| {
            let _ = events.send_event(UserEvent::Task(Box::new(move |app| {
                if let Some(win) = app.windows.get_mut(&window) {
                    win.extension_popup_measured(&app.core, generation, &answer);
                }
            })));
        });
    }

    /// The page of the extension's window said how large it is: the window
    /// takes that size (within limits), under its button, and is shown.
    pub(crate) fn extension_popup_measured(&mut self, core: &Core, generation: u64, answer: &str) {
        let window = logical_size(&self.window);
        let Some(open) = self.extension_popup.as_mut() else {
            return;
        };
        if open.generation != generation {
            return;
        }
        let Some((width, height)) = parse_size(answer) else {
            return;
        };
        let room = popup_room(window.1, open.anchor, PopupAlign::End);
        let size = (
            width.clamp(MIN_SIZE, MAX_WIDTH.min(window.0 - 12.0).max(MIN_SIZE)),
            height.clamp(MIN_SIZE, MAX_HEIGHT.min(room).max(MIN_SIZE)),
        );
        let changed = (size.0 - open.size.0).abs() > 1.0 || (size.1 - open.size.1).abs() > 1.0;
        open.size = size;
        let rect = popup_rect(window, open.anchor, size, PopupAlign::End);
        if open.shown.is_some() {
            if changed {
                open.view.set_bounds(rect);
            }
            open.next_measure = Some(Instant::now() + REMEASURE);
            return;
        }
        open.view.set_bounds(rect);
        if !open.sized {
            // The height was read at the largest width: it is read again at
            // the width the window has now, before it is shown.
            open.sized = true;
            self.measure_extension_popup(core);
            return;
        }
        self.reveal_extension_popup();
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
        open.shown = Some(Instant::now());
        open.next_measure = Some(Instant::now() + REMEASURE);
        self.focus_later.set(false);
        tracing::debug!(
            width = open.size.0,
            height = open.size.1,
            "an extension's window is shown"
        );
    }

    /// Measures an open extension's window again when it is time, and gives
    /// up on one whose page never came.
    pub fn extension_popup_tick(&mut self, core: &Core, now: Instant) {
        let Some(open) = self.extension_popup.as_ref() else {
            return;
        };
        if open.shown.is_none() && now.duration_since(open.opened) >= LOAD_LIMIT {
            tracing::warn!(extension = %open.extension, "an extension's window took too long to load");
            self.close_extension_popup("its page took too long", true);
            return;
        }
        if open.shown.is_none()
            && open
                .measuring_since
                .is_some_and(|since| now.duration_since(since) >= MEASURE_LIMIT)
        {
            tracing::warn!(extension = %open.extension, "the page of an extension's window did not say its size");
            let window = logical_size(&self.window);
            if let Some(open) = self.extension_popup.as_mut() {
                let room = popup_room(window.1, open.anchor, PopupAlign::End);
                open.size = (
                    FALLBACK_SIZE.0.min(window.0 - 12.0).max(MIN_SIZE),
                    FALLBACK_SIZE.1.min(room).max(MIN_SIZE),
                );
                open.view
                    .set_bounds(popup_rect(window, open.anchor, open.size, PopupAlign::End));
            }
            self.reveal_extension_popup();
            return;
        }
        if open.next_measure.is_some_and(|due| now >= due) {
            if let Some(open) = self.extension_popup.as_mut() {
                open.next_measure = None;
            }
            self.measure_extension_popup(core);
        }
    }

    /// When the extension's window next wants attention.
    pub fn extension_popup_due(&self) -> Option<Instant> {
        let open = self.extension_popup.as_ref()?;
        let limit = (open.shown.is_none()).then_some(open.opened + LOAD_LIMIT);
        let measured = open
            .measuring_since
            .filter(|_| open.shown.is_none())
            .map(|since| since + MEASURE_LIMIT);
        [open.next_measure, limit, measured]
            .into_iter()
            .flatten()
            .min()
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

    #[test]
    fn the_size_a_page_answers_is_read() {
        assert_eq!(parse_size("[320, 480]"), Some((320.0, 480.0)));
        assert_eq!(parse_size("[0, 0]"), None);
        assert_eq!(parse_size("null"), None);
        assert_eq!(parse_size("\"[1,2]\""), None);
        assert_eq!(parse_size("[1e400, 3]"), None);
    }
}
