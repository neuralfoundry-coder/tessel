//! Prints how fast `Terminal::advance` handles typical output, in MB/s.
//!
//! `cargo run --release -p term-core --example throughput [FILE]...`

use std::fmt::Write as _;
use std::time::{Duration, Instant};

use term_core::{Size, Terminal};

const SIZE: Size = Size {
    cols: 124,
    rows: 38,
};
const SCROLLBACK: usize = 10_000;
const CHUNK: usize = 64 << 10;

fn repeated(line: impl Fn(usize) -> String) -> Vec<u8> {
    let mut text = String::new();
    let mut n = 0;
    while text.len() < 10 << 20 {
        text += &line(n);
        n += 1;
    }
    text.into_bytes()
}

fn main() {
    let mut workloads = vec![
        (
            "ascii lines".to_owned(),
            repeated(|n| format!("{n:08} the quick brown fox jumps over the lazy dog, twice\r\n")),
        ),
        (
            "colored log".to_owned(),
            repeated(|n| {
                format!(
                    "\x1b[3{}m[{n:08}] worker finished a unit of work\x1b[0m\r\n",
                    n % 8
                )
            }),
        ),
        (
            "long lines".to_owned(),
            repeated(|n| format!("{n:08}{}\r\n", "abcdefgh".repeat(120))),
        ),
        (
            "korean".to_owned(),
            repeated(|n| format!("{n} 다람쥐 헌 쳇바퀴에 타고파, 키스의 고유조건은 입술\r\n")),
        ),
        (
            "heavy sgr".to_owned(),
            repeated(|n| {
                let mut line = String::new();
                for i in 0..20 {
                    _ = write!(
                        line,
                        "\x1b[38;2;{};{i};9;1mab\x1b[48;5;{i}mc\x1b[0m",
                        n % 256
                    );
                }
                line + "\r\n"
            }),
        ),
        (
            "full-screen redraw".to_owned(),
            repeated(|n| {
                let row = n % 38 + 1;
                format!("\x1b[{row};1H\x1b[K\x1b[7m {n} \x1b[27m item \x1b[32mok\x1b[39m")
            }),
        ),
        ("short lines".to_owned(), repeated(|_| "y\r\n".to_owned())),
    ];
    for path in std::env::args().skip(1) {
        let bytes = std::fs::read(&path).expect("readable file");
        workloads.push((
            path.rsplit(['/', '\\'])
                .next()
                .unwrap_or_default()
                .to_owned(),
            bytes,
        ));
    }

    for (name, bytes) in &workloads {
        let mut best = Duration::MAX;
        for _ in 0..5 {
            let mut terminal = Terminal::new(SIZE, SCROLLBACK);
            let start = Instant::now();
            for chunk in bytes.chunks(CHUNK) {
                std::hint::black_box(terminal.advance(chunk));
            }
            best = best.min(start.elapsed());
        }
        println!(
            "{name:>20}: {:6.0} MB/s",
            bytes.len() as f64 / 1e6 / best.as_secs_f64()
        );
    }
}
