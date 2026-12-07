//! Application layer: command line, data locations, logging, single-instance
//! handling and (with the GUI shell) the event loop.

pub mod args;
pub mod default_browser;
pub mod instance;
pub mod logging;
pub mod paths;
#[cfg(shell)]
pub mod shell;
pub mod supervisor;
