//! Velocity Browser.
//!
//! The crate is split into platform-independent core modules (everything that
//! can be unit-tested on any OS) and the GUI shell (`cfg(shell)`), which hosts
//! Chromium (CEF) on Windows, or WebKitGTK on Linux with the development-only
//! `linux-dev-shell` feature.
//!
//! See `docs/ARCHITECTURE.md` for the module map and data flow.

#[cfg(all(windows, shell, not(feature = "cef-engine")))]
compile_error!("a browser for Windows needs the cef-engine feature");

pub mod app;
pub mod bookmarks;
pub mod browser;
pub mod downloads;
pub mod extensions;
pub mod history;
pub mod migration;
pub mod navigation;
pub mod notes;
pub mod passwords;
pub mod performance;
pub mod privacy;
pub mod profiles;
pub mod proxy;
pub mod report;
pub mod security;
pub mod settings;
pub mod storage;
pub mod tabs;
pub mod translate;
pub mod ui;
pub mod update;
pub mod webview;
pub mod widgets;

/// Version of the browser (from Cargo.toml).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Product name shown in the UI and used for data directories.
pub const PRODUCT_NAME: &str = "Velocity Browser";
