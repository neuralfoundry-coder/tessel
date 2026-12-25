//! Pseudoconsoles.
//!
//! portable-pty connects ConPTY through 4 KiB pipes and finds `conpty.dll` through the
//! DLL search path. This module lets both be chosen: the pipes hold enough for the
//! console and the reader to work in parallel, and a bundled ConPTY is loaded only from
//! the directory given.

use anyhow::{Context, Result, ensure};
use portable_pty::CommandBuilder;
use std::ffi::{OsStr, OsString};
use std::fs::File;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::ptr::{null, null_mut};
use std::sync::Arc;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::System::Console::{COORD, SetConsoleCtrlHandler};
use windows_sys::Win32::System::LibraryLoader::*;
use windows_sys::Win32::System::Pipes::CreatePipe;
use windows_sys::Win32::System::Threading::*;
use windows_sys::core::{HRESULT, s, w};

/// Asks for the cursor position first, so a restored screen is continued, not erased.
const PSEUDOCONSOLE_INHERIT_CURSOR: u32 = 1;
/// Leaves reflow after a resize to the terminal. Ignored by newer versions, which
/// always do.
const PSEUDOCONSOLE_RESIZE_QUIRK: u32 = 2;

type Create = unsafe extern "system" fn(COORD, HANDLE, HANDLE, u32, *mut isize) -> HRESULT;
type Resize = unsafe extern "system" fn(isize, COORD) -> HRESULT;
type Close = unsafe extern "system" fn(isize);

/// One implementation of the pseudoconsole functions.
pub struct Api {
    create: Create,
    resize: Resize,
    close: Close,
    pub bundled: bool,
}

impl Api {
    /// The one that is part of Windows.
    pub fn inbox() -> Result<Self> {
        // SAFETY: kernel32 is always loaded.
        unsafe { Self::from_module(GetModuleHandleW(w!("kernel32.dll")), false) }
            .context("this version of Windows has no pseudoconsole")
    }

    /// `conpty.dll` in `dir`, which starts the `OpenConsole.exe` beside it. `None` if
    /// either file is missing or the library does not load.
    pub fn bundled(dir: &Path) -> Option<Self> {
        let dll = dir.join("conpty.dll");
        if !dir.is_absolute() || !dll.is_file() || !dir.join("OpenConsole.exe").is_file() {
            return None;
        }
        let path = wide(dll.as_os_str());
        // SAFETY: `path` is NUL-terminated and absolute. What the library itself needs
        // may only come from the system directory. It is never unloaded.
        unsafe {
            let module = LoadLibraryExW(path.as_ptr(), null_mut(), LOAD_LIBRARY_SEARCH_SYSTEM32);
            Self::from_module(module, true)
        }
    }

    /// The bundled one if it sits beside this program, else the inbox one.
    pub fn best() -> Result<Self> {
        let exe = std::env::current_exe().ok();
        match exe
            .as_deref()
            .and_then(Path::parent)
            .and_then(Self::bundled)
        {
            Some(api) => Ok(api),
            None => Self::inbox(),
        }
    }

    /// # Safety
    /// `module` must be null or a loaded module that stays loaded, and the functions
    /// must have the documented signatures.
    unsafe fn from_module(module: HMODULE, bundled: bool) -> Option<Self> {
        if module.is_null() {
            return None;
        }
        type Any = unsafe extern "system" fn() -> isize;
        // SAFETY: guaranteed by the caller.
        unsafe {
            let create = GetProcAddress(module, s!("CreatePseudoConsole"))?;
            let resize = GetProcAddress(module, s!("ResizePseudoConsole"))?;
            let close = GetProcAddress(module, s!("ClosePseudoConsole"))?;
            Some(Self {
                create: std::mem::transmute::<Any, Create>(create),
                resize: std::mem::transmute::<Any, Resize>(resize),
                close: std::mem::transmute::<Any, Close>(close),
                bundled,
            })
        }
    }
}

/// Lets shells receive Ctrl+C even if whoever started this process chose to ignore it,
/// because that choice is inherited.
pub fn enable_ctrl_c() {
    // SAFETY: a null handler only sets that per-process choice.
    unsafe { SetConsoleCtrlHandler(None, 0) };
}

/// An open pseudoconsole. Dropping it ends the programs attached to it; the output
/// then runs dry once it has been read.
pub struct Pty {
    api: Arc<Api>,
    console: isize,
}

pub struct Started {
    pub pty: Pty,
    pub input: File,
    pub output: File,
    pub process: Process,
}

impl Pty {
    /// Starts `command` in a new pseudoconsole. `buffer` is how much output may wait
    /// for the reader before the console has to.
    pub fn start(
        api: &Arc<Api>,
        cols: u16,
        rows: u16,
        buffer: u32,
        command: &CommandBuilder,
    ) -> Result<Started> {
        let (input_read, input_write) = pipe(0)?;
        let (output_read, output_write) = pipe(buffer)?;
        let create = |api: &Arc<Api>| {
            let mut console = 0;
            // SAFETY: the handles are open, and the console duplicates what it keeps.
            let hr = unsafe {
                (api.create)(
                    coord(cols, rows),
                    input_read.as_raw_handle() as _,
                    output_write.as_raw_handle() as _,
                    PSEUDOCONSOLE_INHERIT_CURSOR | PSEUDOCONSOLE_RESIZE_QUIRK,
                    &mut console,
                )
            };
            ensure!(hr >= 0, "could not create a pseudoconsole: {hr:#x}");
            Ok(Pty {
                api: api.clone(),
                console,
            })
        };
        let pty = match create(api) {
            // OpenConsole.exe may be damaged or blocked.
            Err(_) if api.bundled => create(&Arc::new(Api::inbox()?))?,
            result => result?,
        };
        // The end of the output is only seen once nobody holds these any more.
        drop((input_read, output_write));
        let process = pty.spawn(command)?;
        Ok(Started {
            pty,
            input: input_write.into(),
            output: output_read.into(),
            process,
        })
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        // SAFETY: the console is open.
        let hr = unsafe { (self.api.resize)(self.console, coord(cols, rows)) };
        ensure!(hr >= 0, "could not resize the pseudoconsole: {hr:#x}");
        Ok(())
    }

    fn spawn(&self, command: &CommandBuilder) -> Result<Process> {
        let argv = command.get_argv();
        let program = find_program(command, argv.first().context("no program given")?);
        let mut line = Vec::new();
        quote(&program, &mut line);
        for arg in &argv[1..] {
            line.push(b' '.into());
            quote(arg, &mut line);
        }
        ensure!(!line.contains(&0), "an argument contains a NUL character");
        line.push(0);
        let mut environment: Vec<u16> = command
            .iter_full_env_as_str()
            .flat_map(|(name, value)| wide(format!("{name}={value}")))
            .collect();
        environment.push(0);
        let home = command.get_env("USERPROFILE").map(OsString::from);
        let cwd = [command.get_cwd().cloned(), home]
            .into_iter()
            .flatten()
            .find(|d| Path::new(d).is_dir());
        let cwd = cwd.map(wide);
        let program = wide(program);

        // SAFETY: strings are NUL-terminated and outlive the call, as do the attribute
        // list and the console it names. No handles are inherited; the invalid standard
        // handles keep our own from being passed on.
        unsafe {
            let mut size = 0;
            InitializeProcThreadAttributeList(null_mut(), 1, 0, &mut size);
            let mut attributes = vec![0usize; size.div_ceil(size_of::<usize>())];
            let list: LPPROC_THREAD_ATTRIBUTE_LIST = attributes.as_mut_ptr().cast();
            check(InitializeProcThreadAttributeList(list, 1, 0, &mut size))?;
            let set = check(UpdateProcThreadAttribute(
                list,
                0,
                PROC_THREAD_ATTRIBUTE_PSEUDOCONSOLE as usize,
                self.console as *const _,
                size_of::<isize>(),
                null_mut(),
                null(),
            ));
            let mut si: STARTUPINFOEXW = std::mem::zeroed();
            si.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            si.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            si.StartupInfo.hStdInput = INVALID_HANDLE_VALUE;
            si.StartupInfo.hStdOutput = INVALID_HANDLE_VALUE;
            si.StartupInfo.hStdError = INVALID_HANDLE_VALUE;
            si.lpAttributeList = list;
            let mut pi: PROCESS_INFORMATION = std::mem::zeroed();
            let started = set.and_then(|()| {
                check(CreateProcessW(
                    program.as_ptr(),
                    line.as_mut_ptr(),
                    null(),
                    null(),
                    0,
                    EXTENDED_STARTUPINFO_PRESENT | CREATE_UNICODE_ENVIRONMENT,
                    environment.as_ptr().cast(),
                    cwd.as_ref().map_or(null(), |d| d.as_ptr()),
                    &si.StartupInfo,
                    &mut pi,
                ))
            });
            DeleteProcThreadAttributeList(list);
            started.with_context(|| format!("could not start {}", argv[0].to_string_lossy()))?;
            drop(OwnedHandle::from_raw_handle(pi.hThread as _));
            Ok(Process(OwnedHandle::from_raw_handle(pi.hProcess as _)))
        }
    }
}

impl Drop for Pty {
    fn drop(&mut self) {
        // SAFETY: the console is open and not used again.
        unsafe { (self.api.close)(self.console) };
    }
}

pub struct Process(OwnedHandle);

impl Process {
    pub fn handle(&self) -> &OwnedHandle {
        &self.0
    }

    pub fn id(&self) -> u32 {
        // SAFETY: the handle is owned.
        unsafe { GetProcessId(self.0.as_raw_handle() as _) }
    }

    /// Waits for the process to end and returns its exit code.
    pub fn wait(&self) -> Option<u32> {
        let mut code = 0;
        let handle = self.0.as_raw_handle() as HANDLE;
        // SAFETY: the handle is owned and `code` is a valid out pointer.
        unsafe {
            WaitForSingleObject(handle, INFINITE);
            (GetExitCodeProcess(handle, &mut code) != 0).then_some(code)
        }
    }
}

fn pipe(buffer: u32) -> io::Result<(OwnedHandle, OwnedHandle)> {
    let (mut read, mut write) = (null_mut(), null_mut());
    // SAFETY: valid out pointers; the handles are owned at once.
    unsafe {
        check(CreatePipe(&mut read, &mut write, null(), buffer))?;
        Ok((
            OwnedHandle::from_raw_handle(read as _),
            OwnedHandle::from_raw_handle(write as _),
        ))
    }
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 {
        Err(io::Error::last_os_error())
    } else {
        Ok(())
    }
}

fn coord(cols: u16, rows: u16) -> COORD {
    COORD {
        X: cols as i16,
        Y: rows as i16,
    }
}

fn wide(s: impl AsRef<OsStr>) -> Vec<u16> {
    s.as_ref().encode_wide().chain([0]).collect()
}

/// Looks a bare name up in PATH, trying the PATHEXT extensions.
fn find_program(command: &CommandBuilder, name: &OsStr) -> OsString {
    let path = command.get_env("PATH").unwrap_or_default().to_owned();
    let extensions = command
        .get_env("PATHEXT")
        .unwrap_or(OsStr::new(".COM;.EXE;.BAT;.CMD"));
    let extensions = extensions.to_string_lossy().into_owned();
    let has_dir = Path::new(name).components().count() > 1;
    let dirs = if has_dir {
        vec![PathBuf::new()]
    } else {
        std::env::split_paths(&path).collect()
    };
    for dir in dirs {
        let exact = dir.join(name);
        if exact.extension().is_some() && exact.is_file() {
            return exact.into();
        }
        for extension in extensions.split(';').filter(|e| !e.is_empty()) {
            let mut candidate = exact.clone().into_os_string();
            candidate.push(extension);
            if Path::new(&candidate).is_file() {
                return candidate;
            }
        }
    }
    name.to_owned()
}

/// Quotes an argument the way the C runtime takes it apart again.
fn quote(arg: &OsStr, line: &mut Vec<u16>) {
    let arg: Vec<u16> = arg.encode_wide().collect();
    let special = |c: &u16| [b' ', b'\t', b'\n', 0x0b, b'"'].map(u16::from).contains(c);
    if !arg.is_empty() && !arg.iter().any(special) {
        line.extend(arg);
        return;
    }
    let (quote, backslash) = (u16::from(b'"'), u16::from(b'\\'));
    line.push(quote);
    let mut backslashes = 0;
    for &c in &arg {
        if c == quote {
            // Doubles the backslashes before it and escapes the quote.
            line.extend(std::iter::repeat_n(backslash, backslashes + 1));
        }
        backslashes = if c == backslash { backslashes + 1 } else { 0 };
        line.push(c);
    }
    line.extend(std::iter::repeat_n(backslash, backslashes));
    line.push(quote);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::ffi::OsStringExt;

    #[test]
    fn arguments_are_quoted_for_the_c_runtime() {
        for (arg, want) in [
            ("plain", "plain"),
            ("", "\"\""),
            ("a b", "\"a b\""),
            (r"C:\a b\", r#""C:\a b\\""#),
            (r#"say "hi""#, r#""say \"hi\"""#),
            (r#"x\" y"#, r#""x\\\" y""#),
        ] {
            let mut line = Vec::new();
            quote(OsStr::new(arg), &mut line);
            assert_eq!(OsString::from_wide(&line), want, "{arg}");
        }
    }

    #[test]
    fn programs_are_found_like_in_a_shell() {
        let cmd = CommandBuilder::new("x");
        let found = |name: &str| {
            find_program(&cmd, OsStr::new(name))
                .to_string_lossy()
                .to_lowercase()
        };
        assert!(found("cmd").ends_with(r"\system32\cmd.exe"));
        assert!(found("cmd.exe").ends_with(r"\system32\cmd.exe"));
        assert_eq!(found(r"C:\Windows\explorer"), r"c:\windows\explorer.exe");
        assert_eq!(found("no-such-program"), "no-such-program");
    }

    #[test]
    fn a_bundled_console_needs_both_files_and_an_absolute_path() {
        assert!(Api::bundled(Path::new("conpty")).is_none());
        assert!(Api::bundled(Path::new(r"C:\Windows")).is_none());
        assert!(!Api::inbox().unwrap().bundled);
    }
}
