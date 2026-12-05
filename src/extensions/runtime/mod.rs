//! The browser's own extension runtime, independent of the web engine.
//!
//! WebView2 runs extensions itself (`super::engine`); Servo does not, so on
//! Servo the browser runs them: it reads what each extension asks for from
//! its manifest, picks the content scripts for each page, keeps its storage,
//! carries its messages and answers its calls about tabs. This module holds
//! all of that which does not depend on an engine, and is tested on its
//! own; the Servo build wires it to the engine (docs/SERVO-EXTENSIONS.md).
//! The browser on WebView2 does not use it.

pub mod access;
pub mod action;
pub mod alarms;
pub mod button_image;
pub mod calls;
pub mod commands;
pub mod content_scripts;
pub mod context_menus;
pub mod cookies_api;
pub mod dnr;
pub mod execute;
pub mod host;
pub mod i18n;
pub mod messaging;
pub mod patterns;
pub mod resources;
pub mod scripting;
pub mod shared;
pub mod storage;
pub mod tab_events;
pub mod tabs;
pub mod web_navigation;
pub mod windows_api;
