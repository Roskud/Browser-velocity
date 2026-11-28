//! WebView integration.
//!
//! [`args`] (always compiled, unit-tested everywhere) builds the Chromium
//! arguments for WebView2 environments. The rest of this module is the GUI
//! shell's glue around wry / WebView2 and only exists with `cfg(shell)`.

pub mod args;
