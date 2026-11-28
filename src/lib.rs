//! Velocity Browser.
//!
//! The crate is split into platform-independent core modules (everything that
//! can be unit-tested on any OS) and the GUI shell (`cfg(shell)`), which hosts
//! WebView2 through wry and is compiled on Windows, or on Linux with the
//! development-only `linux-dev-shell` feature.
//!
//! See `docs/ARCHITECTURE.md` for the module map and data flow.

pub mod navigation;
pub mod proxy;
pub mod settings;
pub mod storage;

/// Version of the browser (from Cargo.toml).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// Product name shown in the UI and used for data directories.
pub const PRODUCT_NAME: &str = "Velocity Browser";
