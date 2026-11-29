//! WebView integration.
//!
//! [`args`] (always compiled, unit-tested everywhere) builds the Chromium
//! arguments for WebView2 environments and [`events`] defines what a WebView
//! reports. The rest of this module is the GUI shell's glue around wry /
//! WebView2 and only exists with `cfg(shell)`.

pub mod args;
pub mod events;
#[cfg(shell)]
pub mod host;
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
