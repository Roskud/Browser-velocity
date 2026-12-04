//! WebView integration.
//!
//! [`engine`] says which web engine runs and what each engine's views offer
//! the browser, [`args`] (always compiled, unit-tested everywhere) builds the
//! Chromium arguments for WebView2 environments, [`events`] defines what a
//! WebView reports and [`net_log`] reads the engine's record of its network
//! activity for the self-test. [`host`] makes and controls the views, with
//! wry / WebView2 or an engine installed in its place; it and `win` exist
//! with `cfg(shell)` only.

/// Whether the engine can suspend a page and give it back as it was: WebView2
/// can (`TrySuspend`); WebKitGTK and Servo have no such thing, so there a
/// background tab is only ever unloaded (see `tabs::lifecycle`).
pub fn can_suspend() -> bool {
    engine::Engine::current().capabilities().suspend
}

pub mod args;
pub mod engine;
pub mod events;
#[cfg(shell)]
pub mod host;
pub mod net_log;
#[cfg(windows)]
pub mod win;

/// Human-readable name of the web engine in use.
pub fn engine_description() -> &'static str {
    engine::Engine::current().description()
}

/// Version of the installed web engine, if it can be determined.
#[cfg(shell)]
pub fn engine_version() -> Option<String> {
    host::backend().version()
}

#[cfg(not(shell))]
pub fn engine_version() -> Option<String> {
    None
}
