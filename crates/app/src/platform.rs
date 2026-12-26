//! Small Win32 helpers for the UI process.

use std::ptr::null;

use windows_sys::Win32::Foundation::POINT;
use windows_sys::Win32::Graphics::Gdi::{DISPLAY_DEVICEW, EnumDisplayDevicesW};
use windows_sys::Win32::UI::WindowsAndMessaging::{GetCursorPos, MB_ICONERROR, MB_OK, MessageBoxW};

pub fn wide(text: &str) -> Vec<u16> {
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
