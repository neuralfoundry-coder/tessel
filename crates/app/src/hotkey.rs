//! A system-wide hotkey, delivered on its own message-loop thread.

use std::sync::mpsc;
use std::thread::{self, JoinHandle};

use anyhow::{Context, anyhow, bail};
use windows_sys::Win32::Foundation::{ERROR_HOTKEY_ALREADY_REGISTERED, GetLastError};
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_HOTKEY, WM_QUIT,
};
use winit::keyboard::NamedKey;

use crate::keymap::{Chord, ChordKey, parse_chord};

const HOTKEY_ID: i32 = 1;

/// Keeps the hotkey registered until dropped.
#[derive(Debug)]
pub struct HotkeyGuard {
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Drop for HotkeyGuard {
    fn drop(&mut self) {
        // SAFETY: posting a message has no memory-safety preconditions. The thread's queue
        // exists because `register` waited for it, and its id stays valid until joined.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(thread) = self.thread.take()
            // Joining itself would deadlock if the callback drops the guard.
            && thread.thread().id() != thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

/// Registers a global hotkey such as `` ctrl+` ``. `on_press` runs on the hotkey thread
/// and should only hand the event to the UI thread. Dropping the guard waits for a running
/// callback, so the callback must not wait for the thread that drops the guard.
pub fn register(spec: &str, on_press: impl Fn() + Send + 'static) -> anyhow::Result<HotkeyGuard> {
    let chord = parse_chord(spec).map_err(|e| anyhow!("핫키 설정이 잘못되었습니다. {e}"))?;
    let (mods, vk) = native_chord(chord)
        .with_context(|| format!("{chord}은(는) 전역 핫키로 쓸 수 없는 키입니다"))?;

    let (ready_tx, ready_rx) = mpsc::channel();
    let thread = thread::Builder::new()
        .name("hotkey".into())
        .spawn(move || run(mods, vk, &ready_tx, on_press))
        .context("핫키 스레드를 시작하지 못했습니다")?;

    match ready_rx.recv() {
        Ok(Ok(thread_id)) => Ok(HotkeyGuard {
            thread_id,
            thread: Some(thread),
        }),
        Ok(Err(ERROR_HOTKEY_ALREADY_REGISTERED)) => bail!(
            "{chord} 핫키를 다른 프로그램이 이미 쓰고 있습니다. 설정 파일의 `hotkey`를 다른 키로 바꾸세요"
        ),
        Ok(Err(code)) => Err(std::io::Error::from_raw_os_error(code as i32))
            .with_context(|| format!("{chord} 핫키를 등록하지 못했습니다")),
        Err(_) => bail!("{chord} 핫키 스레드가 예기치 않게 끝났습니다"),
    }
}

fn run(mods: u32, vk: u32, ready: &mpsc::Sender<Result<u32, u32>>, on_press: impl Fn()) {
    let mut msg = MSG::default();
    // SAFETY: `msg` outlives every call that writes to it, and a null window handle means
    // "this thread". Hotkeys belong to the thread, which registers and unregisters here.
    unsafe {
        // Creates the message queue so that WM_QUIT can be posted to it.
        PeekMessageW(&mut msg, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
        if kb::RegisterHotKey(std::ptr::null_mut(), HOTKEY_ID, mods, vk) == 0 {
            let _ = ready.send(Err(GetLastError()));
            return;
        }
        let _ = ready.send(Ok(GetCurrentThreadId()));
        // Returns 0 on WM_QUIT and -1 on error.
        while GetMessageW(&mut msg, std::ptr::null_mut(), 0, 0) > 0 {
            if msg.message == WM_HOTKEY {
                on_press();
            }
        }
        kb::UnregisterHotKey(std::ptr::null_mut(), HOTKEY_ID);
    }
}

fn native_chord(chord: Chord) -> Option<(u32, u32)> {
    let mut mods = kb::MOD_NOREPEAT;
    for (held, flag) in [
        (chord.mods.control_key(), kb::MOD_CONTROL),
        (chord.mods.alt_key(), kb::MOD_ALT),
        (chord.mods.shift_key(), kb::MOD_SHIFT),
        (chord.mods.super_key(), kb::MOD_WIN),
    ] {
        if held {
            mods |= flag;
        }
    }
    let vk = match chord.key {
        // Virtual-key codes of letters and digits are their ASCII codes.
        ChordKey::Char(c) if c.is_ascii_alphanumeric() => c.to_ascii_uppercase() as u16,
        ChordKey::Char(c) => match c {
            '`' => kb::VK_OEM_3,
            '-' => kb::VK_OEM_MINUS,
            '=' => kb::VK_OEM_PLUS,
            '[' => kb::VK_OEM_4,
            ']' => kb::VK_OEM_6,
            '\\' => kb::VK_OEM_5,
            ';' => kb::VK_OEM_1,
            '\'' => kb::VK_OEM_7,
            ',' => kb::VK_OEM_COMMA,
            '.' => kb::VK_OEM_PERIOD,
            '/' => kb::VK_OEM_2,
            _ => return None,
        },
        ChordKey::Named(key) => match key {
            NamedKey::ArrowUp => kb::VK_UP,
            NamedKey::ArrowDown => kb::VK_DOWN,
            NamedKey::ArrowLeft => kb::VK_LEFT,
            NamedKey::ArrowRight => kb::VK_RIGHT,
            NamedKey::Home => kb::VK_HOME,
            NamedKey::End => kb::VK_END,
            NamedKey::PageUp => kb::VK_PRIOR,
            NamedKey::PageDown => kb::VK_NEXT,
            NamedKey::Insert => kb::VK_INSERT,
            NamedKey::Delete => kb::VK_DELETE,
            NamedKey::Backspace => kb::VK_BACK,
            NamedKey::Tab => kb::VK_TAB,
            NamedKey::Enter => kb::VK_RETURN,
            NamedKey::Escape => kb::VK_ESCAPE,
            NamedKey::Space => kb::VK_SPACE,
            NamedKey::F1 => kb::VK_F1,
            NamedKey::F2 => kb::VK_F2,
            NamedKey::F3 => kb::VK_F3,
            NamedKey::F4 => kb::VK_F4,
            NamedKey::F5 => kb::VK_F5,
            NamedKey::F6 => kb::VK_F6,
            NamedKey::F7 => kb::VK_F7,
            NamedKey::F8 => kb::VK_F8,
            NamedKey::F9 => kb::VK_F9,
            NamedKey::F10 => kb::VK_F10,
            NamedKey::F11 => kb::VK_F11,
            NamedKey::F12 => kb::VK_F12,
            NamedKey::F13 => kb::VK_F13,
            NamedKey::F14 => kb::VK_F14,
            NamedKey::F15 => kb::VK_F15,
            NamedKey::F16 => kb::VK_F16,
            NamedKey::F17 => kb::VK_F17,
            NamedKey::F18 => kb::VK_F18,
            NamedKey::F19 => kb::VK_F19,
            NamedKey::F20 => kb::VK_F20,
            NamedKey::F21 => kb::VK_F21,
            NamedKey::F22 => kb::VK_F22,
            NamedKey::F23 => kb::VK_F23,
            NamedKey::F24 => kb::VK_F24,
            _ => return None,
        },
    };
    Some((mods, u32::from(vk)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    #[test]
    fn default_hotkey_maps_to_native_codes() {
        let chord = parse_chord("ctrl+`").unwrap();
        let expected = (kb::MOD_NOREPEAT | kb::MOD_CONTROL, u32::from(kb::VK_OEM_3));
        assert_eq!(native_chord(chord), Some(expected));
    }

    #[test]
    fn bad_specs_are_rejected() {
        assert!(register("", || {}).is_err());
        assert!(register("ctrl+nokey", || {}).is_err());
    }

    // Uses a chord no real program is likely to own, and registers it for a moment only.
    #[test]
    fn conflict_delivery_and_release() {
        const SPEC: &str = "ctrl+alt+shift+win+f22";
        let (tx, rx) = mpsc::channel();
        let guard = register(SPEC, move || tx.send(()).unwrap()).unwrap();

        let error = register(SPEC, || {}).unwrap_err().to_string();
        assert!(error.contains("이미 쓰고 있습니다"), "{error}");

        // Post the message Windows would send, rather than injecting key presses.
        // SAFETY: the guard keeps the thread alive.
        unsafe { PostThreadMessageW(guard.thread_id, WM_HOTKEY, HOTKEY_ID as usize, 0) };
        rx.recv_timeout(Duration::from_secs(5)).unwrap();

        drop(guard);
        drop(register(SPEC, || {}).expect("dropping the guard frees the hotkey"));
    }
}
