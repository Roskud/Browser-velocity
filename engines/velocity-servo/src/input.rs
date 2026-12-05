//! The input of the browser's windows, as Servo takes it.

use std::str::FromStr;

use keyboard_types::{Code, Key, KeyState, Location, Modifiers, NamedKey};
use servo::{
    DevicePoint, InputEvent, KeyboardEvent, MouseButton, MouseButtonAction, MouseButtonEvent,
    MouseMoveEvent, WebViewPoint, WheelDelta, WheelEvent, WheelMode,
};
use tao::event::{ElementState, KeyEvent, MouseScrollDelta};
use tao::keyboard::{Key as TaoKey, KeyLocation, ModifiersState};

/// How far one notch of a wheel scrolls, in pixels.
const LINE_HEIGHT: f64 = 38.0;

/// A point of a view: `x`, `y` in the view's own physical pixels.
pub fn point(x: f64, y: f64) -> WebViewPoint {
    WebViewPoint::Device(DevicePoint::new(x as f32, y as f32))
}

pub fn mouse_move(x: f64, y: f64) -> InputEvent {
    InputEvent::MouseMove(MouseMoveEvent::new(point(x, y)))
}

pub fn mouse_button(
    state: ElementState,
    button: tao::event::MouseButton,
    x: f64,
    y: f64,
) -> Option<InputEvent> {
    let button = match button {
        tao::event::MouseButton::Left => MouseButton::Primary,
        tao::event::MouseButton::Right => MouseButton::Secondary,
        tao::event::MouseButton::Middle => MouseButton::Auxiliary,
        // The extra buttons are Back and Forward on most mice.
        tao::event::MouseButton::Other(4) => MouseButton::Back,
        tao::event::MouseButton::Other(5) => MouseButton::Forward,
        _ => return None,
    };
    let action = match state {
        ElementState::Pressed => MouseButtonAction::Down,
        _ => MouseButtonAction::Up,
    };
    Some(InputEvent::MouseButton(MouseButtonEvent::new(
        action,
        button,
        point(x, y),
    )))
}

pub fn wheel(delta: MouseScrollDelta, x: f64, y: f64) -> Option<InputEvent> {
    let (dx, dy, mode) = match delta {
        MouseScrollDelta::LineDelta(dx, dy) => (
            dx as f64 * LINE_HEIGHT,
            dy as f64 * LINE_HEIGHT,
            WheelMode::DeltaPixel,
        ),
        MouseScrollDelta::PixelDelta(delta) => (delta.x, delta.y, WheelMode::DeltaPixel),
        _ => return None,
    };
    Some(InputEvent::Wheel(WheelEvent::new(
        WheelDelta {
            x: dx,
            y: dy,
            z: 0.0,
            mode,
        },
        point(x, y),
    )))
}

pub fn modifiers(state: ModifiersState) -> Modifiers {
    let mut modifiers = Modifiers::empty();
    if state.shift_key() {
        modifiers |= Modifiers::SHIFT;
    }
    if state.control_key() {
        modifiers |= Modifiers::CONTROL;
    }
    if state.alt_key() {
        modifiers |= Modifiers::ALT;
    }
    if state.super_key() {
        modifiers |= Modifiers::META;
    }
    modifiers
}

/// A key the window got, as the page is to see it.
pub fn keyboard(event: &KeyEvent, modifiers_now: ModifiersState) -> InputEvent {
    let key = match &event.logical_key {
        TaoKey::Character(text) => Key::Character(text.to_string()),
        TaoKey::Dead(_) => Key::Named(NamedKey::Dead),
        TaoKey::Unidentified(_) => Key::Named(NamedKey::Unidentified),
        // The names of the named keys are those of the UI Events
        // specification in both libraries ("Enter", "ArrowLeft", "F5"...).
        other => {
            Key::Named(NamedKey::from_str(&format!("{other:?}")).unwrap_or(NamedKey::Unidentified))
        }
    };
    let code = Code::from_str(&format!("{:?}", event.physical_key)).unwrap_or(Code::Unidentified);
    let location = match event.location {
        KeyLocation::Left => Location::Left,
        KeyLocation::Right => Location::Right,
        KeyLocation::Numpad => Location::Numpad,
        _ => Location::Standard,
    };
    let state = match event.state {
        ElementState::Pressed => KeyState::Down,
        _ => KeyState::Up,
    };
    InputEvent::Keyboard(KeyboardEvent::new(keyboard_types::KeyboardEvent {
        state,
        key,
        code,
        location,
        modifiers: modifiers(modifiers_now),
        repeat: event.repeat,
        is_composing: false,
    }))
}

/// The browser's shortcut a key stroke would be, if any (`shortcuts`): the
/// key as placed on the keyboard, as WebView2's virtual keys give it.
pub fn stroke(
    event: &KeyEvent,
    modifiers_now: ModifiersState,
) -> Option<velocity_browser::browser::shortcuts::KeyStroke> {
    use tao::keyboard::KeyCode as K;
    use velocity_browser::browser::shortcuts::{Key as S, KeyStroke};
    let name = format!("{:?}", event.physical_key);
    let key = if let Some(letter) = name.strip_prefix("Key").filter(|rest| rest.len() == 1) {
        S::Letter(letter.as_bytes()[0])
    } else if let Some(digit) = name
        .strip_prefix("Digit")
        .or_else(|| name.strip_prefix("Numpad"))
        .filter(|rest| rest.len() == 1 && rest.as_bytes()[0].is_ascii_digit())
    {
        S::Digit(digit.as_bytes()[0])
    } else if let Some(number) = name
        .strip_prefix('F')
        .and_then(|rest| rest.parse::<u8>().ok())
        .filter(|number| (1..=24).contains(number))
    {
        S::Function(number)
    } else {
        match event.physical_key {
            K::Tab => S::Tab,
            K::Escape => S::Escape,
            K::ArrowLeft => S::Left,
            K::ArrowRight => S::Right,
            K::PageUp => S::PageUp,
            K::PageDown => S::PageDown,
            K::Home => S::Home,
            K::End => S::End,
            K::Delete => S::Delete,
            K::Equal | K::NumpadAdd => S::Plus,
            K::Minus | K::NumpadSubtract => S::Minus,
            K::BrowserBack => S::BrowserBack,
            K::BrowserForward => S::BrowserForward,
            K::BrowserRefresh => S::BrowserRefresh,
            K::BrowserStop => S::BrowserStop,
            K::BrowserHome => S::BrowserHome,
            _ => return None,
        }
    };
    Some(KeyStroke {
        key,
        ctrl: modifiers_now.control_key(),
        shift: modifiers_now.shift_key(),
        alt: modifiers_now.alt_key(),
    })
}
