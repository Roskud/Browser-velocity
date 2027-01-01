//! Browser-level logic. Commands, keyboard shortcuts and window layout are
//! independent of the GUI toolkit; the window controller and the IPC command
//! handlers exist with the GUI shell (`cfg(shell)`).

pub mod commands;
pub mod context_menu;
pub mod engine_menu;
pub mod engine_policy;
pub mod infobars;
pub mod layout;
pub mod newtab;
pub mod page_tools;
pub mod pip;
pub mod reader;
pub mod selection;
pub mod shortcuts;
pub mod volume;

#[cfg(shell)]
mod events;
#[cfg(shell)]
pub mod handlers;
#[cfg(shell)]
pub mod window;

pub use commands::{valid_site_zoom, Command, SITE_MUTE_KEY, SITE_ZOOM_KEY};
