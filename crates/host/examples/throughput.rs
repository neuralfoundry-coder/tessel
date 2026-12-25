//! Measures each stage of the output path separately.
//!
//! throughput FILE raw|parse [--conpty DIR] [--buffer KIB] [--read KIB]
//! throughput FILE pipe|full|latency --host tessel-host.exe [--slow MB/S] [--queue N]
//!
//! A child writes FILE three times per round, 64 KiB at a time, like a program
//! printing a log. "accepted" is until its last write returns; "drained" is until the
//! last byte has been handled at the measured stage.

#[path = "../src/pty.rs"]
#[allow(dead_code)]
mod pty;

use portable_pty::CommandBuilder;
use protocol::{Client, ClientMsg, HostMsg, SpawnSpec};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::channel;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use term_core::{Event, Size, Terminal};

const ROUNDS: usize = 6;
const COLS: u16 = 124;
const ROWS: u16 = 38;
/// Printed by the child after each round.
const END: &[u8] = b"~round~";

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let option = |name: &str| {
        args.iter()
            .position(|a| a == name)
            .map(|i| args[i + 1].clone())
    };
    let file = &args[1];
    let kib = |name, default: usize| option(name).map_or(default, |v| v.parse().unwrap()) * 1024;
    match args[2].as_str() {
        "write" => write(file, Path::new(&args[3])),
        // Until Ctrl+C. Much faster than `type`, whose small writes leave queues empty.
        "flood" => {
            let data = std::fs::read(file).unwrap();
            let mut out = std::fs::OpenOptions::new()
                .write(true)
                .open("CONOUT$")
                .unwrap();
            loop {
                data.chunks(65536).for_each(|c| out.write_all(c).unwrap());
            }
        }
        "vt" => {
            let data = std::fs::read(file).unwrap();
            for _ in 0..ROUNDS {
                let mut term = Terminal::new(
                    Size {
                        cols: COLS,
                        rows: ROWS,
                    },
                    10_000,
                );
                let started = Instant::now();
                (0..3).for_each(|_| {
                    data.chunks(kib("--read", 64))
                        .for_each(|c| _ = term.advance(c))
                });
                report("advance only", data.len() * 3, started.elapsed(), None);
            }
        }
        stage @ ("raw" | "parse") => {
            let api = match option("--conpty") {
                Some(dir) => pty::Api::bundled(Path::new(&dir)).expect("no ConPTY there"),
                None => pty::Api::inbox().unwrap(),
            };
            direct(
                file,
                stage == "parse",
                &Arc::new(api),
                kib("--buffer", 128),
                kib("--read", 128),
            );
        }
        stage => {
            let number = |name| option(name).and_then(|v| v.parse::<usize>().ok());
            let host = PathBuf::from(option("--host").unwrap());
            through_host(
                file,
                stage,
                &host,
                number("--slow"),
                number("--queue").unwrap_or(64),
            );
        }
    }
}

fn report(what: &str, bytes: usize, drained: Duration, accepted: Option<f64>) {
    let mbs = |s: f64| bytes as f64 / 1e6 / s;
    let accepted = accepted.map_or(String::new(), |ms| {
        format!("   accepted {ms:5.0} ms {:5.0} MB/s", mbs(ms / 1e3))
    });
    let ms = drained.as_secs_f64() * 1e3;
    println!(
        "{what}: drained {ms:5.0} ms {:5.0} MB/s{accepted}",
        mbs(ms / 1e3)
    );
}

/// The child: waits for a line on stdin before each round.
fn write(file: &str, log: &Path) {
    let data = std::fs::read(file).unwrap();
    let mut out = std::fs::OpenOptions::new()
        .write(true)
        .open("CONOUT$")
        .unwrap();
    let mut log = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .unwrap();
    loop {
        let mut line = String::new();
        if std::io::stdin().read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        let started = Instant::now();
        for _ in 0..3 {
            for chunk in data.chunks(65536) {
                out.write_all(chunk).unwrap();
            }
        }
        let ms = started.elapsed().as_secs_f64() * 1e3;
        out.write_all(END).unwrap();
        out.write_all(b"\r\n").unwrap();
        writeln!(log, "{ms}").unwrap();
    }
}

struct Child {
    argv: Vec<String>,
    log: PathBuf,
}

fn child(file: &str) -> Child {
    let log = std::env::temp_dir().join(format!("tessel-throughput-{}.log", std::process::id()));
    let _ = std::fs::remove_file(&log);
    let exe = std::env::current_exe()
        .unwrap()
        .to_string_lossy()
        .into_owned();
    let argv = vec![
        exe,
        file.into(),
        "write".into(),
        log.to_string_lossy().into_owned(),
    ];
    Child { argv, log }
}

impl Child {
    fn accepted(&self, round: usize) -> Option<f64> {
        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            let log = std::fs::read_to_string(&self.log).unwrap_or_default();
            if let Some(line) = log.lines().nth(round) {
                return line.parse().ok();
            }
            if Instant::now() > deadline {
                return None;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Child {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.log);
    }
}

/// Finds END in a stream of chunks.
#[derive(Default)]
struct Finder(Vec<u8>);

impl Finder {
    fn found(&mut self, chunk: &[u8]) -> bool {
        self.0
            .extend_from_slice(&chunk[chunk.len().saturating_sub(256)..]);
        let hit = self.0.windows(END.len()).any(|w| w == END);
        let keep = if hit {
            0
        } else {
            self.0.len().min(END.len() - 1)
        };
        self.0.drain(..self.0.len() - keep);
        hit
    }
}

fn direct(file: &str, parse: bool, api: &Arc<pty::Api>, buffer: usize, read: usize) {
    let bytes = std::fs::metadata(file).unwrap().len() as usize * 3;
    let child = child(file);
    let mut command = CommandBuilder::new(&child.argv[0]);
    command.args(&child.argv[1..]);
    let mut p = pty::Pty::start(api, COLS, ROWS, buffer as u32, &command).unwrap();
    let mut term = Terminal::new(
        Size {
            cols: COLS,
            rows: ROWS,
        },
        10_000,
    );
    let mut buf = vec![0; read];
    let mut handle = |p: &mut pty::Started, reads: &mut (usize, usize)| {
        let n = p.output.read(&mut buf).unwrap();
        *reads = (reads.0 + 1, reads.1 + n);
        let chunk = &buf[..n];
        if parse || reads.0 < 20 {
            for event in term.advance(chunk) {
                if let Event::PtyWrite(reply) = event {
                    p.input.write_all(&reply).unwrap();
                }
            }
        }
        let mut finder = Finder::default();
        finder.found(chunk)
    };
    // Startup queries are answered above.
    let mut reads = (0, 0);
    let deadline = Instant::now() + Duration::from_millis(100);
    handle(&mut p, &mut reads);
    std::thread::sleep(deadline.saturating_duration_since(Instant::now()));
    for round in 0..ROUNDS {
        let mut reads = (if parse { 0 } else { 20 }, 0);
        let first = reads.0;
        let started = Instant::now();
        p.input.write_all(b"\r").unwrap();
        while !handle(&mut p, &mut reads) {}
        let took = started.elapsed();
        report(
            if parse { "conpty+parse" } else { "conpty raw" },
            bytes,
            took,
            child.accepted(round),
        );
        let n = reads.0 - first;
        println!(
            "    {n} reads, {} bytes each, {} bytes out",
            reads.1 / n,
            reads.1
        );
    }
    drop(p.pty);
}

/// slow limits the client to that many MB/s; queue is its message queue.
fn through_host(file: &str, stage: &str, host: &Path, slow: Option<usize>, queue: usize) {
    let tag = format!("tessel-throughput-{}", std::process::id());
    let dir = std::env::temp_dir().join(&tag);
    // SAFETY: no other thread is running yet.
    unsafe {
        std::env::set_var("TESSEL_PIPE", &tag);
        std::env::set_var("TESSEL_STATE_DIR", &dir);
    }
    let (tx, rx) = channel();
    // Like the UI: a bounded queue between the reader thread and the parser.
    let (work_tx, work) = std::sync::mpsc::sync_channel::<HostMsg>(queue);
    let client = Client::connect_or_spawn(host, move |msg| _ = work_tx.send(msg)).unwrap();
    let parse = stage != "pipe";
    let last = Arc::new(Mutex::new(Instant::now()));
    let last_output = last.clone();
    std::thread::spawn(move || {
        let mut term = Terminal::new(
            Size {
                cols: COLS,
                rows: ROWS,
            },
            10_000,
        );
        let mut finder = Finder::default();
        let mut messages = 0;
        for msg in work {
            match msg {
                HostMsg::Output { data, .. } => {
                    messages += 1;
                    if let Some(rate) = slow {
                        let until =
                            Instant::now() + Duration::from_micros((data.len() / rate) as u64);
                        while Instant::now() < until {
                            std::hint::spin_loop();
                        }
                    }
                    if parse {
                        term.advance(&data);
                    }
                    if finder.found(&data) {
                        _ = tx.send((Instant::now(), messages, None));
                        messages = 0;
                    }
                    *last_output.lock().unwrap() = Instant::now();
                }
                HostMsg::Created { info, .. } => _ = tx.send((Instant::now(), 0, Some(info.id))),
                HostMsg::Error { message, .. } => panic!("{message}"),
                _ => {}
            }
        }
    });
    let bytes = std::fs::metadata(file).unwrap().len() as usize * 3;
    let child = child(file);
    let argv = if stage == "latency" {
        vec!["cmd.exe".into()]
    } else {
        child.argv.clone()
    };
    let spec = SpawnSpec {
        argv,
        cols: COLS,
        rows: ROWS,
        scrollback: 10_000,
        ..Default::default()
    };
    client.send(ClientMsg::Create { req: 1, spec }).unwrap();
    let id = rx.recv().unwrap().2.unwrap();
    client.send(ClientMsg::Attach { id }).unwrap();
    std::thread::sleep(Duration::from_millis(800));
    let input = |data: &str| {
        client
            .send(ClientMsg::Input {
                id,
                data: data.into(),
            })
            .unwrap()
    };
    if stage == "latency" {
        // Time from Ctrl+C until the UI has parsed the last of the flood.
        for _ in 0..ROUNDS {
            input(&format!("\"{}\" \"{file}\" flood\r", child.argv[0]));
            std::thread::sleep(Duration::from_millis(1500));
            assert!(
                last.lock().unwrap().elapsed() < Duration::from_millis(100),
                "no flood"
            );
            let started = Instant::now();
            input("\x03");
            let ended = loop {
                std::thread::sleep(Duration::from_millis(20));
                let last = *last.lock().unwrap();
                if last.elapsed() > Duration::from_millis(400) {
                    break last;
                }
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "Ctrl+C had no effect"
                );
            };
            let ms = ended.saturating_duration_since(started).as_secs_f64() * 1e3;
            println!("Ctrl+C latency: {ms:.0} ms");
        }
    } else {
        for round in 0..ROUNDS {
            let started = Instant::now();
            input("\r");
            let (at, messages, _) = rx.recv().unwrap();
            let what = if parse {
                "host+client parse"
            } else {
                "host+pipe, discard"
            };
            report(what, bytes, at - started, child.accepted(round));
            println!("    {messages} messages");
        }
    }
    client.send(ClientMsg::CloseAll).unwrap();
    std::thread::sleep(Duration::from_millis(300));
    drop(client);
    std::thread::sleep(Duration::from_millis(1500));
    let _ = std::fs::remove_dir_all(&dir);
}
