//! Outbound side of one connected UI.

use protocol::pipe::PipeStream;
use protocol::{HostMsg, SessionId, frame};
use std::collections::VecDeque;
use std::io::Write;
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

pub type ClientId = u64;

/// Producers wait while more than this many bytes are unsent. Everything queued is shown
/// before the effect of a Ctrl+C, so this stays small.
const HIGH_WATER: usize = 512 * 1024;
/// A client that takes nothing for this long while others wait is disconnected.
const STALL_LIMIT: Duration = Duration::from_secs(10);

pub struct ClientOut {
    pub id: ClientId,
    stream: PipeStream,
    queue: Mutex<Queue>,
    changed: Condvar,
}

struct Queue {
    frames: VecDeque<Arc<[u8]>>,
    /// Bytes not yet written, including the frame in progress.
    bytes: usize,
    last_progress: Instant,
    closed: bool,
}

impl ClientOut {
    pub fn start(id: ClientId, stream: PipeStream) -> std::io::Result<Arc<Self>> {
        let client = Arc::new(Self {
            id,
            stream,
            queue: Mutex::new(Queue {
                frames: VecDeque::new(),
                bytes: 0,
                last_progress: Instant::now(),
                closed: false,
            }),
            changed: Condvar::new(),
        });
        let writer = client.clone();
        std::thread::Builder::new()
            .name("client-send".into())
            .spawn(move || writer.run())?;
        Ok(client)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn run(&self) {
        let mut stream = self.stream.clone();
        loop {
            let mut q = self.lock();
            let frame = loop {
                if q.closed {
                    return;
                }
                if let Some(frame) = q.frames.pop_front() {
                    break frame;
                }
                q = self.changed.wait(q).unwrap_or_else(PoisonError::into_inner);
            };
            drop(q);
            let mut rest = &frame[..];
            while !rest.is_empty() {
                match stream.write(rest) {
                    Ok(n) if n > 0 => {
                        rest = &rest[n..];
                        let mut q = self.lock();
                        q.bytes -= n;
                        q.last_progress = Instant::now();
                        self.changed.notify_all();
                    }
                    _ => return self.close(),
                }
            }
        }
    }

    /// Queues without waiting. Callers that produce in bulk use `wait_for_room` first.
    pub fn send_frame(&self, frame: Arc<[u8]>) {
        let mut q = self.lock();
        if q.closed {
            return;
        }
        if q.bytes == 0 {
            q.last_progress = Instant::now();
        }
        q.bytes += frame.len();
        q.frames.push_back(frame);
        self.changed.notify_all();
    }

    pub fn send(&self, msg: &HostMsg) {
        if let Some(frame) = encode(msg) {
            self.send_frame(frame);
        }
    }

    /// Blocks while the client is behind; gives up on it once it stops reading.
    pub fn wait_for_room(&self) {
        let mut q = self.lock();
        while !q.closed && q.bytes > HIGH_WATER {
            let idle = q.last_progress.elapsed();
            if idle >= STALL_LIMIT {
                drop(q);
                return self.close();
            }
            q = self
                .changed
                .wait_timeout(q, STALL_LIMIT - idle)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }

    /// Hangs up and frees everything queued.
    pub fn close(&self) {
        let mut q = self.lock();
        q.closed = true;
        q.frames = VecDeque::new();
        q.bytes = 0;
        self.changed.notify_all();
        drop(q);
        self.stream.shutdown();
    }
}

pub fn encode(msg: &HostMsg) -> Option<Arc<[u8]>> {
    shared(frame::encode(msg))
}

pub fn encode_output(id: SessionId, seq: u64, data: &[u8]) -> Option<Arc<[u8]>> {
    shared(frame::encode_output(id, seq, data))
}

fn shared(frame: std::io::Result<Vec<u8>>) -> Option<Arc<[u8]>> {
    match frame {
        Ok(bytes) => Some(bytes.into()),
        Err(e) => {
            crate::log(&format!("dropped a message: {e}"));
            None
        }
    }
}
