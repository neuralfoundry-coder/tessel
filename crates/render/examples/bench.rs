//! Times `Renderer::prepare` on a full 300x80 frame.
//! `cargo run -p render --example bench --release`

#[path = "../tests/common/mod.rs"]
mod common;

use std::time::{Duration, Instant};

use common::{Gpu, blank, put};
use render::{FontConfig, PaneView, Rect, Renderer, Theme};
use term_core::{Color, Frame, flags};

/// Every cell inked. `varied` also changes colors and styles constantly and mixes in
/// Korean and block characters.
fn full(varied: bool, shift: usize) -> Frame {
    let mut f = blank(300, 80);
    let text: Vec<char> = if varied {
        "fnmain(){한글출력│letx=42;█▓▒}가나다라마바사"
            .chars()
            .collect()
    } else {
        ('!'..='~').collect()
    };
    for row in 0..80 {
        let mut col = 0;
        while col < 299 {
            let i = shift + usize::from(row) * 31 + usize::from(col);
            col = put(&mut f, row, col, &text[i % text.len()].to_string(), |c| {
                if varied {
                    c.fg = Color::Rgb(i as u8 | 128, (i * 7) as u8, 200);
                    c.bg = Color::Indexed((i % 256) as u8);
                    c.flags = [0, flags::BOLD, flags::ITALIC, flags::SELECTED][i / 5 % 4];
                }
            });
        }
    }
    f
}

fn main() {
    let theme = Theme {
        fg: [220; 3],
        bg: [20; 3],
        cursor: [255; 3],
        selection: [60, 80, 130],
        search: [100, 90, 30],
        search_active: [240, 170, 50],
        ansi: std::array::from_fn(|i| [i as u8 * 16; 3]),
    };
    let font = FontConfig {
        family: "Consolas".into(),
        size_pt: 11.0,
        line_height: 1.0,
    };
    for power in [
        wgpu::PowerPreference::HighPerformance,
        wgpu::PowerPreference::LowPower,
    ] {
        let Some(gpu) = Gpu::new(power) else { return };
        println!("{}", gpu.name);
        let start = Instant::now();
        let format = wgpu::TextureFormat::Bgra8Unorm;
        let mut r = Renderer::new(&gpu.device, &gpu.queue, format, &font, 1.0).unwrap();
        println!("  Renderer::new      {:?}", start.elapsed());
        let (cw, ch) = r.cell_size();
        let (w, h) = (300.0 * cw, 80.0 * ch);

        let mut time = |frame: &Frame| {
            let rect = Rect {
                x: 0.0,
                y: 0.0,
                w,
                h,
            };
            let (theme, focused, cursor_on, preedit) = (&theme, true, true, None);
            let pane = PaneView {
                rect,
                frame,
                theme,
                focused,
                cursor_on,
                transparent: false,
                preedit,
            };
            let start = Instant::now();
            r.prepare(&gpu.device, &gpu.queue, (w as u32, h as u32), &[pane]);
            let elapsed = start.elapsed();
            gpu.queue.submit([]);
            gpu.device
                .poll(wgpu::PollType::wait_indefinitely())
                .unwrap();
            elapsed
        };
        for (name, varied) in [("ascii", false), ("worst case", true)] {
            // Alternating frames, as when output scrolls.
            let frames = [full(varied, 0), full(varied, 300)];
            let first = time(&frames[0]);
            let mut times: Vec<Duration> = (1..500).map(|i| time(&frames[i % 2])).collect();
            times.sort();
            let (median, p99) = (times[times.len() / 2], times[times.len() * 99 / 100]);
            println!("  {name:<12} first {first:.1?}, median {median:.1?}, p99 {p99:.1?}");
        }
        // No preferred font has these. The first one indexes every installed font.
        for ch in ["\u{F0001}", "\u{F0002}"] {
            let mut f = blank(4, 1);
            put(&mut f, 0, 0, ch, |_| {});
            println!("  unknown character  {:.1?}", time(&f));
        }
    }
}
