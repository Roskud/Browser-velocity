//! The web engine behind the browser, as the rest of the browser sees it.
//!
//! Velocity shows pages with one engine per program: WebView2 (the Windows
//! browser), WebKitGTK (the Linux development shell) and, being built,
//! Servo (`docs/SERVO.md`, the program of `engines/velocity-servo`).
//! [`Engine`] says which one runs and what it can do; the traits below are
//! what each engine's views offer the browser (`super::host` holds the
//! traits an engine implements to make them). An engine that cannot do something says so - in
//! [`Capabilities`] or through the method's own answer (`false`, `None`, an
//! error) - and never pretends.
//!
//! Each engine's views implement [`EngineView`] (every view: the browser's
//! UI, extension windows, tabs) and [`PageView`] (tabs). The events a view
//! reports are [`super::events::ViewEvent`], the same for every engine.

/// A web engine Velocity can be built with.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Engine {
    /// Microsoft Edge WebView2 (Chromium): the Windows browser.
    WebView2,
    /// WebKitGTK through wry: the Linux development shell only.
    WebKitGtk,
    /// Servo: the engine being brought in, built with `servo-engine`.
    Servo,
}

/// What an engine can do, where the browser has to know before asking.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Capabilities {
    /// Suspends a background page and gives it back as it was; without it
    /// a background tab is only ever unloaded (see `tabs::lifecycle`).
    pub suspend: bool,
    /// Runs Chrome extensions itself (WebView2 does); otherwise the
    /// browser's own extension runtime is all there is.
    pub chrome_extensions: bool,
    /// Gives a page's view to another window as it is; otherwise a tab
    /// moved to another window has its page loaded again there.
    pub move_views: bool,
    /// Runs pages in processes of its own; otherwise (Servo) the engine
    /// lives in the browser's process, and what it costs is read there.
    pub own_processes: bool,
    /// A link to another program (`tg:`, `mailto:`...) is left to the
    /// engine's own flow: WebView2 reports the launch to the browser, the
    /// development shell opens none. Otherwise the browser takes it from the
    /// navigation itself and asks the user in the same bar.
    pub external_links_by_engine: bool,
    /// Applies the system's proxy settings and PAC scripts itself;
    /// otherwise the browser puts it behind its gateway for them
    /// (`proxy::system`).
    pub system_proxy: bool,
}

impl Engine {
    /// The engine of this program: the one its views are made with.
    pub fn current() -> Engine {
        #[cfg(shell)]
        {
            super::host::backend().engine()
        }
        #[cfg(not(shell))]
        {
            Engine::built_in()
        }
    }

    /// The engine a program has unless another is installed
    /// (`host::set_backend`): wry's.
    pub const fn built_in() -> Engine {
        if cfg!(windows) {
            Engine::WebView2
        } else {
            Engine::WebKitGtk
        }
    }

    /// Its name, as the browser shows it (about page, diagnostics, reports).
    pub const fn description(self) -> &'static str {
        match self {
            Engine::WebView2 => "Microsoft Edge WebView2 (Chromium)",
            Engine::WebKitGtk => "WebKitGTK (development shell)",
            Engine::Servo => "Servo",
        }
    }

    pub const fn capabilities(self) -> Capabilities {
        match self {
            Engine::WebView2 => Capabilities {
                suspend: true,
                chrome_extensions: true,
                move_views: true,
                own_processes: true,
                external_links_by_engine: true,
                system_proxy: true,
            },
            Engine::WebKitGtk => Capabilities {
                suspend: false,
                chrome_extensions: false,
                move_views: true,
                own_processes: true,
                external_links_by_engine: true,
                system_proxy: true,
            },
            // Servo has no page freezing and no extensions of its own, and
            // a view of Servo's draws into the window it was made for.
            Engine::Servo => Capabilities {
                suspend: false,
                chrome_extensions: false,
                move_views: false,
                own_processes: false,
                external_links_by_engine: false,
                system_proxy: false,
            },
        }
    }
}

#[cfg(shell)]
pub use views::{EngineView, PageView};

#[cfg(shell)]
mod views {
    use std::path::PathBuf;

    use crate::browser::layout::Rect;

    /// What every view of an engine offers: the browser's UI, an
    /// extension's window, a tab.
    pub trait EngineView {
        /// Runs `script` in the view's document; its result is not wanted.
        fn eval(&self, script: &str);
        /// Runs `script` and hands its result, as JSON, to `done`.
        fn eval_with_result(&self, script: &str, done: impl Fn(String) + Send + 'static);
        /// Where the view sits in its window, in the window's logical pixels.
        fn set_bounds(&self, bounds: Rect);
        fn set_visible(&self, visible: bool);
        /// Gives the view the keyboard focus.
        fn focus(&self);
        /// Moves the view above the other views of its window.
        fn raise(&self);
        /// The address of the document shown.
        fn url(&self) -> String;
        fn open_devtools(&self);
    }

    /// What a tab's view offers on top: pages, their history and the
    /// browser's controls over them.
    pub trait PageView: EngineView {
        /// Opens `platform_url` (an address as the engine is given it).
        fn navigate(&self, platform_url: &str);
        /// The same, in place of the current entry of the history.
        fn navigate_replacing(&self, platform_url: &str);
        fn reload(&self, bypass_cache: bool);
        fn stop(&self);
        fn go_back(&self);
        fn go_forward(&self);
        fn can_go_back(&self) -> bool;
        fn can_go_forward(&self) -> bool;
        /// The page's zoom; 1.0 is 100%.
        fn zoom(&self, factor: f64);
        fn print(&self);
        /// Finds `text` in the page and selects the next (previous) match.
        fn find(&self, text: &str, backwards: bool);
        /// Clears what `find` left selected or highlighted.
        fn find_stop(&self);
        /// Mutes or unmutes the page; whether the engine could.
        fn set_muted(&self, muted: bool) -> bool;
        /// Asks for the page to be suspended; `false` when it cannot be
        /// asked (`answered` is then never called). See
        /// [`super::Capabilities::suspend`].
        fn suspend(&self, answered: impl FnOnce(bool) + 'static) -> bool;
        fn resume(&self);
        /// A picture of what the view shows, as PNG.
        fn capture_png(&self, done: impl FnOnce(Result<Vec<u8>, String>) + 'static);
        /// Where downloads of this view are saved, and whether to ask.
        fn set_download_dir(&self, dir: PathBuf);
        fn set_ask_download_location(&self, ask: bool);
        /// Answers a permission request the view reported; `None` lets the
        /// engine decide as it would by itself.
        fn resolve_permission(&self, request: u64, allow: Option<bool>);
        /// Answers a context menu the view reported; `None` closes it.
        fn select_context_menu_item(&self, request: u64, item: Option<i32>);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_another_engine_it_is_wrys() {
        let engine = Engine::current();
        assert_eq!(engine, Engine::built_in());
        if cfg!(windows) {
            assert_eq!(engine, Engine::WebView2);
        } else {
            assert_eq!(engine, Engine::WebKitGtk);
        }
        assert!(!engine.description().is_empty());
    }

    #[test]
    fn only_webview2_suspends_pages_and_runs_chrome_extensions() {
        for engine in [Engine::WebKitGtk, Engine::Servo] {
            let can = engine.capabilities();
            assert!(!can.chrome_extensions, "{engine:?}");
            assert!(!can.suspend, "{engine:?}");
        }
        let webview2 = Engine::WebView2.capabilities();
        assert!(webview2.chrome_extensions && webview2.suspend);
    }
}
