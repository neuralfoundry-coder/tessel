//! Keys that Windows would otherwise keep to itself, while a Tessel window has the focus:
//! Caps Lock as the Hangul/English switch, as on macOS (a tap switches the language and
//! holding the key turns capitals on), and Win+C and Win+V to copy and paste.

use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::{Mutex, PoisonError, mpsc};
use std::thread::JoinHandle;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse as kb;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, PM_NOREMOVE, PeekMessageW,
    PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN,
    WM_QUIT, WM_SYSKEYDOWN,
};

/// Marks the keys sent from here, so that the hook lets them through.
const OWN_KEY: usize = 0x7E55_E1CA;
const LONG_PRESS_MS: u32 = 500;
const KOREAN: usize = 0x0412;
/// Assigned to no key. Pressed during a Win shortcut, it keeps Start from opening when
/// the Win key is released.
const NO_KEY: u16 = 0xE8;

#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Options {
    pub capslock_hangul: bool,
    pub win_copy_paste: bool,
}

#[derive(Clone, Copy, Debug)]
pub enum Clipboard {
    Copy,
    Paste,
}

type Callback = Box<dyn Fn(Clipboard) + Send>;

static ON_CLIPBOARD: Mutex<Option<Callback>> = Mutex::new(None);
static CAPSLOCK_HANGUL: AtomicBool = AtomicBool::new(false);
static WIN_COPY_PASTE: AtomicBool = AtomicBool::new(false);
/// The C or V key whose press was taken, until it is released.
static TAKEN: AtomicU32 = AtomicU32::new(0);

/// Thread of the window, whose keyboard layout counts.
static WINDOW_THREAD: AtomicU32 = AtomicU32::new(0);
static HELD: AtomicBool = AtomicBool::new(false);
static PRESSED_AT: AtomicU32 = AtomicU32::new(0);
static CAPITALS: AtomicBool = AtomicBool::new(false);

/// The keys work as described until this is dropped.
pub struct Guard {
    pub options: Options,
    thread_id: u32,
    thread: Option<JoinHandle<()>>,
}

impl Guard {
    /// Call on the thread of the focused window. The hook has a thread of its own,
    /// because every key on the PC waits for it and drawing must not hold it up.
    pub fn new(
        options: Options,
        on_clipboard: impl Fn(Clipboard) + Send + 'static,
    ) -> Option<Guard> {
        // SAFETY: neither call has preconditions.
        let (window, capitals) =
            unsafe { (GetCurrentThreadId(), kb::GetKeyState(kb::VK_CAPITAL.into())) };
        WINDOW_THREAD.store(window, Relaxed);
        CAPITALS.store(capitals & 1 != 0, Relaxed);
        HELD.store(false, Relaxed);
        TAKEN.store(0, Relaxed);
        CAPSLOCK_HANGUL.store(options.capslock_hangul, Relaxed);
        WIN_COPY_PASTE.store(options.win_copy_paste, Relaxed);
        *ON_CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner) = Some(Box::new(on_clipboard));
        let (ready, started) = mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("keys".into())
            .spawn(move || run(&ready))
            .ok()?;
        let thread_id = started.recv().ok()?;
        Some(Guard {
            options,
            thread_id,
            thread: Some(thread),
        })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        // SAFETY: no memory-safety preconditions; the thread's queue exists since `new`.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn run(ready: &mpsc::Sender<u32>) {
    let mut msg = MSG::default();
    // SAFETY: `msg` outlives the calls that write to it, `on_key` has the signature a
    // keyboard hook needs, and the hook is removed on the thread that installed it.
    unsafe {
        // Creates the message queue so that WM_QUIT can be posted to it.
        PeekMessageW(&mut msg, null_mut(), 0, 0, PM_NOREMOVE);
        let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(on_key), GetModuleHandleW(null()), 0);
        if hook.is_null() {
            return;
        }
        let _ = ready.send(GetCurrentThreadId());
        while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {}
        UnhookWindowsHookEx(hook);
    }
}

unsafe extern "system" fn on_key(code: i32, message: WPARAM, data: LPARAM) -> LRESULT {
    // SAFETY: for HC_ACTION, Windows passes a valid KBDLLHOOKSTRUCT.
    let key = (code == HC_ACTION as i32).then(|| unsafe { &*(data as *const KBDLLHOOKSTRUCT) });
    if let Some(key) = key
        && key.dwExtraInfo != OWN_KEY
    {
        let down = matches!(message as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let taken = match key.vkCode as u16 {
            kb::VK_CAPITAL => CAPSLOCK_HANGUL.load(Relaxed) && on_caps_lock(down, key.time),
            kb::VK_C | kb::VK_V => WIN_COPY_PASTE.load(Relaxed) && on_letter(down, key.vkCode),
            _ => false,
        };
        if taken {
            return 1;
        }
    }
    // SAFETY: passes on exactly what was received.
    unsafe { CallNextHookEx(null_mut(), code, message, data) }
}

/// Returns whether the key was handled here and must not reach anyone else.
fn on_caps_lock(down: bool, time: u32) -> bool {
    if down {
        if HELD.load(Relaxed) {
            // Key repeat.
            return true;
        }
        if !is_korean() || has_modifier() {
            CAPITALS.fetch_xor(true, Relaxed);
            return false;
        }
        HELD.store(true, Relaxed);
        PRESSED_AT.store(time, Relaxed);
        return true;
    }
    if !HELD.swap(false, Relaxed) {
        return false;
    }
    let long = time.wrapping_sub(PRESSED_AT.load(Relaxed)) >= LONG_PRESS_MS;
    // With capitals on, a tap turns them off, as on macOS.
    if long || CAPITALS.load(Relaxed) {
        CAPITALS.fetch_xor(true, Relaxed);
        press(kb::VK_CAPITAL);
    } else {
        press(kb::VK_HANGUL);
    }
    true
}

/// Win+C and Win+V. Windows itself uses Win+V for the clipboard history.
fn on_letter(down: bool, key: u32) -> bool {
    if !down {
        return TAKEN.compare_exchange(key, 0, Relaxed, Relaxed).is_ok();
    }
    if TAKEN.load(Relaxed) == key {
        // Key repeat.
        return true;
    }
    let others = [kb::VK_SHIFT, kb::VK_CONTROL, kb::VK_MENU];
    if !(is_down(kb::VK_LWIN) || is_down(kb::VK_RWIN)) || others.into_iter().any(is_down) {
        return false;
    }
    TAKEN.store(key, Relaxed);
    press(NO_KEY);
    let command = if key == u32::from(kb::VK_C) {
        Clipboard::Copy
    } else {
        Clipboard::Paste
    };
    let callback = ON_CLIPBOARD.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(callback) = &*callback {
        callback(command);
    }
    true
}

fn is_down(key: u16) -> bool {
    // SAFETY: no preconditions.
    unsafe { kb::GetAsyncKeyState(key.into()) < 0 }
}

fn is_korean() -> bool {
    // SAFETY: no preconditions; an unknown thread yields 0.
    let layout = unsafe { kb::GetKeyboardLayout(WINDOW_THREAD.load(Relaxed)) };
    layout as usize & 0xFFFF == KOREAN
}

fn has_modifier() -> bool {
    [
        kb::VK_SHIFT,
        kb::VK_CONTROL,
        kb::VK_MENU,
        kb::VK_LWIN,
        kb::VK_RWIN,
    ]
    .into_iter()
    .any(is_down)
}

fn press(key: u16) {
    let input = |flags| kb::INPUT {
        r#type: kb::INPUT_KEYBOARD,
        Anonymous: kb::INPUT_0 {
            ki: kb::KEYBDINPUT {
                wVk: key,
                wScan: 0,
                dwFlags: flags,
                time: 0,
                dwExtraInfo: OWN_KEY,
            },
        },
    };
    let inputs = [input(0), input(kb::KEYEVENTF_KEYUP)];
    // SAFETY: the array and the size of its elements match.
    unsafe { kb::SendInput(2, inputs.as_ptr(), size_of::<kb::INPUT>() as i32) };
}
