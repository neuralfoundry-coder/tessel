//! Translates keyboard, mouse, and paste input into the bytes a shell expects (xterm).

use term_core::{Modes, ViewPoint};
use winit::event::{ElementState, KeyEvent};
use winit::keyboard::{Key, KeyCode, KeyLocation, ModifiersState, NamedKey, PhysicalKey};
use winit::platform::modifier_supplement::KeyEventExtModifierSupplement;

use crate::config::ShiftEnter;

/// Largest number of reports one wheel event can produce.
const MAX_WHEEL_STEPS: u32 = 100;
/// Pastes longer than this ask for confirmation.
const LARGE_PASTE_BYTES: usize = 5 * 1024;

/// A key event that, unlike winit's `KeyEvent`, can be built outside winit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct KeyInput {
    /// The key with Shift and AltGr applied.
    pub logical: Key,
    /// The key as if no modifier were held.
    pub unmodified: Key,
    pub physical: PhysicalKey,
    pub location: KeyLocation,
    /// Text the key produced, ignoring Ctrl.
    pub text: Option<String>,
    pub pressed: bool,
    pub repeat: bool,
    /// Application keypad encodings apply only while NumLock is off, as in xterm.
    pub num_lock: bool,
}

impl KeyInput {
    /// A plain key press on the main keyboard, with NumLock on.
    pub fn press(logical: Key, physical: KeyCode) -> Self {
        let text = logical.to_text().map(str::to_owned);
        Self {
            unmodified: logical.clone(),
            logical,
            physical: PhysicalKey::Code(physical),
            location: KeyLocation::Standard,
            text,
            pressed: true,
            repeat: false,
            num_lock: true,
        }
    }
}

impl From<&KeyEvent> for KeyInput {
    fn from(event: &KeyEvent) -> Self {
        Self {
            logical: event.logical_key.clone(),
            unmodified: event.key_without_modifiers(),
            physical: event.physical_key,
            location: event.location,
            text: event.text.as_ref().map(|t| t.to_string()),
            pressed: event.state == ElementState::Pressed,
            repeat: event.repeat,
            num_lock: num_lock_on(),
        }
    }
}

fn num_lock_on() -> bool {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetKeyState, VK_NUMLOCK};
    // SAFETY: no preconditions.
    unsafe { GetKeyState(VK_NUMLOCK as i32) & 1 != 0 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseButton {
    Left,
    Middle,
    Right,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MouseInput {
    Press(MouseButton),
    Release(MouseButton),
    /// Pointer entered another cell; carries the held button, if any.
    Move(Option<MouseButton>),
    /// Wheel steps; positive is up (away from the user).
    Wheel(i32),
    /// Horizontal wheel steps; positive is right.
    WheelHorizontal(i32),
}

/// True when Ctrl+Alt is really AltGr: the key produced a character that it does not
/// produce on its own, such as `@` from Ctrl+Alt+Q on a German keyboard.
pub fn is_altgr_text(event: &KeyInput, mods: ModifiersState) -> bool {
    if !(mods.control_key() && mods.alt_key()) {
        return false;
    }
    let Some(text) = printable(event.text.as_deref()) else {
        return false;
    };
    match &event.unmodified {
        Key::Character(base) => text.to_lowercase() != base.to_lowercase(),
        _ => false,
    }
}

fn printable(text: Option<&str>) -> Option<&str> {
    text.filter(|t| !t.is_empty() && !t.chars().any(char::is_control))
}

/// Encodes a key press for the shell. `None` means the key sends nothing.
///
/// Text committed by an IME does not pass through here; send its UTF-8 as is.
pub fn encode_key(event: &KeyInput, mods: ModifiersState, modes: &Modes) -> Option<Vec<u8>> {
    if !event.pressed || mods.super_key() {
        return None;
    }
    if is_altgr_text(event, mods) {
        return event.text.as_ref().map(|t| t.clone().into_bytes());
    }
    if modes.disambiguate_keys
        && let Some(bytes) = encode_csi_u(event, mods)
    {
        return Some(bytes);
    }
    if let Some(bytes) = encode_app_keypad(event, mods, modes) {
        return Some(bytes);
    }
    match &event.logical {
        Key::Named(named) => encode_named(*named, mods, modes),
        Key::Dead(_) => None,
        _ => encode_character(event, mods),
    }
}

/// The kitty keyboard protocol with the "disambiguate" flag. `None` for the keys that keep
/// their xterm form.
fn encode_csi_u(event: &KeyInput, mods: ModifiersState) -> Option<Vec<u8>> {
    let chord = mods.control_key() || mods.alt_key();
    let code = match &event.logical {
        Key::Named(NamedKey::Escape) => 27,
        // Without a modifier these stay as they are, so that a shell remains usable after a
        // program died without turning the protocol off.
        Key::Named(NamedKey::Enter) if !mods.is_empty() => 13,
        Key::Named(NamedKey::Tab) if !mods.is_empty() => 9,
        Key::Named(NamedKey::Backspace) if !mods.is_empty() => 127,
        Key::Named(NamedKey::Space) if chord => 32,
        // Its xterm form reads as a cursor position report when modified.
        Key::Named(NamedKey::F3) => {
            return Some(match modifier_param(mods) {
                1 => b"\x1b[13~".to_vec(),
                param => format!("\x1b[13;{param}~").into_bytes(),
            });
        }
        Key::Named(_) | Key::Dead(_) => return None,
        _ if chord => {
            let base = match &event.unmodified {
                Key::Character(c) => single_char(c).filter(|c| !is_hangul(*c)),
                _ => None,
            };
            // The key without Shift: `a` for Ctrl+Shift+A.
            let ch = base.or_else(|| us_base_char(event.physical))?;
            u32::from(ch.to_lowercase().next()?)
        }
        _ => return None,
    };
    Some(match modifier_param(mods) {
        1 => format!("\x1b[{code}u").into_bytes(),
        param => format!("\x1b[{code};{param}u").into_bytes(),
    })
}

fn encode_app_keypad(event: &KeyInput, mods: ModifiersState, modes: &Modes) -> Option<Vec<u8>> {
    if !modes.app_keypad
        || event.num_lock
        || event.location != KeyLocation::Numpad
        || !mods.is_empty()
    {
        return None;
    }
    let code = match &event.logical {
        Key::Named(NamedKey::Enter) => 'M',
        Key::Character(c) => match c.as_str() {
            "*" => 'j',
            "+" => 'k',
            "," => 'l',
            "-" => 'm',
            "." => 'n',
            "/" => 'o',
            digit => {
                let digit = digit.parse::<u8>().ok().filter(|d| *d <= 9)?;
                char::from(b'p' + digit)
            }
        },
        _ => return None,
    };
    Some(format!("\x1bO{code}").into_bytes())
}

/// The xterm modifier parameter; 1 means no modifiers.
fn modifier_param(mods: ModifiersState) -> u8 {
    1 + u8::from(mods.shift_key()) + 2 * u8::from(mods.alt_key()) + 4 * u8::from(mods.control_key())
}

fn with_alt(mods: ModifiersState, bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len() + 1);
    if mods.alt_key() {
        out.push(0x1b);
    }
    out.extend_from_slice(bytes);
    out
}

/// What Shift+Enter sends if the user fixed it, whatever the program supports.
pub fn shift_enter(event: &KeyInput, mods: ModifiersState, choice: ShiftEnter) -> Option<Vec<u8>> {
    if event.logical != Key::Named(NamedKey::Enter) || mods != ModifiersState::SHIFT {
        return None;
    }
    match choice {
        ShiftEnter::Auto => None,
        ShiftEnter::Newline => Some(b"\x1b\r".to_vec()),
        ShiftEnter::Enter => Some(b"\r".to_vec()),
    }
}

fn encode_named(key: NamedKey, mods: ModifiersState, modes: &Modes) -> Option<Vec<u8>> {
    let param = modifier_param(mods);
    // CSI <letter>, or SS3 <letter> in application cursor mode.
    let cursor = |letter: char| {
        let seq = if param > 1 {
            format!("\x1b[1;{param}{letter}")
        } else if modes.app_cursor {
            format!("\x1bO{letter}")
        } else {
            format!("\x1b[{letter}")
        };
        Some(seq.into_bytes())
    };
    let pf = |letter: char| {
        let seq = if param > 1 {
            format!("\x1b[1;{param}{letter}")
        } else {
            format!("\x1bO{letter}")
        };
        Some(seq.into_bytes())
    };
    let tilde = |number: u8| {
        let seq = if param > 1 {
            format!("\x1b[{number};{param}~")
        } else {
            format!("\x1b[{number}~")
        };
        Some(seq.into_bytes())
    };

    match key {
        // Shift+Enter is a line break: sent as Alt+Enter, which shells and Claude Code
        // understand. Full-screen programs such as vim would take the escape as a key;
        // those that tell the two apart use the kitty protocol, handled above.
        NamedKey::Enter if mods == ModifiersState::SHIFT && !modes.alt_screen => {
            Some(b"\x1b\r".to_vec())
        }
        NamedKey::Enter => Some(with_alt(mods, b"\r")),
        NamedKey::Escape => Some(with_alt(mods, b"\x1b")),
        NamedKey::Backspace => {
            let byte = if mods.control_key() { 0x08 } else { 0x7f };
            Some(with_alt(mods, &[byte]))
        }
        NamedKey::Tab if mods.shift_key() => Some(with_alt(mods, b"\x1b[Z")),
        NamedKey::Tab => Some(with_alt(mods, b"\t")),
        NamedKey::Space => {
            let byte = if mods.control_key() { 0 } else { b' ' };
            Some(with_alt(mods, &[byte]))
        }
        NamedKey::ArrowUp => cursor('A'),
        NamedKey::ArrowDown => cursor('B'),
        NamedKey::ArrowRight => cursor('C'),
        NamedKey::ArrowLeft => cursor('D'),
        // Keypad 5 with NumLock off.
        NamedKey::Clear => cursor('E'),
        NamedKey::End => cursor('F'),
        NamedKey::Home => cursor('H'),
        NamedKey::Insert => tilde(2),
        NamedKey::Delete => tilde(3),
        NamedKey::PageUp => tilde(5),
        NamedKey::PageDown => tilde(6),
        NamedKey::F1 => pf('P'),
        NamedKey::F2 => pf('Q'),
        NamedKey::F3 => pf('R'),
        NamedKey::F4 => pf('S'),
        NamedKey::F5 => tilde(15),
        NamedKey::F6 => tilde(17),
        NamedKey::F7 => tilde(18),
        NamedKey::F8 => tilde(19),
        NamedKey::F9 => tilde(20),
        NamedKey::F10 => tilde(21),
        NamedKey::F11 => tilde(23),
        NamedKey::F12 => tilde(24),
        NamedKey::F13 => tilde(25),
        NamedKey::F14 => tilde(26),
        NamedKey::F15 => tilde(28),
        NamedKey::F16 => tilde(29),
        NamedKey::F17 => tilde(31),
        NamedKey::F18 => tilde(32),
        NamedKey::F19 => tilde(33),
        NamedKey::F20 => tilde(34),
        _ => None,
    }
}

fn encode_character(event: &KeyInput, mods: ModifiersState) -> Option<Vec<u8>> {
    if !mods.control_key() && !mods.alt_key() {
        // `text` includes composed dead keys, which `logical` may not.
        return match printable(event.text.as_deref()) {
            Some(text) => Some(text.as_bytes().to_vec()),
            None => match &event.logical {
                Key::Character(c) => printable(Some(c)).map(|c| c.as_bytes().to_vec()),
                _ => None,
            },
        };
    }

    let ascii = |key: &Key| match key {
        Key::Character(c) => single_char(c).filter(char::is_ascii),
        _ => None,
    };
    // Non-Latin layouts and an active Korean IME report no ASCII letter; use the key's
    // US position so Ctrl+C is still Ctrl+C.
    let ch = ascii(&event.logical)
        .or_else(|| ascii(&event.unmodified))
        .or_else(|| us_char(event.physical, mods.shift_key()));

    if mods.control_key() {
        let mut buf = [0; 4];
        let ch = ch?;
        return Some(match control_byte(ch) {
            Some(byte) => with_alt(mods, &[byte]),
            None => with_alt(mods, ch.encode_utf8(&mut buf).as_bytes()),
        });
    }

    // Alt only. Keep non-ASCII letters such as `é`, but not Hangul from an IME.
    if let Key::Character(c) = &event.logical
        && single_char(c).is_some_and(|c| !c.is_ascii() && !is_hangul(c))
    {
        return Some(with_alt(mods, c.as_bytes()));
    }
    let mut buf = [0; 4];
    Some(with_alt(mods, ch?.encode_utf8(&mut buf).as_bytes()))
}

fn single_char(text: &str) -> Option<char> {
    let mut chars = text.chars();
    let first = chars.next()?;
    chars.next().is_none().then_some(first)
}

fn is_hangul(c: char) -> bool {
    matches!(c, '\u{1100}'..='\u{11ff}' | '\u{3130}'..='\u{318f}' | '\u{ac00}'..='\u{d7a3}')
}

fn control_byte(ch: char) -> Option<u8> {
    Some(match ch.to_ascii_lowercase() {
        c @ 'a'..='z' => c as u8 & 0x1f,
        '@' | '`' | '2' | ' ' => 0x00,
        '[' | '{' | '3' => 0x1b,
        '\\' | '|' | '4' => 0x1c,
        ']' | '}' | '5' => 0x1d,
        '^' | '~' | '6' => 0x1e,
        '_' | '/' | '7' => 0x1f,
        '?' | '8' => 0x7f,
        _ => return None,
    })
}

/// The unshifted character at a key position on a US keyboard.
pub(crate) fn us_base_char(key: PhysicalKey) -> Option<char> {
    let PhysicalKey::Code(code) = key else {
        return None;
    };
    Some(match code {
        KeyCode::KeyA => 'a',
        KeyCode::KeyB => 'b',
        KeyCode::KeyC => 'c',
        KeyCode::KeyD => 'd',
        KeyCode::KeyE => 'e',
        KeyCode::KeyF => 'f',
        KeyCode::KeyG => 'g',
        KeyCode::KeyH => 'h',
        KeyCode::KeyI => 'i',
        KeyCode::KeyJ => 'j',
        KeyCode::KeyK => 'k',
        KeyCode::KeyL => 'l',
        KeyCode::KeyM => 'm',
        KeyCode::KeyN => 'n',
        KeyCode::KeyO => 'o',
        KeyCode::KeyP => 'p',
        KeyCode::KeyQ => 'q',
        KeyCode::KeyR => 'r',
        KeyCode::KeyS => 's',
        KeyCode::KeyT => 't',
        KeyCode::KeyU => 'u',
        KeyCode::KeyV => 'v',
        KeyCode::KeyW => 'w',
        KeyCode::KeyX => 'x',
        KeyCode::KeyY => 'y',
        KeyCode::KeyZ => 'z',
        KeyCode::Digit0 => '0',
        KeyCode::Digit1 => '1',
        KeyCode::Digit2 => '2',
        KeyCode::Digit3 => '3',
        KeyCode::Digit4 => '4',
        KeyCode::Digit5 => '5',
        KeyCode::Digit6 => '6',
        KeyCode::Digit7 => '7',
        KeyCode::Digit8 => '8',
        KeyCode::Digit9 => '9',
        KeyCode::Backquote => '`',
        KeyCode::Minus => '-',
        KeyCode::Equal => '=',
        KeyCode::BracketLeft => '[',
        KeyCode::BracketRight => ']',
        KeyCode::Backslash => '\\',
        KeyCode::Semicolon => ';',
        KeyCode::Quote => '\'',
        KeyCode::Comma => ',',
        KeyCode::Period => '.',
        KeyCode::Slash => '/',
        _ => return None,
    })
}

/// Unshifted and shifted symbols of a US keyboard, position by position.
const US_SYMBOLS: (&str, &str) = ("`1234567890-=[]\\;',./", "~!@#$%^&*()_+{}|:\"<>?");

pub(crate) fn us_shift(base: char) -> char {
    match US_SYMBOLS.0.chars().position(|c| c == base) {
        Some(i) => US_SYMBOLS.1.chars().nth(i).unwrap_or(base),
        None => base.to_ascii_uppercase(),
    }
}

/// The key that types `ch` with Shift on a US keyboard, for symbols only.
pub(crate) fn us_unshift(ch: char) -> Option<char> {
    let i = US_SYMBOLS.1.chars().position(|c| c == ch)?;
    US_SYMBOLS.0.chars().nth(i)
}

fn us_char(key: PhysicalKey, shift: bool) -> Option<char> {
    let base = us_base_char(key)?;
    Some(if shift { us_shift(base) } else { base })
}

/// Whether the running program asked for mouse events.
///
/// Users expect Shift to bypass this and select text. Decide that when a button goes
/// down and keep the decision until it is released.
pub fn mouse_reporting(modes: &Modes) -> bool {
    modes.mouse_click || modes.mouse_drag || modes.mouse_motion
}

/// Encodes a mouse event at a zero-based cell. `None` means the UI may use the event.
///
/// On the alternate screen without mouse reporting, vertical wheel steps become arrow
/// keys if the program enabled alternate scroll.
pub fn encode_mouse(
    ev: MouseInput,
    at: ViewPoint,
    mods: ModifiersState,
    modes: &Modes,
) -> Option<Vec<u8>> {
    if !mouse_reporting(modes) {
        return match ev {
            MouseInput::Wheel(steps)
                if steps != 0 && modes.alt_screen && modes.alternate_scroll =>
            {
                let intro = if modes.app_cursor { 'O' } else { '[' };
                let letter = if steps > 0 { 'A' } else { 'B' };
                Some(
                    format!("\x1b{intro}{letter}")
                        .into_bytes()
                        .repeat(wheel_count(steps)),
                )
            }
            _ => None,
        };
    }

    let button_code = |button| match button {
        MouseButton::Left => 0u8,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
    };
    let (code, count) = match ev {
        MouseInput::Press(button) => (button_code(button), 1),
        MouseInput::Release(button) if modes.mouse_sgr => (button_code(button), 1),
        // Legacy reports do not say which button was released.
        MouseInput::Release(_) => (3, 1),
        MouseInput::Move(Some(button)) if modes.mouse_drag || modes.mouse_motion => {
            (32 + button_code(button), 1)
        }
        MouseInput::Move(None) if modes.mouse_motion => (32 + 3, 1),
        MouseInput::Move(_) | MouseInput::Wheel(0) | MouseInput::WheelHorizontal(0) => return None,
        MouseInput::Wheel(steps) => (if steps > 0 { 64 } else { 65 }, wheel_count(steps)),
        MouseInput::WheelHorizontal(steps) => (if steps < 0 { 66 } else { 67 }, wheel_count(steps)),
    };
    let code = code
        + 4 * u8::from(mods.shift_key())
        + 8 * u8::from(mods.alt_key())
        + 16 * u8::from(mods.control_key());

    let (col, row) = (u32::from(at.col) + 1, u32::from(at.row) + 1);
    let report = if modes.mouse_sgr {
        let end = if matches!(ev, MouseInput::Release(_)) {
            'm'
        } else {
            'M'
        };
        format!("\x1b[<{code};{col};{row}{end}").into_bytes()
    } else {
        // Legacy coordinates are one byte each; positions past 223 cannot be sent.
        let byte = |n: u32| u8::try_from(n + 32).ok();
        vec![0x1b, b'[', b'M', code + 32, byte(col)?, byte(row)?]
    };
    Some(report.repeat(count))
}

fn wheel_count(steps: i32) -> usize {
    steps.unsigned_abs().min(MAX_WHEEL_STEPS) as usize
}

/// Reports a window focus change if the program asked for it.
pub fn encode_focus(focused: bool, modes: &Modes) -> Option<Vec<u8>> {
    modes.focus_events.then(|| {
        if focused {
            b"\x1b[I".to_vec()
        } else {
            b"\x1b[O".to_vec()
        }
    })
}

/// Encodes pasted text. Line breaks become CR, as if typed. Bracketed paste markers and
/// control characters are removed so the text cannot end the paste or act as key presses.
pub fn encode_paste(text: &str, modes: &Modes) -> Vec<u8> {
    let text = strip_paste_markers(text);
    let mut body = String::with_capacity(text.len() + 12);
    if modes.bracketed_paste {
        body.push_str("\x1b[200~");
    }
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                chars.next_if_eq(&'\n');
                body.push('\r');
            }
            '\n' => body.push('\r'),
            '\t' => body.push('\t'),
            c if c.is_control() => {}
            c => body.push(c),
        }
    }
    if modes.bracketed_paste {
        body.push_str("\x1b[201~");
    }
    body.into_bytes()
}

/// Removes paste markers, including ones that only form once another is removed.
fn strip_paste_markers(text: &str) -> String {
    const MARKERS: [&str; 4] = ["\x1b[200~", "\x1b[201~", "\u{9b}200~", "\u{9b}201~"];
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        out.push(c);
        if c == '~'
            && let Some(marker) = MARKERS.iter().find(|m| out.ends_with(**m))
        {
            out.truncate(out.len() - marker.len());
        }
    }
    out
}

/// Whether pasting `text` deserves a warning: it could run commands (line breaks), hides
/// control characters, or is very large.
pub fn paste_needs_confirm(text: &str) -> bool {
    text.len() > LARGE_PASTE_BYTES || text.chars().any(|c| c.is_control() && c != '\t')
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::{NativeKey, SmolStr};

    const NONE: ModifiersState = ModifiersState::empty();
    const SHIFT: ModifiersState = ModifiersState::SHIFT;
    const CTRL: ModifiersState = ModifiersState::CONTROL;
    const ALT: ModifiersState = ModifiersState::ALT;

    fn ch(c: &str) -> Key {
        Key::Character(SmolStr::new(c))
    }

    fn char_key(c: &str, code: KeyCode) -> KeyInput {
        KeyInput::press(ch(c), code)
    }

    fn enc(key: &KeyInput, mods: ModifiersState, modes: &Modes) -> Option<String> {
        encode_key(key, mods, modes).map(|b| String::from_utf8(b).unwrap())
    }

    fn named(key: NamedKey, mods: ModifiersState, modes: &Modes) -> Option<String> {
        enc(&KeyInput::press(Key::Named(key), KeyCode::F35), mods, modes)
    }

    #[test]
    fn cursor_keys_follow_mode_and_modifiers() {
        let normal = Modes::default();
        let app = Modes {
            app_cursor: true,
            ..normal
        };
        assert_eq!(named(NamedKey::ArrowUp, NONE, &normal).unwrap(), "\x1b[A");
        assert_eq!(named(NamedKey::ArrowUp, NONE, &app).unwrap(), "\x1bOA");
        assert_eq!(named(NamedKey::Home, NONE, &app).unwrap(), "\x1bOH");
        for modes in [normal, app] {
            let all = SHIFT | CTRL | ALT;
            assert_eq!(
                named(NamedKey::ArrowLeft, CTRL, &modes).unwrap(),
                "\x1b[1;5D"
            );
            assert_eq!(named(NamedKey::End, SHIFT, &modes).unwrap(), "\x1b[1;2F");
            assert_eq!(
                named(NamedKey::ArrowDown, all, &modes).unwrap(),
                "\x1b[1;8B"
            );
        }
    }

    #[test]
    fn function_and_editing_keys() {
        let m = Modes::default();
        assert_eq!(named(NamedKey::F1, NONE, &m).unwrap(), "\x1bOP");
        assert_eq!(named(NamedKey::F4, ALT, &m).unwrap(), "\x1b[1;3S");
        assert_eq!(named(NamedKey::F5, NONE, &m).unwrap(), "\x1b[15~");
        assert_eq!(
            named(NamedKey::F12, CTRL | SHIFT, &m).unwrap(),
            "\x1b[24;6~"
        );
        assert_eq!(named(NamedKey::Delete, NONE, &m).unwrap(), "\x1b[3~");
        assert_eq!(named(NamedKey::PageUp, SHIFT, &m).unwrap(), "\x1b[5;2~");
        assert_eq!(named(NamedKey::Enter, NONE, &m).unwrap(), "\r");
        assert_eq!(named(NamedKey::Enter, ALT, &m).unwrap(), "\x1b\r");
        assert_eq!(named(NamedKey::Enter, SHIFT, &m).unwrap(), "\x1b\r");
        let full_screen = Modes {
            alt_screen: true,
            ..m
        };
        assert_eq!(named(NamedKey::Enter, SHIFT, &full_screen).unwrap(), "\r");
        assert_eq!(named(NamedKey::Tab, SHIFT, &m).unwrap(), "\x1b[Z");
        assert_eq!(named(NamedKey::Backspace, NONE, &m).unwrap(), "\x7f");
        assert_eq!(named(NamedKey::Backspace, CTRL, &m).unwrap(), "\x08");
        assert_eq!(named(NamedKey::Backspace, ALT, &m).unwrap(), "\x1b\x7f");
        assert_eq!(named(NamedKey::Space, CTRL, &m).unwrap(), "\0");
        assert_eq!(named(NamedKey::Escape, NONE, &m).unwrap(), "\x1b");
    }

    #[test]
    fn kitty_protocol_tells_ambiguous_keys_apart() {
        for alt_screen in [false, true] {
            let m = Modes {
                disambiguate_keys: true,
                alt_screen,
                ..Modes::default()
            };
            for (key, mods, want) in [
                (NamedKey::Enter, SHIFT, "\x1b[13;2u"),
                (NamedKey::Enter, CTRL, "\x1b[13;5u"),
                (NamedKey::Enter, NONE, "\r"),
                (NamedKey::Tab, NONE, "\t"),
                (NamedKey::Tab, SHIFT, "\x1b[9;2u"),
                (NamedKey::Backspace, NONE, "\x7f"),
                (NamedKey::Backspace, ALT, "\x1b[127;3u"),
                (NamedKey::Escape, NONE, "\x1b[27u"),
                (NamedKey::Space, CTRL, "\x1b[32;5u"),
                (NamedKey::ArrowUp, CTRL, "\x1b[1;5A"),
                (NamedKey::F3, NONE, "\x1b[13~"),
            ] {
                assert_eq!(named(key, mods, &m).unwrap(), want);
            }
            let c = char_key("c", KeyCode::KeyC);
            assert_eq!(enc(&c, NONE, &m).unwrap(), "c");
            assert_eq!(enc(&c, CTRL, &m).unwrap(), "\x1b[99;5u");
            assert_eq!(enc(&c, ALT, &m).unwrap(), "\x1b[99;3u");
            let upper = char_key("C", KeyCode::KeyC);
            assert_eq!(enc(&upper, SHIFT, &m).unwrap(), "C");
            assert_eq!(enc(&upper, CTRL | SHIFT, &m).unwrap(), "\x1b[99;6u");
            // With the Korean IME on.
            let jamo = char_key("ㅊ", KeyCode::KeyC);
            assert_eq!(enc(&jamo, CTRL, &m).unwrap(), "\x1b[99;5u");
            assert_eq!(enc(&char_key("한", KeyCode::KeyG), NONE, &m).unwrap(), "한");
            let mut at = char_key("@", KeyCode::KeyQ);
            at.unmodified = ch("q");
            assert_eq!(enc(&at, CTRL | ALT, &m).unwrap(), "@");
        }
    }

    #[test]
    fn shift_enter_can_be_fixed() {
        let enter = KeyInput::press(Key::Named(NamedKey::Enter), KeyCode::Enter);
        let send = |choice, mods| shift_enter(&enter, mods, choice);
        assert_eq!(send(ShiftEnter::Newline, SHIFT).unwrap(), b"\x1b\r");
        assert_eq!(send(ShiftEnter::Enter, SHIFT).unwrap(), b"\r");
        assert_eq!(send(ShiftEnter::Auto, SHIFT), None);
        assert_eq!(send(ShiftEnter::Newline, NONE), None);
    }

    #[test]
    fn keys_that_send_nothing() {
        let m = Modes::default();
        for key in [
            NamedKey::Shift,
            NamedKey::HangulMode,
            NamedKey::Process,
            NamedKey::AltGraph,
        ] {
            assert_eq!(named(key, NONE, &m), None);
        }
        let mut a = char_key("a", KeyCode::KeyA);
        assert_eq!(enc(&a, ModifiersState::SUPER, &m), None);
        a.pressed = false;
        assert_eq!(enc(&a, NONE, &m), None);
        let mut dead = KeyInput::press(Key::Dead(Some('^')), KeyCode::BracketLeft);
        dead.text = None;
        assert_eq!(enc(&dead, NONE, &m), None);
    }

    #[test]
    fn text_and_control_characters() {
        let m = Modes::default();
        assert_eq!(enc(&char_key("한", KeyCode::KeyG), NONE, &m).unwrap(), "한");
        assert_eq!(enc(&char_key("A", KeyCode::KeyA), SHIFT, &m).unwrap(), "A");
        assert_eq!(
            enc(&char_key("c", KeyCode::KeyC), CTRL, &m).unwrap(),
            "\x03"
        );
        assert_eq!(
            enc(&char_key("C", KeyCode::KeyC), CTRL | SHIFT, &m).unwrap(),
            "\x03"
        );
        assert_eq!(
            enc(&char_key("c", KeyCode::KeyC), CTRL | ALT, &m).unwrap(),
            "\x1b\x03"
        );
        assert_eq!(
            enc(&char_key("[", KeyCode::BracketLeft), CTRL, &m).unwrap(),
            "\x1b"
        );
        assert_eq!(
            enc(&char_key("\\", KeyCode::Backslash), CTRL, &m).unwrap(),
            "\x1c"
        );
        assert_eq!(
            enc(&char_key("/", KeyCode::Slash), CTRL, &m).unwrap(),
            "\x1f"
        );
        assert_eq!(
            enc(&char_key("@", KeyCode::Digit2), CTRL | SHIFT, &m).unwrap(),
            "\0"
        );
        assert_eq!(enc(&char_key("1", KeyCode::Digit1), CTRL, &m).unwrap(), "1");
        assert_eq!(
            enc(&char_key("b", KeyCode::KeyB), ALT, &m).unwrap(),
            "\x1bb"
        );
        assert_eq!(
            enc(&char_key("B", KeyCode::KeyB), ALT | SHIFT, &m).unwrap(),
            "\x1bB"
        );
        assert_eq!(
            enc(&char_key("é", KeyCode::Digit2), ALT, &m).unwrap(),
            "\x1bé"
        );
    }

    #[test]
    fn composed_dead_key_text_is_sent_whole() {
        let mut key = char_key("x", KeyCode::KeyX);
        key.text = Some("´x".into());
        assert_eq!(enc(&key, NONE, &Modes::default()).unwrap(), "´x");
    }

    #[test]
    fn control_works_without_a_latin_character() {
        let m = Modes::default();
        assert_eq!(
            enc(&char_key("ㅊ", KeyCode::KeyC), CTRL, &m).unwrap(),
            "\x03"
        );
        assert_eq!(
            enc(&char_key("ㅠ", KeyCode::KeyB), ALT, &m).unwrap(),
            "\x1bb"
        );
        // Ctrl+Alt+letter on a US layout: winit identifies only the unmodified key.
        let mut key = char_key("a", KeyCode::KeyA);
        key.logical = Key::Unidentified(NativeKey::Windows(0x41));
        key.text = None;
        assert_eq!(enc(&key, CTRL | ALT, &m).unwrap(), "\x1b\x01");
    }

    #[test]
    fn altgr_text_is_not_ctrl_alt() {
        let m = Modes::default();
        let mut key = char_key("@", KeyCode::KeyQ);
        key.unmodified = ch("q");
        assert!(is_altgr_text(&key, CTRL | ALT));
        assert_eq!(enc(&key, CTRL | ALT, &m).unwrap(), "@");
        // winit removes both modifiers when it recognizes AltGr itself.
        assert_eq!(enc(&key, NONE, &m).unwrap(), "@");

        let plain = char_key("q", KeyCode::KeyQ);
        assert!(!is_altgr_text(&plain, CTRL | ALT));
        assert_eq!(enc(&plain, CTRL | ALT, &m).unwrap(), "\x1b\x11");
    }

    #[test]
    fn application_keypad_needs_num_lock_off() {
        let app = Modes {
            app_keypad: true,
            ..Modes::default()
        };
        let mut plus = char_key("+", KeyCode::NumpadAdd);
        plus.location = KeyLocation::Numpad;
        assert_eq!(enc(&plus, NONE, &app).unwrap(), "+");
        plus.num_lock = false;
        assert_eq!(enc(&plus, NONE, &app).unwrap(), "\x1bOk");
        assert_eq!(enc(&plus, NONE, &Modes::default()).unwrap(), "+");

        let mut enter = KeyInput::press(Key::Named(NamedKey::Enter), KeyCode::NumpadEnter);
        enter.location = KeyLocation::Numpad;
        assert_eq!(enc(&enter, NONE, &app).unwrap(), "\r");
        enter.num_lock = false;
        assert_eq!(enc(&enter, NONE, &app).unwrap(), "\x1bOM");
        enter.location = KeyLocation::Standard;
        assert_eq!(enc(&enter, NONE, &app).unwrap(), "\r");

        let mut seven = char_key("7", KeyCode::Numpad7);
        seven.location = KeyLocation::Numpad;
        seven.num_lock = false;
        assert_eq!(enc(&seven, NONE, &app).unwrap(), "\x1bOw");
    }

    const AT: ViewPoint = ViewPoint { col: 4, row: 9 };

    fn mouse(ev: MouseInput, mods: ModifiersState, modes: &Modes) -> Option<String> {
        encode_mouse(ev, AT, mods, modes).map(|b| String::from_utf8(b).unwrap())
    }

    #[test]
    fn sgr_mouse() {
        let click = Modes {
            mouse_click: true,
            mouse_sgr: true,
            ..Modes::default()
        };
        let left = MouseButton::Left;
        assert_eq!(
            mouse(MouseInput::Press(left), NONE, &click).unwrap(),
            "\x1b[<0;5;10M"
        );
        assert_eq!(
            mouse(MouseInput::Release(MouseButton::Right), NONE, &click).unwrap(),
            "\x1b[<2;5;10m"
        );
        assert_eq!(
            mouse(MouseInput::Press(left), CTRL | ALT, &click).unwrap(),
            "\x1b[<24;5;10M"
        );
        assert_eq!(mouse(MouseInput::Move(Some(left)), NONE, &click), None);
        assert_eq!(
            mouse(MouseInput::Wheel(-2), NONE, &click).unwrap(),
            "\x1b[<65;5;10M\x1b[<65;5;10M"
        );
        assert_eq!(
            mouse(MouseInput::WheelHorizontal(1), NONE, &click).unwrap(),
            "\x1b[<67;5;10M"
        );

        let drag = Modes {
            mouse_click: false,
            mouse_drag: true,
            ..click
        };
        assert_eq!(
            mouse(MouseInput::Press(left), NONE, &drag).unwrap(),
            "\x1b[<0;5;10M"
        );
        assert_eq!(
            mouse(MouseInput::Move(Some(left)), NONE, &drag).unwrap(),
            "\x1b[<32;5;10M"
        );
        assert_eq!(mouse(MouseInput::Move(None), NONE, &drag), None);

        let motion = Modes {
            mouse_motion: true,
            ..drag
        };
        assert_eq!(
            mouse(MouseInput::Move(None), NONE, &motion).unwrap(),
            "\x1b[<35;5;10M"
        );
    }

    #[test]
    fn legacy_mouse_and_its_limits() {
        let modes = Modes {
            mouse_click: true,
            ..Modes::default()
        };
        let press = MouseInput::Press(MouseButton::Left);
        assert_eq!(mouse(press, NONE, &modes).unwrap(), "\x1b[M %*");
        let release = MouseInput::Release(MouseButton::Left);
        assert_eq!(mouse(release, NONE, &modes).unwrap(), "\x1b[M#%*");
        let edge = ViewPoint { col: 222, row: 0 };
        assert_eq!(
            encode_mouse(press, edge, NONE, &modes).unwrap(),
            b"\x1b[M \xff!"
        );
        let beyond = ViewPoint { col: 223, row: 0 };
        assert_eq!(encode_mouse(press, beyond, NONE, &modes), None);
    }

    #[test]
    fn wheel_without_reporting() {
        let modes = Modes {
            alt_screen: true,
            alternate_scroll: true,
            ..Modes::default()
        };
        assert_eq!(
            mouse(MouseInput::Wheel(2), NONE, &modes).unwrap(),
            "\x1b[A\x1b[A"
        );
        let app = Modes {
            app_cursor: true,
            ..modes
        };
        assert_eq!(mouse(MouseInput::Wheel(-1), NONE, &app).unwrap(), "\x1bOB");
        let main = Modes {
            alt_screen: false,
            ..modes
        };
        assert_eq!(mouse(MouseInput::Wheel(1), NONE, &main), None);
        assert_eq!(
            mouse(MouseInput::Press(MouseButton::Left), NONE, &modes),
            None
        );
        let huge = encode_mouse(MouseInput::Wheel(i32::MIN), AT, NONE, &modes).unwrap();
        assert_eq!(huge.len(), 3 * MAX_WHEEL_STEPS as usize);
    }

    #[test]
    fn focus_reports() {
        let on = Modes {
            focus_events: true,
            ..Modes::default()
        };
        assert_eq!(encode_focus(true, &on).unwrap(), b"\x1b[I");
        assert_eq!(encode_focus(false, &on).unwrap(), b"\x1b[O");
        assert_eq!(encode_focus(true, &Modes::default()), None);
    }

    #[test]
    fn paste_encoding() {
        let plain = Modes::default();
        let bracketed = Modes {
            bracketed_paste: true,
            ..plain
        };
        assert_eq!(encode_paste("a\r\nb\nc\td", &plain), b"a\rb\rc\td");
        assert_eq!(
            encode_paste("가", &bracketed),
            "\x1b[200~가\x1b[201~".as_bytes()
        );
        for evil in [
            "x\x1b[201~y",
            "x\x1b[20\x1b[201~1~y",
            "x\u{9b}201~y",
            "x\x1b[\x1b[200~201~y",
            "x\x03\x1by",
        ] {
            let out = String::from_utf8(encode_paste(evil, &bracketed)).unwrap();
            assert_eq!(out, "\x1b[200~xy\x1b[201~", "{evil:?}");
        }
    }

    #[test]
    fn paste_confirmation() {
        assert!(!paste_needs_confirm("git status\t한글"));
        assert!(paste_needs_confirm("rm -rf x\n"));
        assert!(paste_needs_confirm("a\rb"));
        assert!(paste_needs_confirm("a\x1b[31m"));
        assert!(paste_needs_confirm(&"a".repeat(LARGE_PASTE_BYTES + 1)));
    }
}
