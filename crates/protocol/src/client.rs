use crate::pipe::PipeStream;
use crate::{ClientMsg, HostMsg, PROTOCOL_VERSION, frame, win};
use anyhow::{Context, bail};
use std::io::{self, BufReader, Write};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use windows_sys::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PIPE_BUSY};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HELLO_TIMEOUT: Duration = Duration::from_secs(5);
/// Unsent bytes above which `send` fails instead of using more memory.
const MAX_QUEUED: usize = 128 * 1024 * 1024;
/// Larger inputs are split, so a big paste never hits the frame limit.
const INPUT_CHUNK: usize = 256 * 1024;
/// How long dropping the last clone may wait for queued messages to be written.
const DROP_FLUSH: Duration = Duration::from_millis(500);

/// A connection to the session host. Clones share it; it closes with the last one.
#[derive(Clone)]
pub struct Client(Arc<Inner>);

struct Inner {
    /// `None` only while dropping.
    tx: Option<Sender<Vec<u8>>>,
    queued: Arc<AtomicUsize>,
    stream: PipeStream,
    closing: Arc<AtomicBool>,
    /// Disconnects when the writer thread ends.
    writer_done: Mutex<Receiver<()>>,
    host_pid: u32,
}

impl Client {
    /// Connects, starting `host_exe` detached if no host is listening, and performs
    /// the Hello exchange. `on_msg` runs on a reader thread; it sees every message
    /// after Hello, then `Disconnected` once if the host goes away.
    pub fn connect_or_spawn(
        host_exe: &Path,
        on_msg: impl Fn(HostMsg) + Send + 'static,
    ) -> anyhow::Result<Client> {
        let name = crate::pipe_name()?;
        let deadline = Instant::now() + CONNECT_TIMEOUT;
        let mut spawned = None;
        loop {
            match open(&name) {
                Ok(Some((stream, pid))) => return Self::start(stream, pid, on_msg),
                // A host that is shutting down hangs up without a Hello.
                Ok(None) => {}
                Err(e) => match e
                    .downcast_ref::<io::Error>()
                    .and_then(io::Error::raw_os_error)
                    .map(|code| code as u32)
                {
                    Some(ERROR_PIPE_BUSY) => {}
                    Some(ERROR_FILE_NOT_FOUND) => {
                        // Racing UIs may each start a host. All but one exit at
                        // once, and so does ours if an old host is still leaving.
                        if spawned.as_ref().is_none_or(win::has_exited) {
                            spawned = Some(win::spawn_detached(host_exe)?);
                        }
                    }
                    _ => return Err(e),
                },
            }
            if Instant::now() >= deadline {
                bail!("the session host did not answer on {name}");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// Process id of the connected host.
    pub fn host_pid(&self) -> u32 {
        self.0.host_pid
    }

    /// Queues a message; never waits for the host.
    pub fn send(&self, msg: ClientMsg) -> anyhow::Result<()> {
        match msg {
            ClientMsg::Input { id, data } if data.len() > INPUT_CHUNK => {
                // Checked up front so that a paste goes out whole or not at all.
                if data.len() + self.0.queued.load(Ordering::Relaxed) > MAX_QUEUED {
                    bail!("too much unsent input");
                }
                for part in data.chunks(INPUT_CHUNK) {
                    self.queue(&ClientMsg::Input {
                        id,
                        data: part.to_vec(),
                    })?;
                }
                Ok(())
            }
            msg => {
                if self.0.queued.load(Ordering::Relaxed) > MAX_QUEUED {
                    bail!("the session host is not reading");
                }
                self.queue(&msg)
            }
        }
    }

    fn queue(&self, msg: &ClientMsg) -> anyhow::Result<()> {
        let bytes = frame::encode(msg)?;
        self.0.queued.fetch_add(bytes.len(), Ordering::Relaxed);
        let tx = self.0.tx.as_ref().expect("present until drop");
        tx.send(bytes).ok().context("the session host is gone")
    }

    fn start(
        stream: PipeStream,
        host_pid: u32,
        on_msg: impl Fn(HostMsg) + Send + 'static,
    ) -> anyhow::Result<Client> {
        let (tx, rx) = channel::<Vec<u8>>();
        let (done, writer_done) = channel::<()>();
        let queued = Arc::new(AtomicUsize::new(0));
        let closing = Arc::new(AtomicBool::new(false));

        let mut out = stream.clone();
        let sent = queued.clone();
        std::thread::Builder::new()
            .name("tessel-send".into())
            .spawn(move || {
                let _done = done;
                for bytes in rx {
                    if out.write_all(&bytes).is_err() {
                        // Wakes the reader, which reports the disconnect.
                        out.shutdown();
                        break;
                    }
                    sent.fetch_sub(bytes.len(), Ordering::Relaxed);
                }
            })?;

        let input = stream.clone();
        let local = closing.clone();
        std::thread::Builder::new()
            .name("tessel-receive".into())
            .spawn(move || {
                let mut r = BufReader::with_capacity(64 * 1024, input.clone());
                while let Ok(Some(msg)) = frame::read::<HostMsg>(&mut r) {
                    on_msg(msg);
                }
                input.shutdown();
                if !local.load(Ordering::Acquire) {
                    on_msg(HostMsg::Disconnected);
                }
            })?;

        Ok(Client(Arc::new(Inner {
            tx: Some(tx),
            queued,
            stream,
            closing,
            writer_done: Mutex::new(writer_done),
            host_pid,
        })))
    }
}

/// Opens the pipe and says Hello. `None` means the host hung up without answering.
fn open(name: &str) -> anyhow::Result<Option<(PipeStream, u32)>> {
    let mut stream = PipeStream::connect(name)?;
    stream.set_read_timeout(Some(HELLO_TIMEOUT));
    let hello = frame::encode(&ClientMsg::Hello {
        version: PROTOCOL_VERSION,
    })?;
    if stream.write_all(&hello).is_err() {
        return Ok(None);
    }
    // Unbuffered on purpose: nothing past Hello may be consumed here.
    match frame::read::<HostMsg>(&mut stream) {
        Ok(None) => Ok(None),
        Ok(Some(HostMsg::Hello { version, pid })) if version == PROTOCOL_VERSION => {
            stream.set_read_timeout(None);
            Ok(Some((stream, pid)))
        }
        Ok(Some(HostMsg::Hello { version, pid })) => bail!(
            "the running session host (pid {pid}) speaks protocol {version}, but this app \
             speaks {PROTOCOL_VERSION}; close its sessions with the matching version first"
        ),
        Ok(Some(_)) => bail!("the session host did not start with Hello"),
        Err(e) if e.kind() == io::ErrorKind::TimedOut => {
            bail!("the session host accepted the connection but does not answer")
        }
        Err(e) => bail!("the session host sent an invalid Hello: {e}"),
    }
}

impl Drop for Inner {
    /// Gives queued messages (a last layout, say) a moment to go out.
    fn drop(&mut self) {
        self.closing.store(true, Ordering::Release);
        self.tx = None;
        if let Ok(done) = self.writer_done.get_mut() {
            let _ = done.recv_timeout(DROP_FLUSH);
        }
        self.stream.shutdown();
    }
}
