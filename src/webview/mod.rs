//! WebView integration.
//!
//! [`args`] (always compiled, unit-tested everywhere) builds the Chromium
//! arguments for engine contexts, [`events`] defines what a WebView reports
//! and [`net_log`] reads the engine's record of its network activity for the
//! self-test. The rest of this module is the GUI shell's glue around CEF on
//! Windows (`host_cef.rs`) or WebKitGTK on Linux (`host_linux.rs`) and only
//! exists with `cfg(shell)`.

/// Whether the engine can suspend a page and give it back as it was: CEF
/// freezes it (Chromium's page lifecycle); WebKitGTK cannot, so background
/// tabs of the development shell are unloaded instead (see `tabs::lifecycle`).
pub const CAN_SUSPEND: bool = cfg!(windows);

pub mod args;
#[cfg(all(windows, feature = "cef-engine"))]
pub mod cef;
#[cfg(shell)]
pub mod common;
pub mod events;
#[cfg(all(shell, not(windows)))]
#[path = "host_linux.rs"]
pub mod host;
#[cfg(all(shell, windows, feature = "cef-engine"))]
#[path = "host_cef.rs"]
pub mod host;
pub mod icons;
pub mod main_response;

pub mod net_log;
#[cfg(windows)]
pub mod win_common;

/// Human-readable name of the web engine in use.
pub fn engine_description() -> &'static str {
    if cfg!(windows) {
        "Chromium (CEF)"
    } else {
        "WebKitGTK (development shell)"
    }
}

/// Version of the installed web engine, if it can be determined.
#[cfg(all(shell, windows, feature = "cef-engine"))]
pub fn engine_version() -> Option<String> {
    unsafe extern "C" {
        fn cef_version_info(entry: std::ffi::c_int) -> std::ffi::c_int;
    }
    // cef_version_info.h defines entries 4 through 7 as Chromium's major,
    // minor, build and patch. The linked libcef owns the version data.
    let [major, minor, build, patch] = [4, 5, 6, 7].map(|entry| unsafe { cef_version_info(entry) });
    Some(format!("{major}.{minor}.{build}.{patch}"))
}

#[cfg(all(shell, not(windows)))]
pub fn engine_version() -> Option<String> {
    wry::webview_version().ok().filter(|v| !v.is_empty())
}

#[cfg(not(shell))]
pub fn engine_version() -> Option<String> {
    None
}
