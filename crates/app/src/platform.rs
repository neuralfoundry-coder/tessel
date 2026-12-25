//! Small Win32 helpers for the UI process.

use std::hash::{Hash, Hasher};
use std::ptr::null;

use anyhow::{Result, bail};
use windows_sys::Win32::Foundation::{
    CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, POINT, WAIT_OBJECT_0,
};
use windows_sys::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
use windows_sys::Win32::System::Threading::{
    CreateEventW, INFINITE, SetEvent, WaitForSingleObject,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    AllowSetForegroundWindow, GetCursorPos, MB_ICONERROR, MB_OK, MessageBoxW,
};

const ASFW_ANY: u32 = u32::MAX;

fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

pub fn error_box(message: &str) {
    let (text, title) = (wide(message), wide("Tessel"));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Cursor position in physical screen pixels.
pub fn cursor_position() -> Option<(i32, i32)> {
    let mut point = POINT { x: 0, y: 0 };
    // SAFETY: `point` is a valid out pointer.
    (unsafe { GetCursorPos(&mut point) } != 0).then_some((point.x, point.y))
}

/// Name of the GPU behind a display such as `\\.\DISPLAY1`.
pub fn display_adapter(display: &str) -> Option<String> {
    let text = |chars: &[u16]| {
        let end = chars.iter().position(|c| *c == 0).unwrap_or(chars.len());
        String::from_utf16_lossy(&chars[..end])
    };
    for index in 0.. {
        // SAFETY: an all-zero DISPLAY_DEVICEW is valid; `cb` is set before use.
        let mut device: DISPLAY_DEVICEW = unsafe { std::mem::zeroed() };
        device.cb = size_of::<DISPLAY_DEVICEW>() as u32;
        // SAFETY: `device` is a valid out pointer with its size filled in.
        if unsafe { EnumDisplayDevicesW(null(), index, &mut device, 0) } == 0 {
            break;
        }
        if text(&device.DeviceName) == display {
            return Some(text(&device.DeviceString));
        }
    }
    None
}

/// Keeps this process registered as the running UI.
pub struct Instance(HANDLE);

impl Drop for Instance {
    fn drop(&mut self) {
        // SAFETY: the handle is owned by this value. The waiting thread has its own
        // copy of the value only for the lifetime of the process.
        unsafe { CloseHandle(self.0) };
    }
}

/// Returns `None` after waking the UI that is already running.
pub fn single_instance(on_show: impl Fn() + Send + 'static) -> Result<Option<Instance>> {
    // The pipe name is unique per user and per test environment, so hash it into the
    // event name to keep isolated runs apart.
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    protocol::pipe_name()?.hash(&mut hasher);
    let name = wide(&format!("Local\\TesselUi-{:016x}", hasher.finish()));
    // SAFETY: the name is NUL-terminated and default security is requested.
    let (event, existed) = unsafe {
        let event = CreateEventW(null(), 0, 0, name.as_ptr());
        (event, GetLastError() == ERROR_ALREADY_EXISTS)
    };
    if event.is_null() {
        bail!("다른 Tessel 창과의 통신을 준비하지 못했습니다.");
    }
    if existed {
        // SAFETY: `event` is a valid event handle that we close exactly once.
        unsafe {
            AllowSetForegroundWindow(ASFW_ANY);
            SetEvent(event);
            CloseHandle(event);
        }
        return Ok(None);
    }
    let raw = event as usize;
    std::thread::spawn(move || {
        // SAFETY: the handle stays open until the process is about to exit; after it
        // is closed the wait fails and the loop ends.
        while unsafe { WaitForSingleObject(raw as HANDLE, INFINITE) } == WAIT_OBJECT_0 {
            on_show();
        }
    });
    Ok(Some(Instance(event)))
}
