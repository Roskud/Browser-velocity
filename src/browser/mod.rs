//! Browser-level logic that is independent of the GUI toolkit: commands,
//! keyboard shortcuts and window layout. The window controller that drives
//! WebViews lives in the shell (`cfg(shell)`).

pub mod commands;
pub mod layout;
pub mod shortcuts;

pub use commands::Command;
