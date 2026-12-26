//! Small safe wrappers over the Win32 calls this crate needs.

use anyhow::Context;
use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Security::Authorization::*;
use windows_sys::Win32::Security::*;
use windows_sys::Win32::System::Threading::*;

pub(crate) fn wide(s: impl AsRef<std::ffi::OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Takes ownership of a handle just returned by Win32, or reports the last error.
///
/// # Safety
/// `h` must be null, invalid, or an open handle that nothing else owns.
pub(crate) unsafe fn own(h: HANDLE) -> io::Result<OwnedHandle> {
    if h.is_null() || h == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: guaranteed by the caller.
    Ok(unsafe { OwnedHandle::from_raw_handle(h as _) })
}

pub(crate) fn event() -> io::Result<OwnedHandle> {
    // SAFETY: null attributes and name are allowed. Manual reset, not signaled.
    unsafe { own(CreateEventW(null(), 1, 0, null())) }
}

fn token() -> io::Result<OwnedHandle> {
    let mut token = null_mut();
    // SAFETY: `token` is a valid out pointer and is owned once filled.
    unsafe {
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return Err(io::Error::last_os_error());
        }
        own(token)
    }
}

/// The string SID of the user this process runs as.
pub fn current_user_sid() -> io::Result<String> {
    let token = token()?;
    // u64 elements give the buffer the alignment TOKEN_USER needs.
    let mut buf = [0u64; 64];
    let mut len = 0;
    // SAFETY: the buffer is large enough for any TOKEN_USER and outlives its use.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle() as _,
            TokenUser,
            buf.as_mut_ptr().cast(),
            size_of_val(&buf) as u32,
            &mut len,
        ) == 0
        {
            return Err(io::Error::last_os_error());
        }
        sid_to_string((*buf.as_ptr().cast::<TOKEN_USER>()).User.Sid)
    }
}

/// Whether this process runs with an elevated token.
pub fn is_elevated() -> io::Result<bool> {
    let token = token()?;
    let mut info = TOKEN_ELEVATION { TokenIsElevated: 0 };
    let mut len = 0;
    // SAFETY: `info` is a valid buffer of the size passed.
    let ok = unsafe {
        GetTokenInformation(
            token.as_raw_handle() as _,
            TokenElevation,
            (&raw mut info).cast(),
            size_of::<TOKEN_ELEVATION>() as u32,
            &mut len,
        )
    };
    if ok == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.TokenIsElevated != 0)
}

/// # Safety
/// `sid` must point to a valid SID.
unsafe fn sid_to_string(sid: PSID) -> io::Result<String> {
    let mut s = null_mut();
    // SAFETY: guaranteed by the caller; `s` is freed below.
    unsafe {
        if ConvertSidToStringSidW(sid, &mut s) == 0 {
            return Err(io::Error::last_os_error());
        }
        let len = (0..).take_while(|&i| *s.add(i) != 0).count();
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(s, len));
        LocalFree(s.cast());
        Ok(out)
    }
}

/// The owner SID of a kernel object.
pub(crate) fn owner_sid(object: &OwnedHandle) -> io::Result<String> {
    let mut owner = null_mut();
    let mut sd = null_mut();
    // SAFETY: out pointers are valid; `owner` points into `sd`, freed after use.
    unsafe {
        let err = GetSecurityInfo(
            object.as_raw_handle() as _,
            SE_KERNEL_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut sd,
        );
        if err != 0 {
            return Err(io::Error::from_raw_os_error(err as i32));
        }
        let sid = sid_to_string(owner);
        LocalFree(sd);
        sid
    }
}

/// A security descriptor that admits only the current user.
pub(crate) struct UserOnly(*mut c_void);

// SAFETY: the descriptor is immutable once built.
unsafe impl Send for UserOnly {}

impl UserOnly {
    pub fn new() -> io::Result<Self> {
        let sid = current_user_sid()?;
        let level = if is_elevated()? { "HI" } else { "ME" };
        // Owned by the user (clients check this), no inheritance, network logons
        // denied, and closed to sandboxed processes of the same user.
        let sddl = wide(format!(
            "O:{sid}D:P(D;;GA;;;NU)(A;;GA;;;{sid})S:(ML;;NWNR;;;{level})"
        ));
        let mut sd = null_mut();
        // SAFETY: `sddl` is NUL-terminated and `sd` is a valid out pointer.
        let ok = unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut sd,
                null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(Self(sd))
    }

    /// Valid while `self` lives. The handle made with it is not inheritable.
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}

impl Drop for UserOnly {
    fn drop(&mut self) {
        // SAFETY: allocated by ConvertStringSecurityDescriptor...
        unsafe { LocalFree(self.0) };
    }
}

/// Starts `exe` with no console, no inherited handles, and outside the caller's job
/// when that job allows it. Returns the process handle.
pub fn spawn_detached(exe: &Path) -> anyhow::Result<OwnedHandle> {
    let app = wide(exe);
    // Not CREATE_NEW_PROCESS_GROUP: that makes the process, and every shell it starts,
    // ignore Ctrl+C.
    let base = DETACHED_PROCESS;
    let start = |flags| -> io::Result<OwnedHandle> {
        let mut cmdline: Vec<u16> = wide(format!("\"{}\"", exe.display()));
        // SAFETY: zero is valid for these plain structs. Strings are
        // NUL-terminated and `cmdline` is writable. Handles are not inherited, so
        // the host cannot hold the caller's pipes open.
        unsafe {
            let mut si: STARTUPINFOW = std::mem::zeroed();
            si.cb = size_of::<STARTUPINFOW>() as u32;
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            if CreateProcessW(
                app.as_ptr(),
                cmdline.as_mut_ptr(),
                null(),
                null(),
                0,
                flags,
                null(),
                null(),
                &si,
                &mut pi,
            ) == 0
            {
                return Err(io::Error::last_os_error());
            }
            drop(own(pi.hThread));
            own(pi.hProcess)
        }
    };
    start(base | CREATE_BREAKAWAY_FROM_JOB)
        .or_else(|e| match e.raw_os_error() {
            // The job forbids breaking away.
            Some(code) if code as u32 == ERROR_ACCESS_DENIED => start(base),
            _ => Err(e),
        })
        .with_context(|| format!("could not start {}", exe.display()))
}

/// Whether the process behind `handle` has ended.
pub(crate) fn has_exited(handle: &OwnedHandle) -> bool {
    // SAFETY: the handle is owned and valid.
    unsafe { WaitForSingleObject(handle.as_raw_handle() as _, 0) == WAIT_OBJECT_0 }
}

/// Encrypts for the current Windows user on this PC.
pub fn protect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    crypt(data, true)
}

pub fn unprotect(data: &[u8]) -> anyhow::Result<Vec<u8>> {
    crypt(data, false)
}

fn crypt(data: &[u8], encrypt: bool) -> anyhow::Result<Vec<u8>> {
    use std::ptr::null_mut;
    use windows_sys::Win32::Foundation::LocalFree;
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    let input = CRYPT_INTEGER_BLOB {
        cbData: u32::try_from(data.len())?,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut output = CRYPT_INTEGER_BLOB {
        cbData: 0,
        pbData: std::ptr::null_mut(),
    };
    let flags = CRYPTPROTECT_UI_FORBIDDEN;
    // SAFETY: both blobs are valid and the input is only read. On success the output is a
    // buffer of `cbData` bytes from LocalAlloc, which is copied and then freed once.
    unsafe {
        let ok = if encrypt {
            CryptProtectData(
                &input,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                flags,
                &mut output,
            )
        } else {
            CryptUnprotectData(
                &input,
                null_mut(),
                null_mut(),
                null_mut(),
                null_mut(),
                flags,
                &mut output,
            )
        };
        if ok == 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let bytes = std::slice::from_raw_parts(output.pbData, output.cbData as usize).to_vec();
        LocalFree(output.pbData.cast());
        Ok(bytes)
    }
}
