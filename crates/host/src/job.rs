//! Ending a shell together with its console programs, but not the GUI ones.
//!
//! An editor or browser started from a shell is not part of the terminal, and may hold
//! unsaved work. So closing a session spares every program whose executable is marked
//! for the GUI subsystem, and whatever that program started.

use std::collections::HashMap;
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStringExt;
use std::os::windows::fs::FileExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::path::{Path, PathBuf};
use std::ptr::null;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Diagnostics::ToolHelp::*;
use windows_sys::Win32::System::JobObjects::*;
use windows_sys::Win32::System::Threading::*;

/// Each pass catches what was started during the one before.
const MAX_PASSES: usize = 20;

/// A shell and everything it starts.
pub struct Job {
    job: OwnedHandle,
    /// Kept open so that the shell's process id stays taken, and so keeps identifying
    /// the parent of its children, even after the shell has ended.
    shell: OwnedHandle,
}

/// A process seen while closing. The open handle reserves its id, so a later process
/// naming that id as its parent, and younger than it, really is its child.
struct Seen {
    created: u64,
    doomed: bool,
    _handle: Option<OwnedHandle>,
}

impl Job {
    /// Puts a just started shell in a new job. Programs may leave the job if they ask
    /// to; nothing dies when it is dropped.
    pub fn around(shell: RawHandle) -> io::Result<Self> {
        // SAFETY: null attributes and names are allowed, handles are checked before
        // they are owned, and `info` is a zero-valid struct of the size passed.
        unsafe {
            let mut copy = std::ptr::null_mut();
            let me = GetCurrentProcess();
            check(DuplicateHandle(
                me,
                shell as _,
                me,
                &mut copy,
                0,
                0,
                DUPLICATE_SAME_ACCESS,
            ))?;
            let shell = OwnedHandle::from_raw_handle(copy as _);
            let job = own(CreateJobObjectW(null(), null()))?;
            let mut info: JOBOBJECT_EXTENDED_LIMIT_INFORMATION = std::mem::zeroed();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_BREAKAWAY_OK;
            check(SetInformationJobObject(
                raw(&job),
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                size_of_val(&info) as u32,
            ))?;
            check(AssignProcessToJobObject(raw(&job), raw(&shell)))?;
            Ok(Self { job, shell })
        }
    }

    /// Ends the shell and the console programs that descend from it. Spares GUI
    /// programs, their descendants, and every process whose kind or origin cannot be
    /// established. Programs attached to the shell's console end with the console
    /// anyway, whoever started them.
    pub fn end_console_programs(&self) {
        // SAFETY: the handle is owned.
        let shell_pid = unsafe { GetProcessId(raw(&self.shell)) };
        let created = creation_time(&self.shell).unwrap_or(u64::MAX);
        let shell = Seen {
            created,
            doomed: true,
            _handle: None,
        };
        let mut seen = HashMap::from([(shell_pid, shell)]);
        terminate(&self.shell);

        for _ in 0..MAX_PASSES {
            let mut fresh = Vec::new();
            for pid in self.pids() {
                if seen.contains_key(&pid) {
                    continue;
                }
                let Some((handle, created)) = open(pid) else {
                    seen.insert(
                        pid,
                        Seen {
                            created: 0,
                            doomed: false,
                            _handle: None,
                        },
                    );
                    continue;
                };
                // Otherwise the id went to a stranger after it was listed.
                if self.contains(&handle) {
                    fresh.push((created, pid, handle));
                }
            }
            // Taken while the handles are open, so the ids in it are those processes.
            let parents = parents();
            let mut killed = false;
            // Parents come before their children.
            fresh.sort_by_key(|&(created, ..)| created);
            for (created, pid, handle) in fresh {
                let parent = parents.get(&pid).and_then(|parent| seen.get(parent));
                let doomed = dooms(parent, created) && is_console_program(&handle);
                if doomed {
                    terminate(&handle);
                    killed = true;
                }
                seen.insert(
                    pid,
                    Seen {
                        created,
                        doomed,
                        _handle: Some(handle),
                    },
                );
            }
            if !killed {
                break;
            }
        }
    }

    fn contains(&self, process: &OwnedHandle) -> bool {
        let mut inside = 0;
        // SAFETY: both handles are owned and `inside` is a valid out pointer.
        unsafe { IsProcessInJob(raw(process), raw(&self.job), &mut inside) != 0 && inside != 0 }
    }

    fn pids(&self) -> Vec<u32> {
        let mut capacity = 64;
        loop {
            // The list struct: two u32 counts, then pointer-sized ids.
            let mut buf = vec![0usize; 1 + capacity];
            // SAFETY: the buffer is writable, aligned, and of the size passed.
            let ok = unsafe {
                QueryInformationJobObject(
                    raw(&self.job),
                    JobObjectBasicProcessIdList,
                    buf.as_mut_ptr().cast(),
                    size_of_val(&buf[..]) as u32,
                    std::ptr::null_mut(),
                )
            };
            if ok == 0 {
                // SAFETY: no preconditions.
                if unsafe { GetLastError() } == ERROR_MORE_DATA && capacity < 1 << 20 {
                    capacity *= 4;
                    continue;
                }
                return Vec::new();
            }
            // SAFETY: the call filled in this struct at the start of the buffer.
            let count = unsafe {
                (*buf.as_ptr().cast::<JOBOBJECT_BASIC_PROCESS_ID_LIST>()).NumberOfProcessIdsInList
            };
            return buf[1..]
                .iter()
                .take(count as usize)
                .map(|&pid| pid as u32)
                .collect();
        }
    }
}

/// Whether being started by `parent` makes a process part of the terminal. An unknown
/// parent, or one younger than the child because the id was reused, does not.
fn dooms(parent: Option<&Seen>, created: u64) -> bool {
    parent.is_some_and(|p| p.doomed && p.created <= created)
}

fn raw(handle: &OwnedHandle) -> HANDLE {
    handle.as_raw_handle() as _
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

/// # Safety
/// `handle` must be null, invalid, or an open handle that nothing else owns.
unsafe fn own(handle: HANDLE) -> io::Result<OwnedHandle> {
    if handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: guaranteed by the caller.
    Ok(unsafe { OwnedHandle::from_raw_handle(handle as _) })
}

fn terminate(process: &OwnedHandle) {
    // SAFETY: the handle is owned. Failure means the process has already ended.
    unsafe { TerminateProcess(raw(process), 1) };
}

fn open(pid: u32) -> Option<(OwnedHandle, u64)> {
    let access = PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE;
    // SAFETY: plain call; the result is checked before it is owned.
    let handle = unsafe { own(OpenProcess(access, 0, pid)) }.ok()?;
    let created = creation_time(&handle)?;
    Some((handle, created))
}

fn creation_time(process: &OwnedHandle) -> Option<u64> {
    let mut times = [FILETIME {
        dwLowDateTime: 0,
        dwHighDateTime: 0,
    }; 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the handle is owned and all four out pointers are valid.
    check(unsafe { GetProcessTimes(raw(process), created, exited, kernel, user) }).ok()?;
    Some(u64::from(created.dwHighDateTime) << 32 | u64::from(created.dwLowDateTime))
}

/// Parent process id of every running process.
fn parents() -> HashMap<u32, u32> {
    let mut parents = HashMap::new();
    // SAFETY: the snapshot is checked and owned; `entry` is zero-valid and has its
    // size set as the API requires.
    unsafe {
        let Ok(snapshot) = own(CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0)) else {
            return parents;
        };
        let mut entry: PROCESSENTRY32W = std::mem::zeroed();
        entry.dwSize = size_of::<PROCESSENTRY32W>() as u32;
        let mut more = Process32FirstW(raw(&snapshot), &mut entry);
        while more != 0 {
            parents.insert(entry.th32ProcessID, entry.th32ParentProcessID);
            more = Process32NextW(raw(&snapshot), &mut entry);
        }
    }
    parents
}

fn is_console_program(process: &OwnedHandle) -> bool {
    let subsystem = image_path(process).and_then(|path| subsystem(&path).ok());
    subsystem == Some(IMAGE_SUBSYSTEM_WINDOWS_CUI)
}

fn image_path(process: &OwnedHandle) -> Option<PathBuf> {
    let mut buf = vec![0u16; 32768];
    let mut len = buf.len() as u32;
    // SAFETY: the handle is owned, and `len` holds the size of the buffer.
    check(unsafe {
        QueryFullProcessImageNameW(raw(process), PROCESS_NAME_WIN32, buf.as_mut_ptr(), &mut len)
    })
    .ok()?;
    Some(std::ffi::OsString::from_wide(&buf[..len as usize]).into())
}

const IMAGE_SUBSYSTEM_WINDOWS_CUI: u16 = 3;

/// The subsystem field of an executable's PE header.
fn subsystem(path: &Path) -> io::Result<u16> {
    let file = File::open(path)?;
    let read = |at: u64, buf: &mut [u8]| match file.seek_read(buf, at)? {
        n if n == buf.len() => Ok(()),
        _ => Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
    };
    let mut dos = [0u8; 64];
    read(0, &mut dos)?;
    let pe = u32::from_le_bytes([dos[60], dos[61], dos[62], dos[63]]);
    // Signature (4), file header (20), then the optional header, which has the
    // subsystem at offset 68 in both its 32-bit and 64-bit form.
    let mut headers = [0u8; 24 + 70];
    read(pe.into(), &mut headers)?;
    if &dos[..2] != b"MZ" || &headers[..4] != b"PE\0\0" {
        return Err(io::ErrorKind::InvalidData.into());
    }
    Ok(u16::from_le_bytes([headers[92], headers[93]]))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_the_subsystem_from_the_executable() {
        let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        assert_eq!(subsystem(&system.join("cmd.exe")).unwrap(), 3);
        assert_eq!(subsystem(&system.join("mshta.exe")).unwrap(), 2);
        assert!(subsystem(&system.join("drivers/etc/hosts")).is_err());
        assert!(subsystem(&system.join("no-such-file.exe")).is_err());
    }

    #[test]
    fn only_a_doomed_and_older_parent_dooms() {
        let parent = |doomed| Seen {
            created: 100,
            doomed,
            _handle: None,
        };
        assert!(dooms(Some(&parent(true)), 100));
        assert!(dooms(Some(&parent(true)), 101));
        assert!(
            !dooms(Some(&parent(true)), 99),
            "the parent's id was reused"
        );
        assert!(!dooms(Some(&parent(false)), 101));
        assert!(!dooms(None, 101));
    }
}
