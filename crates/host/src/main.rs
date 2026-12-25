//! Tessel session host: owns the shells, so they outlive the UI.

#![windows_subsystem = "windows"]

mod client;
mod job;
mod pty;
mod server;
mod session;
mod shell;
mod store;
mod win;

use anyhow::{Context, Result};
use protocol::pipe::PipeListener;
use server::Server;
use std::fs::{File, OpenOptions};
use std::io::Write;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use store::Store;

const MAX_LOG: u64 = 256 * 1024;

static LOG: OnceLock<Mutex<File>> = OnceLock::new();

/// For lifecycle and errors only. Never pass anything a shell printed or was sent,
/// nor command lines, titles, or directories.
fn log(message: &str) {
    if let Some(Ok(mut file)) = LOG.get().map(Mutex::lock) {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let _ = writeln!(file, "{now} [{}] {message}", std::process::id());
    }
}

fn main() {
    if let Err(e) = run() {
        log(&format!("fatal: {e:#}"));
        std::process::exit(1);
    }
    // Skips waiting for threads that block on pipes.
    std::process::exit(0);
}

fn run() -> Result<()> {
    let dir = protocol::state_dir()?;
    let name = protocol::pipe_name()?;
    let Some(store) = Store::open(dir.clone())? else {
        // Another host got here first; the UI finds it by the pipe.
        return Ok(());
    };
    let path = dir.join("host.log");
    if path.metadata().is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = std::fs::remove_file(&path);
    }
    if let Ok(file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = LOG.set(Mutex::new(file));
    }
    // The default hook would include the message, which may quote shell contents.
    std::panic::set_hook(Box::new(|info| {
        if let Some(at) = info.location() {
            log(&format!("panic at {}:{}", at.file(), at.line()));
        }
    }));
    pty::enable_ctrl_c();
    // Do not pin the directory the UI was started from.
    if let Some(root) = std::env::var_os("SystemRoot") {
        let _ = std::env::set_current_dir(root);
    }

    let listener = bind(&name)?;
    let console = pty::Api::best()?;
    log(if console.bundled {
        "started, bundled ConPTY"
    } else {
        "started, inbox ConPTY"
    });
    let server = Server::new(store, console);

    let on_end = server.clone();
    win::on_end_session(move || on_end.end_session());
    let saver = server.clone();
    std::thread::Builder::new()
        .name("save".into())
        .spawn(move || saver.keep_saved())?;
    let accepting = server.clone();
    std::thread::Builder::new()
        .name("listen".into())
        .spawn(move || accepting.listen(listener))?;

    server.run_until_idle();
    log("nothing left to do");
    Ok(())
}

/// This is the only host for the state directory, but a UI that has yet to notice the
/// end of the previous host can keep the pipe name alive for a moment.
fn bind(name: &str) -> Result<PipeListener> {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        match PipeListener::bind(name) {
            Ok(listener) => return Ok(listener),
            Err(e) if Instant::now() >= deadline => {
                return Err(e).context("the pipe name is taken");
            }
            Err(_) => std::thread::sleep(Duration::from_millis(50)),
        }
    }
}
