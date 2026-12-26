#![allow(dead_code)]

use protocol::pipe::PipeStream;
use protocol::{ClientMsg, HostMsg, PROTOCOL_VERSION, SessionId, SessionInfo, SpawnSpec, frame};
use std::collections::HashMap;
use std::io::{BufReader, Write};
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::PathBuf;
use std::process::{Child, Command};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};
use term_core::{Block, BlockStatus, Size, Terminal};
use windows_sys::Win32::System::Threading::{
    OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject,
};

pub const LIMIT: Duration = Duration::from_secs(40);
pub const SCROLLBACK: u32 = 20_000;

/// The host under test. The `bundled` test program runs a copy that has the bundled
/// ConPTY beside it.
fn host_exe() -> &'static PathBuf {
    static EXE: OnceLock<PathBuf> = OnceLock::new();
    EXE.get_or_init(|| {
        let exe = PathBuf::from(env!("CARGO_BIN_EXE_tessel-host"));
        if !bundled() {
            return exe;
        }
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("bundled");
        let conpty = concat!(env!("CARGO_MANIFEST_DIR"), "/../../third_party/conpty");
        std::fs::create_dir_all(&dir).unwrap();
        let copy = dir.join("tessel-host.exe");
        std::fs::copy(exe, &copy).unwrap();
        for file in ["conpty.dll", "OpenConsole.exe"] {
            std::fs::copy(PathBuf::from(conpty).join(file), dir.join(file)).unwrap();
        }
        copy
    })
}

pub fn bundled() -> bool {
    env!("CARGO_CRATE_NAME") == "bundled"
}

/// An isolated host. Dropping it kills that process and removes its state.
pub struct Host {
    pub pipe: String,
    pub dir: PathBuf,
    pub process: Child,
}

impl Host {
    pub fn start() -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let tag = format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        );
        let dir = std::env::temp_dir().join(format!("tessel-host-test-{tag}"));
        let pipe = format!("tessel-host-test-{tag}");
        let process = Self::launch(&pipe, &dir);
        Self { pipe, dir, process }
    }

    fn launch(pipe: &str, dir: &PathBuf) -> Child {
        Command::new(host_exe())
            .env("TESSEL_PIPE", pipe)
            .env("TESSEL_STATE_DIR", dir)
            .env("TESSEL_CONFIG", dir.join("config.toml"))
            .env("TESSEL_SAVE_INTERVAL_MS", "500")
            .spawn()
            .unwrap()
    }

    /// Ends the host without warning, as a power cut would, and starts another.
    pub fn crash_and_restart(&mut self) {
        self.process.kill().unwrap();
        self.process.wait().unwrap();
        self.process = Self::launch(&self.pipe, &self.dir);
    }

    pub fn connect(&self) -> Ui {
        connect(&self.pipe)
    }

    /// Waits for the host to end on its own.
    pub fn wait_exit(&mut self) {
        let process = &mut self.process;
        wait_for("the host to exit", || process.try_wait().unwrap());
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        let _ = self.process.kill();
        let _ = self.process.wait();
        for _ in 0..50 {
            if std::fs::remove_dir_all(&self.dir).is_ok() {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
}

pub fn connect(pipe: &str) -> Ui {
    let name = format!(r"\\.\pipe\{pipe}");
    let mut stream = wait_for("the host pipe", || PipeStream::connect(&name).ok());
    stream
        .write_all(
            &frame::encode(&ClientMsg::Hello {
                version: PROTOCOL_VERSION,
            })
            .unwrap(),
        )
        .unwrap();
    let (tx, rx) = channel();
    let input = stream.clone();
    std::thread::spawn(move || {
        let mut r = BufReader::new(input);
        while let Ok(Some(msg)) = frame::read::<HostMsg>(&mut r) {
            if tx.send(msg).is_err() {
                break;
            }
        }
    });
    let mut ui = Ui {
        stream,
        rx,
        panes: HashMap::new(),
        other: Vec::new(),
    };
    ui.wait_msg("Hello", |m| {
        matches!(m, HostMsg::Hello { .. }).then_some(())
    });
    ui
}

/// The UI's copy of a session, built only from the stream.
pub struct Pane {
    pub term: Terminal,
    pub seq: u64,
    pub raw: Vec<u8>,
    pub resizes: Vec<(u16, u16)>,
    pub exited: Option<Option<u32>>,
}

/// A client that checks the stream's order as it reads.
pub struct Ui {
    pub stream: PipeStream,
    rx: Receiver<HostMsg>,
    pub panes: HashMap<SessionId, Pane>,
    other: Vec<HostMsg>,
}

impl Ui {
    pub fn send(&mut self, msg: ClientMsg) {
        self.stream
            .write_all(&frame::encode(&msg).unwrap())
            .unwrap();
    }

    fn pump(&mut self, wait: Duration) {
        let Ok(msg) = self.rx.recv_timeout(wait) else {
            return;
        };
        match msg {
            HostMsg::Snapshot {
                id,
                seq,
                cols,
                rows,
                data,
            } => {
                let mut term = Terminal::new(Size { cols, rows }, SCROLLBACK as usize);
                term.advance(&data);
                let pane = Pane {
                    term,
                    seq,
                    raw: vec![],
                    resizes: vec![],
                    exited: None,
                };
                self.panes.insert(id, pane);
            }
            HostMsg::Output { id, seq, data } => {
                let pane = self
                    .panes
                    .get_mut(&id)
                    .expect("output only after a snapshot");
                assert_eq!(seq, pane.seq + 1, "gap or repeat in the stream");
                pane.seq = seq;
                pane.term.advance(&data);
                pane.raw.extend(data);
            }
            HostMsg::Resized {
                id,
                seq,
                cols,
                rows,
            } => {
                let pane = self
                    .panes
                    .get_mut(&id)
                    .expect("resize only after a snapshot");
                assert_eq!(seq, pane.seq + 1, "gap or repeat in the stream");
                pane.seq = seq;
                pane.term.resize(Size { cols, rows });
                pane.resizes.push((cols, rows));
            }
            HostMsg::Exited { id, code } => {
                self.panes
                    .get_mut(&id)
                    .expect("exit only after a snapshot")
                    .exited = Some(code);
            }
            other => self.other.push(other),
        }
    }

    pub fn wait_msg<T>(&mut self, what: &str, pick: impl Fn(&HostMsg) -> Option<T>) -> T {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some((i, found)) = self
                .other
                .iter()
                .enumerate()
                .find_map(|(i, m)| pick(m).map(|t| (i, t)))
            {
                self.other.remove(i);
                return found;
            }
            assert!(
                Instant::now() < deadline,
                "no {what}; have {:?}",
                self.other
            );
            self.pump(Duration::from_millis(100));
        }
    }

    pub fn wait_pane<T>(
        &mut self,
        id: SessionId,
        what: &str,
        pick: impl Fn(&mut Pane) -> Option<T>,
    ) -> T {
        let deadline = Instant::now() + LIMIT;
        loop {
            if let Some(found) = self.panes.get_mut(&id).and_then(&pick) {
                return found;
            }
            if Instant::now() >= deadline {
                let text = self.panes.get_mut(&id).map(text);
                let raw = self
                    .panes
                    .get(&id)
                    .map(|p| String::from_utf8_lossy(&p.raw).into_owned());
                panic!(
                    "timed out waiting for {what}; raw {raw:?}\nscreen:\n{}",
                    text.unwrap_or_default()
                );
            }
            self.pump(Duration::from_millis(100));
        }
    }

    pub fn create(&mut self, spec: SpawnSpec) -> SessionInfo {
        self.send(ClientMsg::Create { req: 77, spec });
        self.wait_msg("Created", |m| match m {
            HostMsg::Created { req: 77, info } => Some(info.clone()),
            HostMsg::Error { message, .. } => panic!("create failed: {message}"),
            _ => None,
        })
    }

    pub fn attach(&mut self, id: SessionId) {
        self.panes.remove(&id);
        self.send(ClientMsg::Attach { id });
        self.wait_pane(id, "a snapshot", |_| Some(()));
    }

    pub fn list(&mut self) -> Vec<SessionInfo> {
        self.send(ClientMsg::List);
        self.wait_msg("Sessions", |m| match m {
            HostMsg::Sessions(s) => Some(s.clone()),
            _ => None,
        })
    }

    pub fn type_line(&mut self, id: SessionId, line: &str) {
        self.send(ClientMsg::Input {
            id,
            data: format!("{line}\r").into_bytes(),
        });
    }

    /// Runs a command in an integrated shell and returns its finished block.
    pub fn run(&mut self, id: SessionId, line: &str) -> Block {
        let count = |pane: &mut Pane| {
            let finished = |b: &Block| matches!(b.status, BlockStatus::Finished(_));
            pane.term
                .blocks()
                .into_iter()
                .filter(finished)
                .collect::<Vec<_>>()
        };
        self.wait_prompt(id);
        let before = count(self.panes.get_mut(&id).unwrap()).len();
        self.type_line(id, line);
        let block = self.wait_pane(id, line, |pane| {
            let blocks = count(pane);
            (blocks.len() > before).then(|| blocks.last().cloned().unwrap())
        });
        self.wait_prompt(id);
        block
    }

    pub fn wait_prompt(&mut self, id: SessionId) {
        self.wait_pane(id, "a prompt", |pane| {
            let ready = pane
                .term
                .blocks()
                .last()
                .is_some_and(|b| b.status == BlockStatus::Prompt);
            ready.then_some(())
        });
    }
}

/// Screen and scrollback as text.
pub fn text(pane: &mut Pane) -> String {
    pane.term.select_all();
    let text = pane.term.selection_text().unwrap_or_default();
    pane.term.selection_clear();
    text.replace('\r', "")
}

pub fn spec(argv: &[&str]) -> SpawnSpec {
    SpawnSpec {
        argv: argv.iter().map(|s| s.to_string()).collect(),
        cols: 100,
        rows: 30,
        scrollback: SCROLLBACK,
        shell_integration: true,
        ..SpawnSpec::default()
    }
}

pub fn wait_for<T>(what: &str, mut f: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + LIMIT;
    loop {
        if let Some(found) = f() {
            return found;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Holds the process open, so its id cannot be reused meanwhile.
pub struct Watched(OwnedHandle);

pub fn watch(pid: u32) -> Watched {
    // SAFETY: plain call; the result is checked and owned.
    unsafe {
        let handle = OpenProcess(PROCESS_SYNCHRONIZE, 0, pid);
        assert!(!handle.is_null(), "no process {pid}");
        Watched(OwnedHandle::from_raw_handle(handle as _))
    }
}

impl Watched {
    pub fn running(&self) -> bool {
        // SAFETY: the handle is owned.
        unsafe { WaitForSingleObject(self.0.as_raw_handle() as _, 0) != 0 }
    }
}
