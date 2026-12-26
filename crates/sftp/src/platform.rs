//! Small Win32 helpers.

use std::os::windows::ffi::OsStrExt;
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};

use anyhow::{Result, bail};
use windows_sys::Win32::Foundation::{FILETIME, SYSTEMTIME};
use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;
use windows_sys::Win32::System::Time::{FileTimeToSystemTime, SystemTimeToTzSpecificLocalTime};
use windows_sys::Win32::UI::Shell::{
    FO_DELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT, SHFILEOPSTRUCTW,
    SHFileOperationW,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

pub fn error_box(message: &str) {
    let wide = |text: &str| -> Vec<u16> { text.encode_utf16().chain([0]).collect() };
    let (text, title) = (wide(message), wide("Tessel SFTP"));
    // SAFETY: both strings are NUL-terminated and outlive the call.
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        );
    }
}

/// Moves a file or folder to the recycle bin.
pub fn recycle(path: &Path) -> Result<()> {
    let path = std::path::absolute(path)?;
    // The function takes a list, which ends with an empty string.
    let from: Vec<u16> = path.as_os_str().encode_wide().chain([0, 0]).collect();
    let mut operation = SHFILEOPSTRUCTW {
        hwnd: null_mut(),
        wFunc: FO_DELETE,
        pFrom: from.as_ptr(),
        pTo: null(),
        fFlags: (FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT) as u16,
        fAnyOperationsAborted: 0,
        hNameMappings: null_mut(),
        lpszProgressTitle: null(),
    };
    // SAFETY: `operation` is fully set and `from` outlives the call.
    let code = unsafe { SHFileOperationW(&mut operation) };
    if code != 0 || operation.fAnyOperationsAborted != 0 {
        bail!("{}: 지우지 못했습니다 (오류 {code})", path.display());
    }
    Ok(())
}

pub fn drives() -> Vec<PathBuf> {
    // SAFETY: takes no arguments.
    let mask = unsafe { GetLogicalDrives() };
    (0..26)
        .filter(|bit| mask & (1 << bit) != 0)
        .map(|bit| format!("{}:\\", char::from(b'A' + bit)).into())
        .collect()
}

/// Seconds since 1970 as local time, such as `2026-01-31 09:05`.
pub fn local_time(seconds: u64) -> String {
    // Windows counts from 1601 in units of 100 ns.
    let Some(ticks) = seconds
        .checked_add(11_644_473_600)
        .and_then(|s| s.checked_mul(10_000_000))
    else {
        return String::new();
    };
    let file = FILETIME {
        dwLowDateTime: ticks as u32,
        dwHighDateTime: (ticks >> 32) as u32,
    };
    // SAFETY: an all-zero SYSTEMTIME is valid.
    let (mut utc, mut local): (SYSTEMTIME, SYSTEMTIME) = unsafe { std::mem::zeroed() };
    // SAFETY: all pointers are valid; a null time zone means the current one.
    let ok = unsafe {
        FileTimeToSystemTime(&file, &mut utc) != 0
            && SystemTimeToTzSpecificLocalTime(null(), &utc, &mut local) != 0
    };
    if !ok {
        return String::new();
    }
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}",
        local.wYear, local.wMonth, local.wDay, local.wHour, local.wMinute
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_and_drives() {
        // The time zone moves it by less than a day.
        assert!(local_time(1_700_000_000).starts_with("2023-11-1"));
        assert_eq!(local_time(u64::MAX), "");
        assert!(drives().iter().any(|d| d.is_dir()));
    }
}
