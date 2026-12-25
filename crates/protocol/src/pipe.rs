//! Duplex named pipe built on overlapped I/O, so one thread can read while another
//! writes, and either can be interrupted by [`PipeStream::shutdown`].

use crate::win::{self, UserOnly, wide};
use std::io;
use std::os::windows::io::{AsRawHandle, OwnedHandle};
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Storage::FileSystem::*;
use windows_sys::Win32::System::IO::*;
use windows_sys::Win32::System::Pipes::*;
use windows_sys::Win32::System::Threading::*;

/// Kernel buffer per direction, and the most one write call sends. Holds a few output
/// messages, so that both ends can work at the same time.
const BUFFER: u32 = 256 * 1024;

/// One end of a connected pipe. Clones share the connection.
#[derive(Clone)]
pub struct PipeStream(Arc<Inner>);

struct Inner {
    pipe: OwnedHandle,
    /// Signaled once by `shutdown`; never reset.
    closed: OwnedHandle,
    /// Completion events, one per direction. The locks also serialize callers.
    read: Mutex<OwnedHandle>,
    write: Mutex<OwnedHandle>,
    read_timeout_ms: AtomicU32,
}

impl PipeStream {
    fn new(pipe: OwnedHandle) -> io::Result<Self> {
        Ok(Self(Arc::new(Inner {
            pipe,
            closed: win::event()?,
            read: Mutex::new(win::event()?),
            write: Mutex::new(win::event()?),
            read_timeout_ms: AtomicU32::new(INFINITE),
        })))
    }

    /// Opens an existing pipe, refusing one that another user created.
    pub fn connect(name: &str) -> io::Result<Self> {
        let name = wide(name);
        // SAFETY: `name` is NUL-terminated. SECURITY_IDENTIFICATION keeps the
        // server from impersonating us.
        let pipe = unsafe {
            win::own(CreateFileW(
                name.as_ptr(),
                GENERIC_READ | GENERIC_WRITE,
                0,
                null(),
                OPEN_EXISTING,
                FILE_FLAG_OVERLAPPED | SECURITY_SQOS_PRESENT | SECURITY_IDENTIFICATION,
                null_mut(),
            ))
        }?;
        if win::owner_sid(&pipe)? != win::current_user_sid()? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "the session host pipe belongs to another user",
            ));
        }
        Self::new(pipe)
    }

    /// Ends pending and future reads and writes on every clone.
    pub fn shutdown(&self) {
        // SAFETY: the event handle is owned by `self`.
        unsafe { SetEvent(self.0.closed.as_raw_handle() as _) };
    }

    /// Bounds each later read; `None` waits forever.
    pub fn set_read_timeout(&self, timeout: Option<Duration>) {
        let ms = timeout.map_or(INFINITE, |t| {
            t.as_millis().min(u128::from(INFINITE - 1)) as u32
        });
        self.0.read_timeout_ms.store(ms, Ordering::Relaxed);
    }
}

impl io::Read for PipeStream {
    /// The other end closing reads as end of file.
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let event = self.0.read.lock().unwrap_or_else(PoisonError::into_inner);
        let timeout = self.0.read_timeout_ms.load(Ordering::Relaxed);
        let len = buf.len().min(u32::MAX as usize) as u32;
        let ptr = buf.as_mut_ptr();
        let pipe = &self.0.pipe;
        // SAFETY: `overlapped` returns only when the kernel is done with `buf`.
        let r = overlapped(
            pipe,
            &event,
            Some(&self.0.closed),
            timeout,
            |h, ov| unsafe { ReadFile(h, ptr, len, null_mut(), ov) },
        );
        match r {
            Err(e) if e.raw_os_error() == Some(ERROR_BROKEN_PIPE as i32) => Ok(0),
            r => r,
        }
    }
}

impl io::Write for PipeStream {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        let event = self.0.write.lock().unwrap_or_else(PoisonError::into_inner);
        let len = buf.len().min(BUFFER as usize) as u32;
        let pipe = &self.0.pipe;
        // SAFETY: `overlapped` returns only when the kernel is done with `buf`.
        overlapped(
            pipe,
            &event,
            Some(&self.0.closed),
            INFINITE,
            |h, ov| unsafe { WriteFile(h, buf.as_ptr(), len, null_mut(), ov) },
        )
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

/// Starts an overlapped operation and waits for it, for `closed`, or for the
/// timeout. Never returns while the kernel may still touch the operation's buffer.
fn overlapped(
    pipe: &OwnedHandle,
    event: &OwnedHandle,
    closed: Option<&OwnedHandle>,
    timeout_ms: u32,
    start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32,
) -> io::Result<usize> {
    let pipe = pipe.as_raw_handle() as HANDLE;
    let event = event.as_raw_handle() as HANDLE;
    let closed = closed.map(|c| c.as_raw_handle() as HANDLE);
    let mut done = 0u32;
    // SAFETY: zero is a valid OVERLAPPED. Handles are valid for the whole call,
    // and `ov` stays put until GetOverlappedResult has reported completion or
    // cancellation.
    unsafe {
        let mut ov: OVERLAPPED = std::mem::zeroed();
        ov.hEvent = event;
        if closed.is_some_and(|c| WaitForSingleObject(c, 0) == WAIT_OBJECT_0) {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let mut stopped = None;
        if start(pipe, &mut ov) == 0 {
            match GetLastError() {
                ERROR_IO_PENDING => {}
                e => return Err(io::Error::from_raw_os_error(e as i32)),
            }
            let handles = [event, closed.unwrap_or(event)];
            let count = if closed.is_some() { 2 } else { 1 };
            let w = WaitForMultipleObjects(count, handles.as_ptr(), 0, timeout_ms);
            if w != WAIT_OBJECT_0 {
                stopped = Some(if w == WAIT_TIMEOUT {
                    io::ErrorKind::TimedOut
                } else {
                    io::ErrorKind::ConnectionAborted
                });
                CancelIoEx(pipe, &ov);
            }
        }
        if GetOverlappedResult(pipe, &ov, &mut done, 1) == 0 {
            let e = io::Error::last_os_error();
            return Err(stopped.map_or(e, Into::into));
        }
    }
    Ok(done as usize)
}

/// The server side. Holds one unconnected instance at all times.
pub struct PipeListener {
    name: Vec<u16>,
    security: UserOnly,
    next: OwnedHandle,
}

impl PipeListener {
    /// Fails when the name is already served, by anyone.
    pub fn bind(name: &str) -> io::Result<Self> {
        let name = wide(name);
        let security = UserOnly::new()?;
        let next = instance(&name, &security, FILE_FLAG_FIRST_PIPE_INSTANCE)?;
        Ok(Self {
            name,
            security,
            next,
        })
    }

    /// Waits for the next client.
    pub fn accept(&mut self) -> io::Result<PipeStream> {
        let event = win::event()?;
        // SAFETY: `overlapped` keeps the OVERLAPPED alive until completion.
        let r = overlapped(&self.next, &event, None, INFINITE, |h, ov| unsafe {
            match ConnectNamedPipe(h, ov) {
                // The client connected before we asked. Nothing is pending, but
                // the call left the OVERLAPPED saying so.
                0 if GetLastError() == ERROR_PIPE_CONNECTED => {
                    (*ov).Internal = 0;
                    1
                }
                r => r,
            }
        });
        // Replace the instance even after a failed connect: it is spent.
        let fresh = instance(&self.name, &self.security, 0)?;
        let used = std::mem::replace(&mut self.next, fresh);
        r?;
        PipeStream::new(used)
    }
}

fn instance(name: &[u16], security: &UserOnly, extra: u32) -> io::Result<OwnedHandle> {
    let attributes = security.attributes();
    // SAFETY: `name` is NUL-terminated and `attributes` outlives the call.
    unsafe {
        win::own(CreateNamedPipeW(
            name.as_ptr(),
            PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED | extra,
            PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS,
            PIPE_UNLIMITED_INSTANCES,
            BUFFER,
            BUFFER,
            0,
            &attributes,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    fn name(tag: &str) -> String {
        format!(r"\\.\pipe\tessel-test-{}-{tag}", std::process::id())
    }

    #[test]
    fn duplex_while_the_other_side_blocks_in_read() {
        let name = name("duplex");
        let mut listener = PipeListener::bind(&name).unwrap();
        let mut client = PipeStream::connect(&name).unwrap();
        let mut server = listener.accept().unwrap();
        let mut reader = client.clone();
        let t = std::thread::spawn(move || {
            let mut b = [0; 4];
            reader.read_exact(&mut b).unwrap();
            b
        });
        std::thread::sleep(Duration::from_millis(50));
        client.write_all(b"ping").unwrap();
        let mut b = [0; 4];
        server.read_exact(&mut b).unwrap();
        assert_eq!(&b, b"ping");
        server.write_all(b"pong").unwrap();
        assert_eq!(&t.join().unwrap(), b"pong");
        drop(client);
        assert_eq!(server.read(&mut b).unwrap(), 0);
    }

    #[test]
    fn data_written_before_close_is_still_delivered() {
        let name = name("linger");
        let mut listener = PipeListener::bind(&name).unwrap();
        let mut client = PipeStream::connect(&name).unwrap();
        let mut server = listener.accept().unwrap();
        client.write_all(b"last words").unwrap();
        drop(client);
        let mut s = String::new();
        server.read_to_string(&mut s).unwrap();
        assert_eq!(s, "last words");
    }

    #[test]
    fn shutdown_and_timeout_interrupt_a_read() {
        let name = name("shutdown");
        let mut listener = PipeListener::bind(&name).unwrap();
        let client = PipeStream::connect(&name).unwrap();
        let _server = listener.accept().unwrap();
        client.set_read_timeout(Some(Duration::from_millis(20)));
        let e = client.clone().read(&mut [0; 1]).unwrap_err();
        assert_eq!(e.kind(), io::ErrorKind::TimedOut);
        client.set_read_timeout(None);
        let mut reader = client.clone();
        let t = std::thread::spawn(move || reader.read(&mut [0; 1]).unwrap_err().kind());
        std::thread::sleep(Duration::from_millis(50));
        client.shutdown();
        assert_eq!(t.join().unwrap(), io::ErrorKind::ConnectionAborted);
    }

    #[test]
    fn a_name_is_served_once_and_owned_by_the_user() {
        let name = name("once");
        let _listener = PipeListener::bind(&name).unwrap();
        assert!(PipeListener::bind(&name).is_err());
        let client = PipeStream::connect(&name).unwrap();
        assert_eq!(
            win::owner_sid(&client.0.pipe).unwrap(),
            win::current_user_sid().unwrap()
        );
    }

    #[test]
    fn remote_style_paths_are_rejected() {
        let name = name("remote");
        let _listener = PipeListener::bind(&name).unwrap();
        let remote = name.replacen(r"\\.\", r"\\localhost\", 1);
        assert!(PipeStream::connect(&remote).is_err());
        assert!(PipeStream::connect(&name).is_ok());
    }
}
