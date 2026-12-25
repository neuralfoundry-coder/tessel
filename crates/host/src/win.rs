//! The end-of-session notification.

use std::ptr::{null, null_mut};
use std::sync::OnceLock;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

static ON_END: OnceLock<Box<dyn Fn() + Send + Sync>> = OnceLock::new();

/// Calls `f` when Windows is about to log off, restart, or shut down. Only a
/// top-level window hears about that, so this keeps a hidden one on its own thread.
pub fn on_end_session(f: impl Fn() + Send + Sync + 'static) {
    if ON_END.set(Box::new(f)).is_err() {
        return;
    }
    let _ = std::thread::Builder::new()
        .name("end-session".into())
        .spawn(|| {
            let class: Vec<u16> = "TesselHost\0".encode_utf16().collect();
            // SAFETY: `class` outlives the window, the procedure has the required
            // signature, and the loop runs on the thread that made the window.
            unsafe {
                let instance = GetModuleHandleW(null());
                let mut wc: WNDCLASSW = std::mem::zeroed();
                wc.lpfnWndProc = Some(end_session_proc);
                wc.hInstance = instance;
                wc.lpszClassName = class.as_ptr();
                RegisterClassW(&wc);
                let hwnd = CreateWindowExW(
                    0,
                    class.as_ptr(),
                    class.as_ptr(),
                    WS_OVERLAPPED,
                    0,
                    0,
                    0,
                    0,
                    null_mut(),
                    null_mut(),
                    instance,
                    null(),
                );
                if hwnd.is_null() {
                    return;
                }
                let mut msg: MSG = std::mem::zeroed();
                while GetMessageW(&mut msg, null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&msg);
                }
            }
        });
}

unsafe extern "system" fn end_session_proc(hwnd: HWND, msg: u32, w: WPARAM, l: LPARAM) -> LRESULT {
    if msg == WM_ENDSESSION && w != 0 {
        if let Some(f) = ON_END.get() {
            f();
        }
        return 0;
    }
    // SAFETY: forwards the arguments unchanged.
    unsafe { DefWindowProcW(hwnd, msg, w, l) }
}
