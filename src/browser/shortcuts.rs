//! Keyboard shortcuts.
//!
//! One table maps key strokes to [`Command`]s. On Windows the strokes come
//! from WebView2's `AcceleratorKeyPressed` event (virtual-key codes); the
//! trusted UI documents forward their own `keydown` events using the same
//! codes (`KeyboardEvent.keyCode` matches Windows virtual keys), so there is a
//! single source of truth for shortcuts.

use super::commands::Command;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Key {
    /// 'A'..='Z'
    Letter(u8),
    /// '0'..='9' (main row or numpad)
    Digit(u8),
    /// F1..F24
    Function(u8),
    Tab,
    Escape,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Delete,
    Plus,
    Minus,
    BrowserBack,
    BrowserForward,
    BrowserRefresh,
    BrowserStop,
    BrowserHome,
}

impl Key {
    /// Converts a Windows virtual-key code.
    pub fn from_vk(vk: u32) -> Option<Key> {
        Some(match vk {
            0x09 => Key::Tab,
            0x1B => Key::Escape,
            0x21 => Key::PageUp,
            0x22 => Key::PageDown,
            0x23 => Key::End,
            0x24 => Key::Home,
            0x25 => Key::Left,
            0x27 => Key::Right,
            0x2E => Key::Delete,
            0x30..=0x39 => Key::Digit(b'0' + (vk - 0x30) as u8),
            0x41..=0x5A => Key::Letter(b'A' + (vk - 0x41) as u8),
            0x60..=0x69 => Key::Digit(b'0' + (vk - 0x60) as u8),
            0x6B | 0xBB => Key::Plus,
            0x6D | 0xBD => Key::Minus,
            0x70..=0x87 => Key::Function((vk - 0x70 + 1) as u8),
            0xA6 => Key::BrowserBack,
            0xA7 => Key::BrowserForward,
            0xA8 => Key::BrowserRefresh,
            0xA9 => Key::BrowserStop,
            0xAC => Key::BrowserHome,
            _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct KeyStroke {
    pub key: Key,
    pub ctrl: bool,
    pub shift: bool,
    pub alt: bool,
}

impl KeyStroke {
    pub fn from_vk(vk: u32, ctrl: bool, shift: bool, alt: bool) -> Option<KeyStroke> {
        Key::from_vk(vk).map(|key| KeyStroke {
            key,
            ctrl,
            shift,
            alt,
        })
    }
}

/// Resolves a key stroke to a browser command.
///
/// Editing shortcuts (Ctrl+C/V/X/A/Z/Y), text navigation and anything not
/// listed here return `None` and are left to the page.
pub fn resolve(stroke: KeyStroke) -> Option<Command> {
    use Command as C;
    let KeyStroke {
        key,
        ctrl,
        shift,
        alt,
    } = stroke;
    let letter = |c: u8| key == Key::Letter(c);
    Some(match (ctrl, shift, alt) {
        // ---- no modifiers ---------------------------------------------------
        (false, false, false) => match key {
            Key::Function(5) | Key::BrowserRefresh => C::Reload,
            Key::Function(3) => C::FindNext,
            Key::Function(6) => C::FocusAddressBar,
            Key::Function(9) => C::ReaderMode,
            Key::Function(11) => C::ToggleFullscreen,
            Key::Function(12) => C::DevTools,
            Key::Escape | Key::BrowserStop => C::Escape,
            Key::BrowserBack => C::Back,
            Key::BrowserForward => C::Forward,
            Key::BrowserHome => C::Home,
            _ => return None,
        },
        // ---- Shift ----------------------------------------------------------
        (false, true, false) => match key {
            Key::Function(3) => C::FindPrev,
            Key::Function(5) => C::HardReload,
            _ => return None,
        },
        // ---- Ctrl -----------------------------------------------------------
        (true, false, false) => match key {
            _ if letter(b'T') => C::NewTab,
            _ if letter(b'W') => C::CloseTab,
            Key::Function(4) => C::CloseTab,
            _ if letter(b'N') => C::NewWindow,
            _ if letter(b'R') => C::Reload,
            Key::Function(5) => C::HardReload,
            _ if letter(b'L') || letter(b'E') || letter(b'K') => C::FocusAddressBar,
            _ if letter(b'F') => C::Find,
            _ if letter(b'G') => C::FindNext,
            _ if letter(b'H') => C::OpenHistory,
            _ if letter(b'J') => C::OpenDownloads,
            _ if letter(b'D') => C::BookmarkPage,
            _ if letter(b'U') => C::ViewSource,
            _ if letter(b'P') => C::Print,
            Key::Tab | Key::PageDown => C::NextTab,
            Key::PageUp => C::PrevTab,
            Key::Plus => C::ZoomIn,
            Key::Minus => C::ZoomOut,
            Key::Digit(b'0') => C::ZoomReset,
            Key::Digit(d @ b'1'..=b'9') => C::SelectTab(d - b'0'),
            _ => return None,
        },
        // ---- Ctrl+Shift -----------------------------------------------------
        (true, true, false) => match key {
            _ if letter(b'T') => C::ReopenClosedTab,
            _ if letter(b'N') => C::NewPrivateWindow,
            _ if letter(b'W') => C::CloseWindow,
            _ if letter(b'R') => C::HardReload,
            _ if letter(b'G') => C::FindPrev,
            _ if letter(b'B') => C::ToggleBookmarksBar,
            _ if letter(b'O') => C::OpenBookmarks,
            _ if letter(b'I') => C::DevTools,
            _ if letter(b'M') => C::ToggleMuteTab,
            _ if letter(b'K') => C::DuplicateTab,
            _ if letter(b'A') => C::SearchTabs,
            _ if letter(b'S') => C::CapturePage,
            Key::Delete => C::ClearBrowsingData,
            Key::Tab => C::PrevTab,
            Key::PageUp => C::MoveTabLeft,
            Key::PageDown => C::MoveTabRight,
            // Ctrl+Shift+= is how "Ctrl +" is typed on many layouts.
            Key::Plus => C::ZoomIn,
            _ => return None,
        },
        // ---- Alt ------------------------------------------------------------
        (false, false, true) => match key {
            Key::Left => C::Back,
            Key::Right => C::Forward,
            Key::Home => C::Home,
            _ if letter(b'D') => C::FocusAddressBar,
            _ if letter(b'F') => C::MainMenu,
            _ if letter(b'P') => C::ProxySwitcher,
            _ if letter(b'R') => C::RotateProxy,
            _ => return None,
        },
        _ => return None,
    })
}

/// Keys for which WebView2's built-in accelerator must be suppressed even
/// when the browser has no command for them, so that the engine does not act
/// behind the browser's back in the trusted UI documents (e.g. reloading the
/// toolbar). Used by the UI WebViews only.
pub fn is_engine_accelerator(stroke: KeyStroke) -> bool {
    matches!(
        stroke,
        KeyStroke {
            key: Key::Function(5) | Key::Function(7) | Key::BrowserRefresh,
            ..
        }
    ) || (stroke.ctrl
        && matches!(
            stroke.key,
            Key::Letter(b'R') | Key::Letter(b'P') | Key::Letter(b'S') | Key::Letter(b'O')
        ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;

    fn stroke(vk: u32, ctrl: bool, shift: bool, alt: bool) -> KeyStroke {
        KeyStroke::from_vk(vk, ctrl, shift, alt).unwrap()
    }

    #[test]
    fn common_shortcuts() {
        let cases = [
            (stroke(b'T' as u32, true, false, false), Command::NewTab),
            (stroke(b'W' as u32, true, false, false), Command::CloseTab),
            (
                stroke(b'T' as u32, true, true, false),
                Command::ReopenClosedTab,
            ),
            (
                stroke(b'N' as u32, true, true, false),
                Command::NewPrivateWindow,
            ),
            (
                stroke(b'L' as u32, true, false, false),
                Command::FocusAddressBar,
            ),
            (stroke(0x09, true, false, false), Command::NextTab),
            (stroke(0x09, true, true, false), Command::PrevTab),
            (stroke(0x74, false, false, false), Command::Reload),
            (stroke(0x74, true, false, false), Command::HardReload),
            (stroke(0x7A, false, false, false), Command::ToggleFullscreen),
            (stroke(0x78, false, false, false), Command::ReaderMode),
            (stroke(0x25, false, false, true), Command::Back),
            (stroke(0x27, false, false, true), Command::Forward),
            (stroke(0xBB, true, false, false), Command::ZoomIn),
            (stroke(0x6B, true, false, false), Command::ZoomIn),
            (stroke(0xBD, true, false, false), Command::ZoomOut),
            (stroke(0x30, true, false, false), Command::ZoomReset),
            (stroke(0x60, true, false, false), Command::ZoomReset),
            (stroke(0x31, true, false, false), Command::SelectTab(1)),
            (stroke(0x39, true, false, false), Command::SelectTab(9)),
            (stroke(0x1B, false, false, false), Command::Escape),
            (stroke(0x2E, true, true, false), Command::ClearBrowsingData),
            (
                stroke(b'P' as u32, false, false, true),
                Command::ProxySwitcher,
            ),
            (stroke(b'F' as u32, true, false, false), Command::Find),
        ];
        for (key, command) in cases {
            assert_eq!(resolve(key), Some(command), "{key:?}");
        }
    }

    #[test]
    fn editing_keys_are_left_to_the_page() {
        for letter in *b"CVXAZYS" {
            assert_eq!(
                resolve(stroke(letter as u32, true, false, false)),
                None,
                "Ctrl+{}",
                letter as char
            );
        }
        // Plain typing never triggers commands.
        for vk in (0x30..=0x39).chain(0x41..=0x5A) {
            assert_eq!(resolve(stroke(vk, false, false, false)), None);
            assert_eq!(resolve(stroke(vk, false, true, false)), None);
        }
        // Plain arrows, Home/End, Tab and Delete belong to the page.
        for vk in [0x25, 0x27, 0x24, 0x23, 0x09, 0x2E, 0x21, 0x22] {
            assert_eq!(resolve(stroke(vk, false, false, false)), None, "{vk:#x}");
        }
        // AltGr (Ctrl+Alt) combinations type characters on many layouts.
        for vk in 0x41..=0x5A {
            assert_eq!(resolve(stroke(vk, true, false, true)), None);
        }
        // Alt+F4 is the system's window-close shortcut.
        assert_eq!(resolve(stroke(0x73, false, false, true)), None);
    }

    #[test]
    fn unknown_virtual_keys() {
        assert_eq!(Key::from_vk(0x00), None);
        assert_eq!(Key::from_vk(0x10), None); // Shift itself
        assert_eq!(Key::from_vk(0x11), None); // Ctrl itself
        assert_eq!(Key::from_vk(0xFFFF), None);
        assert_eq!(Key::from_vk(0x70), Some(Key::Function(1)));
        assert_eq!(Key::from_vk(0x7B), Some(Key::Function(12)));
    }

    #[test]
    fn every_stroke_maps_to_at_most_one_command_and_table_is_consistent() {
        // Enumerate the whole key space and make sure resolution is a pure
        // function with no command reachable only through an invalid key.
        let mut reachable: HashMap<Command, Vec<KeyStroke>> = HashMap::new();
        for vk in 0..=0xFFu32 {
            for bits in 0..8u8 {
                let (ctrl, shift, alt) = (bits & 1 != 0, bits & 2 != 0, bits & 4 != 0);
                if let Some(key) = KeyStroke::from_vk(vk, ctrl, shift, alt) {
                    if let Some(command) = resolve(key) {
                        reachable.entry(command).or_default().push(key);
                    }
                }
            }
        }
        for command in [
            Command::NewTab,
            Command::CloseTab,
            Command::Reload,
            Command::Back,
            Command::Forward,
            Command::Find,
            Command::FocusAddressBar,
            Command::ToggleFullscreen,
            Command::OpenHistory,
            Command::OpenDownloads,
            Command::BookmarkPage,
            Command::NewPrivateWindow,
            Command::ProxySwitcher,
            Command::RotateProxy,
        ] {
            assert!(
                reachable.contains_key(&command),
                "{command:?} has no shortcut"
            );
        }
    }

    #[test]
    fn engine_accelerators() {
        assert!(is_engine_accelerator(stroke(0x74, false, false, false)));
        assert!(is_engine_accelerator(stroke(
            b'R' as u32,
            true,
            false,
            false
        )));
        assert!(is_engine_accelerator(stroke(
            b'P' as u32,
            true,
            false,
            false
        )));
        assert!(!is_engine_accelerator(stroke(
            b'C' as u32,
            true,
            false,
            false
        )));
        assert!(!is_engine_accelerator(stroke(
            b'A' as u32,
            false,
            false,
            false
        )));
    }
}
