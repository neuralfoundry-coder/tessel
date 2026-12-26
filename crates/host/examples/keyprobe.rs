//! Shows how ConPTY passes keyboard protocols on, in both directions.
//!
//! keyprobe CONPTY_DIR PROGRAM [ARGS...]
//!
//! Starts PROGRAM, sends a few encodings of Shift+Enter two seconds apart, and prints
//! every escape sequence that arrives. PROGRAM should print the bytes that it reads;
//! `keyprobe child` does that as a native program.

#[path = "../src/pty.rs"]
#[allow(dead_code)]
mod pty;

use portable_pty::CommandBuilder;
use std::io::{Read, Write};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;
use windows_sys::Win32::System::Console::*;

fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args[1] == "child" {
        return child();
    }
    let api = Arc::new(pty::Api::bundled(Path::new(&args[1])).expect("no ConPTY there"));
    let mut command = CommandBuilder::new(&args[2]);
    command.args(&args[3..]);
    let started = pty::Pty::start(&api, 100, 30, 65536, &command).unwrap();
    let (mut input, mut output) = (started.input, started.output);
    // The console asks for the cursor position before it does anything else.
    input.write_all(b"\x1b[1;1R").unwrap();
    std::thread::spawn(move || {
        let mut buffer = [0; 65536];
        while let Ok(n @ 1..) = output.read(&mut buffer) {
            println!("<- {:?}", String::from_utf8_lossy(&buffer[..n]));
        }
    });
    std::thread::sleep(Duration::from_secs(4));
    for keys in [
        "\r",
        "\x1b\r",
        "\x1b[13;2u",
        "\x1b[13;28;13;1;16;1_\x1b[13;28;13;0;16;1_",
        "\x1b[27u",
        "\x1b[99;5u",
        "\x03",
        "q",
    ] {
        println!("-> {keys:?}");
        input.write_all(keys.as_bytes()).unwrap();
        std::thread::sleep(Duration::from_secs(1));
    }
}

fn child() {
    // SAFETY: plain console calls on the standard handles.
    unsafe {
        let (stdin, stdout) = (
            GetStdHandle(STD_INPUT_HANDLE),
            GetStdHandle(STD_OUTPUT_HANDLE),
        );
        SetConsoleMode(stdin, ENABLE_VIRTUAL_TERMINAL_INPUT);
        SetConsoleMode(
            stdout,
            ENABLE_PROCESSED_OUTPUT | ENABLE_VIRTUAL_TERMINAL_PROCESSING,
        );
    }
    print!("\x1b[?u\x1b[>1u\x1b[?u\x1b[c");
    std::io::stdout().flush().unwrap();
    let mut buffer = [0; 256];
    while let Ok(n @ 1..) = std::io::stdin().read(&mut buffer) {
        println!("got {:?}\r", String::from_utf8_lossy(&buffer[..n]));
        if buffer[..n].contains(&b'q') {
            break;
        }
    }
    print!("\x1b[<u");
}
