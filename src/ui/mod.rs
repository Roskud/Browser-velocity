//! The browser's own user interface, as seen from Rust.
//!
//! The UI is plain HTML/CSS/JS under `ui/`, embedded into the executable at
//! build time and served to WebViews through two custom protocols:
//!
//! * `velocity-ui` - the trusted browser UI (toolbar, popups). Only ever
//!   loaded in the dedicated UI WebViews.
//! * `velocity-internal` - the `velocity://` pages shown inside tabs.
//!
//! This module holds the asset table, the protocol handler logic (including
//! the Content-Security-Policy every document is served with) and the wire
//! format of the JS <-> Rust message bridge.

pub mod assets;
pub mod ipc;
pub mod protocol;
pub mod suggestions;
pub mod tab_popup;
pub mod toolbar_tabs;

pub use ipc::{CmdError, IpcRequest};
pub use protocol::{serve, AssetResponse, Bundle};
