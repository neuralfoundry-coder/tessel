//! One shell in a ConPTY, its authoritative terminal, and its ordered stream.

use crate::client::{ClientId, ClientOut, encode, encode_output};
use crate::job::Job;
use crate::pty::{Api, Process, Pty, Started};
use crate::shell;
use crate::store::Saved;
use anyhow::{Context, Result};
use portable_pty::CommandBuilder;
use protocol::{HostMsg, SessionId, SessionInfo, SpawnSpec, frame};
use std::fs::File;
use std::io::{Read, Write};
use std::os::windows::io::AsRawHandle;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;
use term_core::{BlockStatus, Event, Size, Terminal};

/// Input the shell has not read yet. More than this is refused.
const MAX_INPUT: usize = 64 * 1024 * 1024;
/// Most output handled at once. What arrives while the last chunk is being parsed forms
/// the next one, so messages grow with the load and stay small without it.
const READ_CHUNK: usize = 128 * 1024;
/// Output the console may produce ahead of us.
const PTY_BUFFER: u32 = 128 * 1024;
/// How long to wait for the last output after the shell has ended.
const DRAIN_LIMIT: Duration = Duration::from_secs(3);
const MAX_SCROLLBACK: u32 = 1_000_000;

pub struct Session {
    pub id: SessionId,
    pid: Option<u32>,
    inner: Mutex<Inner>,
    /// Taken when the shell ends. Also serializes resizes. Lock before `inner`.
    pty: Mutex<Option<Pty>>,
    input: Sender<Vec<u8>>,
    input_queued: Arc<AtomicUsize>,
    job: Option<Job>,
}

struct Inner {
    term: Terminal,
    spec: SpawnSpec,
    seq: u64,
    title: String,
    cwd: Option<String>,
    exit: Option<Option<u32>>,
    clients: Vec<Arc<ClientOut>>,
}

/// Earlier output for a new session to continue from.
pub struct Restore {
    pub saved: Saved,
    pub scrollback: u32,
}

impl Session {
    /// Starts the shell. `on_exit` runs once, after the last output was sent.
    pub fn spawn(
        id: SessionId,
        mut spec: SpawnSpec,
        restore: Option<Restore>,
        console: &Arc<Api>,
        on_exit: impl FnOnce() + Send + 'static,
    ) -> Result<Arc<Session>> {
        let size = clamp(
            if spec.cols == 0 { 80 } else { spec.cols },
            if spec.rows == 0 { 24 } else { spec.rows },
        );
        (spec.cols, spec.rows) = (size.cols, size.rows);
        // A snapshot only fits a terminal with at least the scrollback it came from,
        // here and in the UI, which learns the value from `SessionInfo::spec`.
        let floor = restore.as_ref().map_or(0, |r| r.scrollback);
        spec.scrollback = spec.scrollback.max(floor).min(MAX_SCROLLBACK);
        spec.restore_from = None;
        if spec.argv.is_empty() {
            spec.argv = vec!["powershell.exe".into()];
        }
        let term = match restore {
            Some(r) => restored_terminal(&r.saved, size, spec.scrollback),
            None => Terminal::new(size, spec.scrollback as usize),
        };

        let Started {
            pty,
            input: input_pipe,
            output,
            process,
        } = Pty::start(console, size.cols, size.rows, PTY_BUFFER, &command(&spec))?;
        let job = Job::around(process.handle().as_raw_handle());
        if let Err(e) = &job {
            crate::log(&format!("session {id}: no job object: {e}"));
        }

        let (input, input_rx) = channel();
        let title = Path::new(&spec.argv[0])
            .file_stem()
            .map_or(String::new(), |s| s.to_string_lossy().into_owned());
        let cwd = spec
            .cwd
            .clone()
            .filter(|d| Path::new(d).is_dir())
            .or_else(|| std::env::var("USERPROFILE").ok());
        let session = Arc::new(Session {
            id,
            pid: Some(process.id()),
            inner: Mutex::new(Inner {
                term,
                spec,
                seq: 0,
                title,
                cwd,
                exit: None,
                clients: Vec::new(),
            }),
            pty: Mutex::new(Some(pty)),
            input,
            input_queued: Arc::new(AtomicUsize::new(0)),
            job: job.ok(),
        });

        let threads = session.start_threads(output, input_pipe, input_rx, process, on_exit);
        if threads.is_err() {
            session.kill();
        }
        threads.context("could not start session threads")?;
        Ok(session)
    }

    fn start_threads(
        self: &Arc<Self>,
        mut output: File,
        mut input_pipe: File,
        input: Receiver<Vec<u8>>,
        process: Process,
        on_exit: impl FnOnce() + Send + 'static,
    ) -> std::io::Result<()> {
        let thread = |name: &str| std::thread::Builder::new().name(format!("{name}-{}", self.id));

        let queued = self.input_queued.clone();
        thread("input").spawn(move || {
            for data in input {
                // Keep draining after an error, so the count stays right.
                let _ = input_pipe.write_all(&data);
                queued.fetch_sub(data.len(), Ordering::Relaxed);
            }
        })?;

        let (drained_tx, drained) = channel::<()>();
        let session = self.clone();
        thread("output").spawn(move || {
            let _drained = drained_tx;
            let mut buf = vec![0; READ_CHUNK];
            loop {
                session.wait_for_clients();
                match output.read(&mut buf) {
                    Ok(n) if n > 0 => session.feed(&buf[..n]),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                    _ => break,
                }
            }
        })?;

        let session = self.clone();
        thread("wait").spawn(move || {
            let code = process.wait();
            // Closing the console ends whatever is still attached to it and lets the
            // output reach its end.
            let pty = session
                .pty
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
            drop(pty);
            let _ = drained.recv_timeout(DRAIN_LIMIT);
            session.finish(code);
            on_exit();
        })?;
        Ok(())
    }

    fn lock(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Slows the shell down to the pace of its slowest attached client.
    fn wait_for_clients(&self) {
        let clients = self.lock().clients.clone();
        for client in clients {
            client.wait_for_room();
        }
    }

    fn feed(&self, data: &[u8]) {
        let mut inner = self.lock();
        if inner.exit.is_some() {
            return;
        }
        // Sent first, so that clients parse it at the same time as we do. The lock keeps
        // an attaching client from seeing the state in between.
        inner.emit(|seq| encode_output(self.id, seq, data));
        let events = inner.guarded(|term| term.advance(data)).unwrap_or_default();
        for event in events {
            match event {
                Event::PtyWrite(reply) => _ = self.write(reply),
                Event::Title(title) => inner.title = title,
                Event::Cwd(cwd) => inner.cwd = Some(cwd),
                Event::Bell | Event::ClipboardStore(_) | Event::BlocksChanged => {}
            }
        }
    }

    fn finish(&self, code: Option<u32>) {
        let mut inner = self.lock();
        inner.exit = Some(code);
        inner.broadcast(encode(&HostMsg::Exited { id: self.id, code }));
    }

    /// Queues input for the shell; false if too much is waiting already.
    pub fn write(&self, data: Vec<u8>) -> bool {
        let len = data.len();
        if self.input_queued.fetch_add(len, Ordering::Relaxed) + len > MAX_INPUT {
            self.input_queued.fetch_sub(len, Ordering::Relaxed);
            return false;
        }
        self.input.send(data).is_ok()
    }

    pub fn resize(&self, cols: u16, rows: u16) -> Result<()> {
        let size = clamp(cols, rows);
        let pty = self.pty.lock().unwrap_or_else(PoisonError::into_inner);
        let Some(pty) = pty.as_ref() else {
            return Ok(());
        };
        {
            let mut inner = self.lock();
            if inner.term.size() == size {
                return Ok(());
            }
            inner.guarded(|term| term.resize(size));
            (inner.spec.cols, inner.spec.rows) = (size.cols, size.rows);
            let (id, Size { cols, rows }) = (self.id, size);
            inner.emit(|seq| {
                encode(&HostMsg::Resized {
                    id,
                    seq,
                    cols,
                    rows,
                })
            });
        }
        // After the event, so that output for the new size always follows it, and
        // without `inner`, because the console may first need its output read.
        pty.resize(size.cols, size.rows)
    }

    /// Sends the current state and everything after it, with no gap in between.
    pub fn attach(&self, client: &Arc<ClientOut>) {
        let mut inner = self.lock();
        let Saved { cols, rows, data } = inner.snapshot();
        client.send(&HostMsg::Snapshot {
            id: self.id,
            seq: inner.seq,
            cols,
            rows,
            data,
        });
        if let Some(code) = inner.exit {
            client.send(&HostMsg::Exited { id: self.id, code });
        } else if !inner.clients.iter().any(|c| c.id == client.id) {
            inner.clients.push(client.clone());
        }
    }

    pub fn detach(&self, client: ClientId) {
        self.lock().clients.retain(|c| c.id != client);
    }

    /// Ends the shell and its console programs, not GUI ones. `on_exit` still runs.
    pub fn kill(&self) {
        if let Some(job) = &self.job {
            job.end_console_programs();
        } else {
            // Without a job, closing the console ends everything attached to it.
            self.pty
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .take();
        }
    }

    pub fn alive(&self) -> bool {
        self.lock().exit.is_none()
    }

    pub fn info(&self) -> SessionInfo {
        let inner = self.lock();
        SessionInfo {
            id: self.id,
            pid: self.pid,
            title: inner.title.clone(),
            cwd: inner.cwd.clone(),
            spec: inner.spec.clone(),
            alive: inner.exit.is_none(),
        }
    }

    /// The state to save, unless nothing happened since `saved_seq`.
    pub fn snapshot_since(&self, saved_seq: Option<u64>) -> Option<(u64, Saved)> {
        let mut inner = self.lock();
        (saved_seq != Some(inner.seq)).then(|| (inner.seq, inner.snapshot()))
    }
}

impl Inner {
    /// Sends the next message of the stream to everyone attached.
    fn emit(&mut self, frame: impl FnOnce(u64) -> Option<Arc<[u8]>>) {
        self.seq += 1;
        if !self.clients.is_empty() {
            self.broadcast(frame(self.seq));
        }
    }

    fn broadcast(&self, frame: Option<Arc<[u8]>>) {
        if let Some(frame) = frame {
            for client in &self.clients {
                client.send_frame(frame.clone());
            }
        }
    }

    /// Runs a terminal operation. If it panics, the shell goes on with an empty
    /// terminal rather than freezing.
    fn guarded<T>(&mut self, f: impl FnOnce(&mut Terminal) -> T) -> Option<T> {
        let result = catch_unwind(AssertUnwindSafe(|| f(&mut self.term)));
        if result.is_err() {
            crate::log("the terminal failed and was reset");
            let size = Size {
                cols: self.spec.cols,
                rows: self.spec.rows,
            };
            self.term = Terminal::new(size, self.spec.scrollback as usize);
        }
        result.ok()
    }

    fn snapshot(&mut self) -> Saved {
        // Leaves room for the other fields of the message.
        const LIMIT: usize = frame::MAX_FRAME - 1024;
        let scrollback = self.spec.scrollback as usize;
        let data = self.guarded(|term| {
            let mut data = term.snapshot();
            if data.len() > LIMIT {
                // Too big to send: keep the screen, drop the history.
                let mut copy = Terminal::new(term.size(), scrollback);
                copy.advance(&data);
                copy.advance(b"\x1b[3J");
                data = copy.snapshot();
            }
            data
        });
        let Size { cols, rows } = self.term.size();
        Saved {
            cols,
            rows,
            data: data.unwrap_or_default(),
        }
    }
}

fn clamp(cols: u16, rows: u16) -> Size {
    Size {
        cols: cols.clamp(2, 2000),
        rows: rows.clamp(1, 2000),
    }
}

/// Shows saved output in a terminal that is ready for a new shell.
fn restored_terminal(saved: &Saved, size: Size, scrollback: u32) -> Terminal {
    let old = clamp(saved.cols, saved.rows);
    let fresh = || Terminal::new(size, scrollback as usize);
    catch_unwind(|| {
        let mut term = Terminal::new(old, scrollback as usize);
        term.advance(&saved.data);
        // Abort any unfinished sequence, then undo whatever the old programs set.
        term.advance(b"\x18");
        if term.modes().alt_screen {
            term.advance(b"\x1b[?1049l");
        }
        term.advance(
            b"\x1b7\x1b[?6l\x1b[r\x1b8\x1b[0m\x1b]8;;\x07\x1b(B\x1b)B\x0f\x1b[4l\x1b[20l\x1b>\
              \x1b[?1l\x1b[?7h\x1b[?25h\x1b[?1000l\x1b[?1002l\x1b[?1003l\x1b[?1004l\x1b[?1005l\
              \x1b[?1006l\x1b[?1007h\x1b[?2004l\x1b[?2026l\x1b[0 q",
        );
        if term
            .blocks()
            .last()
            .is_some_and(|b| b.status == BlockStatus::Running)
        {
            term.advance(b"\x1b]133;D\x07");
        }
        if term.frame().cursor.is_none_or(|c| c.pos.col != 0) {
            term.advance(b"\r\n");
        }
        term.resize(size);
        term
    })
    .unwrap_or_else(|_| fresh())
}

fn command(spec: &SpawnSpec) -> CommandBuilder {
    let mut cmd = CommandBuilder::new(&spec.argv[0]);
    cmd.args(&spec.argv[1..]);
    if let Some(cwd) = &spec.cwd {
        cmd.cwd(cwd);
    } else {
        cmd.args(shell::wsl_home(&spec.argv));
    }
    cmd.env_remove("TESSEL_PIPE");
    cmd.env_remove("TESSEL_STATE_DIR");
    cmd.env("TERM_PROGRAM", "Tessel");
    cmd.env("TERM_PROGRAM_VERSION", env!("CARGO_PKG_VERSION"));
    cmd.env("COLORTERM", "truecolor");
    let shared = protocol::vars::load().unwrap_or_else(|e| {
        crate::log(&format!("{e:#}"));
        Vec::new()
    });
    // A profile's own variables win over the shared ones.
    for (name, value) in shared.iter().chain(&spec.env) {
        cmd.env(name, value);
    }
    if spec.shell_integration {
        let lookup = |name: &str| cmd.get_env(name).map(|v| v.to_string_lossy().into_owned());
        let injection = shell::integrate(&spec.argv, lookup);
        cmd.args(injection.args);
        for (name, value) in injection.env {
            cmd.env(name, value);
        }
    }
    let names = shared
        .iter()
        .chain(&spec.env)
        .map(|(name, _)| name.as_str());
    let current = cmd
        .get_env("WSLENV")
        .map(|v| v.to_string_lossy().into_owned());
    if let Some(list) = shell::wsl_export(&spec.argv, names, current) {
        cmd.env("WSLENV", list);
    }
    cmd
}
