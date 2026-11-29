//! Browser extensions.
//!
//! * [`package`] reads an extension as it arrives - a `.crx` package (whose
//!   signature is verified, [`crx`]), a ZIP archive ([`zip`]) or a folder -
//!   and [`permissions`] weighs what its [`manifest`] asks for;
//! * [`store`] keeps the installed ones: a row in the profile database and
//!   a directory of files each;
//! * the web engine runs them. What it should run is told to it as a list
//!   ([`store::Wanted`]), and what it made of that comes back as an
//!   [`EngineReport`].
//!
//! The browser's own documents - the toolbar, the popups, the `velocity://`
//! pages - are out of an extension's reach: they live under schemes of
//! their own, which no extension is given access to (see
//! `navigation::internal`).

#[cfg(shell)]
pub mod commands;
pub mod crx;
#[cfg(shell)]
pub mod engine;
pub mod id;
pub mod manifest;
pub mod package;
pub mod permissions;
pub mod store;
pub mod toolbar;
pub mod webstore;
pub mod zip;

/// What the engine made of the extensions it was told to have.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EngineReport {
    /// Every extension it listed before it was told anything.
    pub listed: Vec<String>,
    /// The extensions it has now, and whether each one runs.
    pub present: Vec<(String, bool)>,
    /// Extensions it would not take, and what it said.
    pub refused: Vec<(String, String)>,
    /// Extensions it had that are not wanted any more.
    pub removed: Vec<String>,
    /// Extensions it listed that the browser never gave it - its own, such
    /// as its PDF viewer. They are left as they are.
    pub engines_own: Vec<String>,
    /// It could not be asked at all (extensions are not allowed in this
    /// run, or this engine has none).
    pub unavailable: Option<String>,
    /// What the engine's record said it had been given when it was told.
    pub given_before: Vec<String>,
    /// The answer came after the plan had been given up on.
    pub late: bool,
}
