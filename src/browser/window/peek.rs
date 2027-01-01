//! Link Peek and the bar of Smart Selection, in a browser window.
//!
//! A link held under the pointer with the chosen key opens in a preview over
//! its tab: a page view of its own, in the tab's network context (the same
//! proxy, rules and blocking as the tab), with a header above it - a popup
//! of the popup document, of kind [`PEEK_POPUP`]: the address and title of
//! the page, "Open in tab" and "Close". The tab itself is not touched.
//!
//! The preview goes as popups go: with Escape (in the preview, in the page
//! or in the header), a click into the page behind it, another tab, another
//! popup. Its view is then dropped - the engine closes the page with it, and
//! the page's listeners and processes go along. "Open in tab" gives the
//! same view, as it is, to a new tab next to the one it was opened from: the
//! page is not loaded again.
//!
//! Text selected in a page gets a bar of actions next to it: a popup of kind
//! [`SELECTION_POPUP`], which does not take the keyboard, and goes when the
//! selection goes, the page scrolls or Escape is pressed.

use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::BrowserWindow;
use crate::{
    app::shell::Core,
    browser::{
        layout::{PopupAlign, Rect},
        page_tools::{self, PageTool, PEEK_POPUP, SELECTION_POPUP},
        Command,
    },
    navigation,
    tabs::{InsertAt, Tab, TabId},
    webview::{
        events::{ViewEvent, ViewId},
        host::{create_content_view, ContentSpec, ContentView},
    },
};

/// The preview open over a tab.
pub struct Peek {
    view: ContentView,
    /// The tab it was opened from.
    opener: TabId,
    context: String,
    /// The page's address as the browser shows it, and its title.
    url: String,
    title: String,
    loading: bool,
    /// The site's icon, as the browser keeps it (`data:`), if known.
    favicon: Option<std::sync::Arc<str>>,
    /// The header and the page, where they were last placed.
    header: Rect,
    /// Made larger from its header.
    expanded: bool,
}

impl Peek {
    /// Gives the keyboard to the preview's page.
    pub(super) fn focus(&self) {
        self.view.focus();
    }
}

/// A second preview this soon after one opened is not opened: the key held
/// over the link would otherwise open it again and again.
const PEEK_AGAIN: Duration = Duration::from_millis(400);
/// A click into the page this soon after its selection bar opened is the
/// click that made the selection (the engine may say it later).
const SELECTION_CLICK: Duration = Duration::from_millis(500);

/// Is the key of Link Peek held right now? Asked of the system, not of the
/// page: a page cannot open a preview by saying the key is held.
fn key_held(key: crate::settings::PeekKey) -> bool {
    #[cfg(windows)]
    {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_MENU, VK_SHIFT};
        let code = match key {
            crate::settings::PeekKey::Shift => VK_SHIFT,
            crate::settings::PeekKey::Alt => VK_MENU,
        };
        // SAFETY: reads the state of one key; no memory is involved.
        let state = unsafe { GetAsyncKeyState(i32::from(code.0)) };
        (state as u16 & 0x8000) != 0
    }
    #[cfg(not(windows))]
    {
        let _ = key;
        true
    }
}

impl BrowserWindow {
    /// The view id of the preview, to tell its events apart.
    pub(in crate::browser) fn peek_view_id(&self) -> Option<ViewId> {
        self.peek.as_ref().map(|peek| peek.view.id)
    }

    /// The network context of the preview's page.
    pub(super) fn peek_context(&self) -> Option<String> {
        self.peek.as_ref().map(|peek| peek.context.clone())
    }

    /// Is a preview open?
    pub fn peek_open(&self) -> bool {
        self.peek.is_some()
    }

    /// The preview's address, title and whether its page is loading.
    pub fn peek_state(&self) -> Option<(String, String, bool)> {
        self.peek
            .as_ref()
            .map(|peek| (peek.url.clone(), peek.title.clone(), peek.loading))
    }

    /// The address shown in the preview, if one is open.
    pub fn peek_url(&self) -> Option<&str> {
        self.peek.as_ref().map(|peek| peek.url.as_str())
    }

    /// A report of the page tools script of tab `tab`.
    pub fn on_page_tool(&mut self, core: &mut Core, tab: TabId, tool: PageTool) {
        // Only the tab in front has a pointer and a selection over it.
        if self.strip.active_id() != Some(tab) {
            return;
        }
        match tool {
            PageTool::Peek { url } => {
                if !core.settings.link_peek || !key_held(core.settings.link_peek_key) {
                    return;
                }
                if self.peek.as_ref().is_some_and(|peek| peek.url == url)
                    || self.peek_opened.is_some_and(|at| at.elapsed() < PEEK_AGAIN)
                {
                    return;
                }
                self.open_peek(core, tab, &url);
            }
            PageTool::Select { text, rect } => {
                if !core.settings.smart_selection {
                    return;
                }
                let zoom = self.strip.get(tab).map_or(1.0, |tab| tab.zoom);
                let anchor = page_tools::selection_anchor(self.layout_now().content(), zoom, rect);
                let engine = core.search_engine();
                let data = json!({
                    "text": text,
                    "link": crate::browser::selection::link(&text),
                    "money": crate::browser::selection::money(&text),
                    "math": crate::browser::selection::evaluate(&text),
                    "units": crate::browser::selection::convert(&text),
                    "engine": engine.name_in(&core.language),
                    // The language a translation is made into.
                    "language": crate::app::shell::state::translate_target(&core.settings, &core.language),
                    // The currency a sum is converted into.
                    "currency": if core.settings.newtab_currency.is_empty() {
                        crate::widgets::currency_for_language(&core.language)
                    } else {
                        core.settings.newtab_currency.as_str()
                    },
                });
                self.selection_opened = Some(Instant::now());
                self.open_overlay(
                    core,
                    SELECTION_POPUP,
                    anchor,
                    PopupAlign::Center,
                    data,
                    None,
                );
            }
            PageTool::Unselect => {
                if self.overlay_kind() == Some(SELECTION_POPUP) {
                    self.close_overlay(core, "the selection went");
                }
            }
        }
    }

    /// Was the selection bar opened just now (by the click that is being
    /// reported)?
    pub(in crate::browser) fn selection_just_opened(&self) -> bool {
        self.overlay_kind() == Some(SELECTION_POPUP)
            && self
                .selection_opened
                .is_some_and(|at| at.elapsed() < SELECTION_CLICK)
    }

    /// Opens `url` in a preview over tab `opener`.
    pub fn open_peek(&mut self, core: &mut Core, opener: TabId, url: &str) {
        if !navigation::is_web_url(url) {
            return;
        }
        let Some(context) = self.strip.get(opener).map(|tab| tab.context.clone()) else {
            return;
        };
        self.close_peek(core, "another preview opens");
        if let Err(err) = core.ensure_context(&context) {
            tracing::warn!(%err, "no network context for a preview");
            return;
        }
        let (header, page) = page_tools::peek_bounds(self.layout_now().content());
        let view_id = core.allocate_view_id();
        let sink = core.sink(self.window.id(), view_id);
        let spec = ContentSpec {
            id: view_id,
            url: Some(core.to_platform_url(url, self.private)),
            bounds: page,
            visible: true,
            private: self.private,
            flavor: core.flavor,
            settings: core.content_settings(),
        };
        let created = {
            let parent = self.parent();
            let Some(net) = core.contexts.get_mut(&context) else {
                return;
            };
            create_content_view(&parent, net, spec, sink)
        };
        let view = match created {
            Ok(view) => view,
            Err(err) => {
                tracing::warn!(%err, "the preview could not be made");
                return;
            }
        };
        let display = core.to_display_url(url);
        self.peek = Some(Peek {
            view,
            opener,
            context,
            title: navigation::fallback_title(&display),
            favicon: core.favicon_for_url(&display).cloned(),
            url: display,
            loading: true,
            header,
            expanded: false,
        });
        self.peek_opened = Some(Instant::now());
        tracing::debug!("a link preview opened");
        let data = self.peek_data();
        self.open_overlay(core, PEEK_POPUP, header, PopupAlign::Cover, data, None);
        if let Some(peek) = &self.peek {
            peek.view.raise();
        }
    }

    /// What the preview's header shows.
    fn peek_data(&self) -> Value {
        match &self.peek {
            Some(peek) => json!({
                "url": peek.url,
                "title": peek.title,
                "loading": peek.loading,
                "favicon": peek.favicon,
                "expanded": peek.expanded,
                "width": peek.header.width,
            }),
            None => Value::Null,
        }
    }

    /// The preview's header is told what changed.
    fn peek_changed(&self) {
        if self.overlay_kind() == Some(PEEK_POPUP) {
            self.overlay_event("peek.state", &self.peek_data());
        }
    }

    /// Closes the preview: its page goes with its view.
    pub fn close_peek(&mut self, core: &mut Core, why: &'static str) {
        if let Some(peek) = self.peek.take() {
            peek.view.set_visible(false);
            tracing::debug!(why, "the link preview closed");
        }
        if self.overlay_kind() == Some(PEEK_POPUP) {
            self.close_overlay(core, why);
        }
    }

    /// The header popup closed (for whatever reason): the preview goes too.
    pub(super) fn peek_header_closed(&mut self) {
        if let Some(peek) = self.peek.take() {
            peek.view.set_visible(false);
            tracing::debug!("the link preview closed with its header");
        }
    }

    /// "Open in tab": the preview's page, as it is, becomes a tab next to
    /// the one it was opened from.
    pub fn peek_to_tab(&mut self, core: &mut Core) -> Option<TabId> {
        let peek = self.peek.take()?;
        if self.overlay_kind() == Some(PEEK_POPUP) {
            self.close_overlay(core, "the preview became a tab");
        }
        let id = self.strip.allocate_id();
        let url = peek.url;
        let mut tab = Tab::new(id, url.as_str());
        tab.title = peek.title;
        tab.context = peek.context;
        tab.last_active_ms = crate::storage::now_ms();
        let at = if self.strip.get(peek.opener).is_some() {
            tab.opener = Some(peek.opener);
            InsertAt::AfterOpener(peek.opener)
        } else {
            InsertAt::AfterActive
        };
        tab.favicon = core.favicon_for_url(&url).cloned().or(peek.favicon);
        self.strip.insert(tab, at, false);
        core.metrics.count_tab_created();
        let loading = peek.loading;
        self.install_view(id, peek.view, 1.0, false, &url);
        if let Some(tab) = self.strip.get_mut(id) {
            tab.loading = loading;
        }
        if !loading {
            self.nav.entry(id).or_default().pending_url = None;
        }
        self.activate_tab(core, id);
        self.tab_changed();
        self.session_dirty = true;
        Some(id)
    }

    /// Makes the preview larger, or back to its size.
    pub fn toggle_peek_size(&mut self) {
        if let Some(peek) = self.peek.as_mut() {
            peek.expanded = !peek.expanded;
            self.place_peek();
        }
    }

    /// The window was laid out again: the preview follows its tab's area.
    pub(super) fn place_peek(&mut self) {
        let content = self.layout_now().content();
        let Some(peek) = self.peek.as_mut() else {
            return;
        };
        let (header, page) = page_tools::peek_bounds_sized(content, peek.expanded);
        // Laid out again for many reasons (the toolbar's height reported
        // anew): the preview moves only when its place changes.
        if peek.header == header {
            return;
        }
        peek.header = header;
        peek.view.set_bounds(page);
        self.move_overlay_anchor(PEEK_POPUP, header);
        self.peek_changed();
    }

    /// A key of the browser pressed in the preview: true when it was the
    /// preview's (it reloads, goes back or forward, stops, closes), false
    /// for the window to run.
    pub(in crate::browser) fn peek_command(&mut self, core: &mut Core, command: Command) -> bool {
        let Some(peek) = self.peek.as_ref() else {
            return false;
        };
        match command {
            Command::Reload => peek.view.reload(false),
            Command::HardReload => peek.view.reload(true),
            Command::Back => peek.view.go_back(),
            Command::Forward => peek.view.go_forward(),
            Command::Stop => peek.view.stop(),
            Command::CloseTab | Command::Escape => self.close_peek(core, "closed by a key in it"),
            _ => return false,
        }
        true
    }

    fn apply_peek_url(&mut self, core: &Core, url: &str, started_load: bool) {
        let Some(peek) = self.peek.as_mut() else {
            return;
        };
        let display = core.to_display_url(url);
        let (changed, host_changed) =
            peek_url_transition(&peek.url, peek.loading, &display, started_load);
        if host_changed {
            peek.favicon = core.favicon_for_url(&display).cloned();
        }
        if display != peek.url {
            peek.url = display;
        }
        if started_load {
            peek.loading = true;
        }
        if changed {
            self.peek_changed();
        }
    }

    /// What the preview's page reports.
    pub(in crate::browser) fn on_peek_event(&mut self, core: &mut Core, event: ViewEvent) {
        let Some(peek) = self.peek.as_mut() else {
            return;
        };
        match event {
            ViewEvent::TitleChanged(title) => {
                if !title.is_empty() && peek.title != title {
                    peek.title = title;
                    self.peek_changed();
                }
            }
            ViewEvent::UrlChanged { url } => self.apply_peek_url(core, &url, false),
            ViewEvent::LoadStarted { url } => self.apply_peek_url(core, &url, true),
            // The page's own icon, fetched as a tab's is (not kept: the
            // preview is only a look).
            ViewEvent::Favicon {
                request,
                data_url: data,
            } if request.applies_to(&peek.url) => {
                if should_update_peek_favicon(peek.favicon.as_deref(), &data) {
                    peek.favicon = Some(data.into());
                    self.peek_changed();
                }
            }
            ViewEvent::LoadFinished { url } => {
                let display = core.to_display_url(&url);
                let changed = display != peek.url || peek.loading;
                if display != peek.url {
                    peek.url = display;
                }
                peek.loading = false;
                if changed {
                    self.peek_changed();
                }
            }
            // A link of the preview that opens a window: a tab, as a page's
            // popup would be, next to the tab the preview is over.
            ViewEvent::NewWindow {
                url, user_gesture, ..
            } => {
                let opener = peek.opener;
                if user_gesture && navigation::is_web_url(&url) {
                    let display = core.to_display_url(&url);
                    self.open_url(core, &display, super::Disposition::Background, Some(opener));
                }
            }
            // Questions of the preview's page are answered "no": a preview
            // is to look, not to give a site rights.
            ViewEvent::Dialog { request, .. } => peek.view.answer_dialog(request, false, None),
            ViewEvent::Permission { request, .. } => {
                peek.view.resolve_permission(request, Some(false))
            }
            ViewEvent::LoginRequired { request, .. } => peek.view.answer_login(request, None),
            ViewEvent::ContextMenu { request, .. } => {
                peek.view.select_context_menu_item(request, None)
            }
            ViewEvent::ProcessFailed { .. } | ViewEvent::CloseRequested => {
                self.close_peek(core, "the preview's page ended");
            }
            _ => {}
        }
    }
}

/// Returns `(changed, host_changed)` for a preview URL or load-start event.
/// Same-document URL changes (`started_load == false`) keep the current
/// loading state and avoid redundant `peek.state` updates when unchanged.
fn should_update_peek_favicon(current: Option<&str>, next: &str) -> bool {
    current != Some(next)
}

fn peek_url_transition(
    current_url: &str,
    current_loading: bool,
    next_url: &str,
    started_load: bool,
) -> (bool, bool) {
    let url_changed = next_url != current_url;
    let loading_changed = started_load && !current_loading;
    let host_changed =
        url_changed && navigation::host_of(next_url) != navigation::host_of(current_url);
    (url_changed || loading_changed, host_changed)
}

#[cfg(test)]
mod tests {
    use super::peek_url_transition;

    #[test]
    fn url_changed_without_load_start_does_not_force_update_when_identical() {
        assert_eq!(
            peek_url_transition(
                "https://a.example/one",
                false,
                "https://a.example/one",
                false
            ),
            (false, false)
        );
    }

    #[test]
    fn same_host_spa_url_change_updates_url_without_clearing_favicon() {
        assert_eq!(
            peek_url_transition(
                "https://a.example/one",
                false,
                "https://a.example/two",
                false
            ),
            (true, false)
        );
    }

    #[test]
    fn cross_host_navigation_marks_host_changed() {
        assert_eq!(
            peek_url_transition(
                "https://a.example/one",
                false,
                "https://b.example/one",
                true
            ),
            (true, true)
        );
    }

    #[test]
    fn load_started_on_same_url_only_notifies_when_not_already_loading() {
        assert_eq!(
            peek_url_transition(
                "https://a.example/one",
                false,
                "https://a.example/one",
                true
            ),
            (true, false)
        );
        assert_eq!(
            peek_url_transition("https://a.example/one", true, "https://a.example/one", true),
            (false, false)
        );
    }

    #[test]
    fn identical_favicon_does_not_trigger_peek_state_update() {
        assert!(super::should_update_peek_favicon(None, "data:a"));
        assert!(!super::should_update_peek_favicon(Some("data:a"), "data:a"));
        assert!(super::should_update_peek_favicon(Some("data:a"), "data:b"));
    }
}
