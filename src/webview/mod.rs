//! WebView integration.
//!
//! [`args`] (always compiled, unit-tested everywhere) builds the Chromium
//! arguments for WebView2 environments, [`events`] defines what a WebView
//! reports and [`net_log`] reads the engine's record of its network activity
//! for the self-test. The rest of this module is the GUI shell's glue around wry /
//! WebView2 and only exists with `cfg(shell)`.

/// Whether the engine can suspend a page and give it back as it was: WebView2
/// can (`TrySuspend`); WebKitGTK has no such thing, so there a background
/// tab is only ever unloaded (see `tabs::lifecycle`).
pub const CAN_SUSPEND: bool = cfg!(all(windows, not(feature = "cef-engine")));

pub mod args;
#[cfg(all(windows, feature = "cef-engine"))]
pub mod cef;
pub mod events;
#[cfg(all(shell, not(feature = "cef-engine")))]
pub mod host;
/// With CEF: the views on CEF, behind the interface of `host.rs`, which is
/// kept as `host_wv` for what does not depend on the engine.
#[cfg(all(windows, feature = "cef-engine"))]
#[path = "host_cef.rs"]
pub mod host;
#[cfg(all(windows, feature = "cef-engine"))]
#[path = "host.rs"]
#[allow(dead_code)]
pub mod host_wv;
pub mod net_log;
#[cfg(windows)]
pub mod win;

/// Human-readable name of the web engine in use.
pub fn engine_description() -> &'static str {
    if cfg!(windows) {
        "Microsoft Edge WebView2 (Chromium)"
    } else {
        "WebKitGTK (development shell)"
    }
}

/// Version of the installed web engine, if it can be determined.
#[cfg(shell)]
pub fn engine_version() -> Option<String> {
    wry::webview_version().ok().filter(|v| !v.is_empty())
}

#[cfg(not(shell))]
pub fn engine_version() -> Option<String> {
    None
}
