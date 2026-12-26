//! Renders sample frames offscreen and writes PNGs for visual review.
//! `cargo run -p render --example shots --release [-- OUT_DIR]`

#[path = "../tests/common/mod.rs"]
mod common;

use common::{Gpu, Pixels, blank, cursor, put};
use render::{FontConfig, PaneView, Rect, Renderer, Theme};
use term_core::{Cell, Color, CursorShape, Frame, flags};

fn hex(c: u32) -> [u8; 3] {
    [(c >> 16) as u8, (c >> 8) as u8, c as u8]
}

fn dark() -> Theme {
    let ansi = [
        0x45475A, 0xF3778A, 0xA6DA95, 0xEED49F, 0x8AADF4, 0xF5A0DC, 0x8BD5CA, 0xB8C0E0, 0x6E738D,
        0xFF8CA0, 0xB9F0AA, 0xFFE6B4, 0xA0C3FF, 0xFFB9EB, 0xA0EBE1, 0xF0F2FA,
    ];
    Theme {
        fg: hex(0xCCD0DA),
        bg: hex(0x181A21),
        cursor: hex(0xF5E078),
        selection: hex(0x3E5282),
        search: hex(0x6E5F1E),
        search_active: hex(0xF0AA32),
        ansi: ansi.map(hex),
    }
}

fn light() -> Theme {
    let ansi = [
        0x1E1E1E, 0xC82828, 0x1E8232, 0x966E00, 0x1E50C8, 0x962896, 0x00828C, 0xBEBEBE, 0x646464,
        0xE63C3C, 0x28A046, 0xB48700, 0x3C6EF0, 0xB43CB4, 0x00A0AA, 0xF0F0F0,
    ];
    Theme {
        fg: hex(0x282A36),
        bg: hex(0xFAFAF8),
        cursor: hex(0x1E64DC),
        selection: hex(0xB4D2FA),
        search: hex(0xFAEB96),
        search_active: hex(0xFAAA3C),
        ansi: ansi.map(hex),
    }
}

fn flag(f: u16) -> impl Fn(&mut Cell) {
    move |c| c.flags |= f
}

fn plain(_: &mut Cell) {}

fn sample() -> Frame {
    let mut f = blank(64, 21);
    let c = put(&mut f, 0, 0, "PS D:\\dev\\tessel> ", |c| {
        c.fg = Color::Indexed(4)
    });
    put(
        &mut f,
        0,
        c,
        "cargo test -p render # Il1| O0 {}[]() => != ::",
        plain,
    );
    put(
        &mut f,
        1,
        0,
        "한글 터미널 가나다라 뷁 English 漢字 かな カナ 12345|",
        plain,
    );
    put(&mut f, 2, 0, "AAAAAAAAAAAAAAAAAAAA| gjpqy HxH한HxH", plain);
    put(&mut f, 3, 0, "가나다라마바사아자차|", plain);
    put(&mut f, 3, 21, "굵은 한글 Bold", flag(flags::BOLD));
    put(&mut f, 3, 38, "기울임 Italic", flag(flags::ITALIC));
    put(&mut f, 4, 0, "emoji 😀🚀🎉👍❤️✅⚡⭐|", plain);
    put(
        &mut f,
        4,
        25,
        "e\u{301}n\u{303}o\u{308}a\u{30A} ★→✓⚠● ก ع \u{F0001}",
        plain,
    );
    put(&mut f, 4, 50, "dim 😀", flag(flags::DIM));
    let mut col = 0;
    for (name, bits) in [
        ("bold", flags::BOLD),
        ("italic", flags::ITALIC),
        ("under", flags::UNDERLINE),
        ("strike", flags::STRIKEOUT),
        ("dim", flags::DIM),
        ("inverse", flags::INVERSE),
        ("hidden", flags::HIDDEN),
        ("link", flags::HYPERLINK),
        ("b+i+u", flags::BOLD | flags::ITALIC | flags::UNDERLINE),
    ] {
        col = put(&mut f, 5, col, name, flag(bits)) + 1;
    }
    put(&mut f, 6, 0, "selected 선택 text", flag(flags::SELECTED));
    put(&mut f, 6, 20, "match 검색", flag(flags::SEARCH_MATCH));
    put(&mut f, 6, 32, "active 현재", flag(flags::SEARCH_ACTIVE));
    let boxes = [
        "┌──┬──┐ ╔══╦══╗ ┏━━┳━━┓ ╭──╮ ╒══╤╕ ╓──╥╖ ┍━┑ ┎─┒ ▁▂▃▄▅▆▇█",
        "│  │  │ ║  ║  ║ ┃  ┃  ┃ │╲╱│ │  ││ ║  ║║ │ │ ┃ ┃ ▏▎▍▌▋▊▉█",
        "├──┼──┤ ╠══╬══╣ ┣━━╋━━┫ │╱╲│ ╞══╪╡ ╟──╫╢ ┝━┥ ┠─┨ ░░▒▒▓▓██",
        "│  │  │ ║  ║  ║ ┃  ┃  ┃ │╳╳│ │  ││ ║  ║║ │ │ ┃ ┃ ▀▄▚▞▙▟▛▜",
        "└──┴──┘ ╚══╩══╝ ┗━━┻━━┛ ╰──╯ ╘══╧╛ ╙──╨╜ ┕━┙ ┖─┚ ▖▗▘▝▐▌▔▕",
        "┄┄┄┅┅┅┈┈┈┉┉┉╌╌╌╍╍╍ ╴╵╶╷╸╹╺╻╼╽╾╿ ⠁⠃⠇⡇⣇⣧⣷⣿⠿ \u{1FB00}\u{1FB0F}\u{1FB1E}\u{1FB3B}",
    ];
    for (row, line) in boxes.iter().enumerate() {
        put(&mut f, 7 + row as u16, 0, line, plain);
    }
    let mut col = 0;
    for (i, text) in [" main ", " src ", " 한글 "].iter().enumerate() {
        let bg = Color::Indexed(4 + i as u8);
        let next = if i == 2 {
            Color::DefaultBg
        } else {
            Color::Indexed(5 + i as u8)
        };
        col = put(&mut f, 13, col, text, |c| {
            (c.fg, c.bg) = (Color::Indexed(0), bg)
        });
        col = put(&mut f, 13, col, "\u{E0B0}", |c| (c.fg, c.bg) = (bg, next));
    }
    col += 1;
    for cp in 0xE0B1..=0xE0BF {
        let text = String::from(char::from_u32(cp).unwrap());
        col = put(&mut f, 13, col, &text, plain) + 1;
    }
    for i in 0..16u8 {
        put(&mut f, 14, u16::from(i) * 2, "██", |c| {
            c.fg = Color::Indexed(i)
        });
        put(&mut f, 14, 33 + u16::from(i), "x", |c| {
            c.fg = Color::Indexed(i)
        });
    }
    for i in 0..216u16 {
        put(&mut f, 15 + i / 54, i % 54, " ", |c| {
            c.bg = Color::Indexed(16 + i as u8)
        });
    }
    for i in 0..24u8 {
        put(&mut f, 19, u16::from(i) * 2, "  ", |c| {
            c.bg = Color::Indexed(232 + i)
        });
    }
    for i in 0..60u8 {
        put(&mut f, 20, u16::from(i), "▀", |c| {
            c.fg = Color::Rgb(255 - i * 4, i * 4, 128);
            c.bg = Color::Rgb(i * 4, 128, 255 - i * 4);
        });
    }
    f
}

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

fn shoot(gpu: &Gpu, r: &mut Renderer, size: (u32, u32), panes: &[PaneView], path: String) {
    r.prepare(&gpu.device, &gpu.queue, size, panes);
    let px: Pixels = gpu.capture(size, FORMAT, |pass| r.render(pass));
    let file = std::fs::File::create(&path).unwrap();
    let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), px.w, px.h);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    encoder
        .write_header()
        .unwrap()
        .write_image_data(&px.data)
        .unwrap();
    println!("{path}");
}

fn main() {
    let dir = std::env::args()
        .nth(1)
        .unwrap_or("target/agent-render/shots".into());
    std::fs::create_dir_all(&dir).unwrap();
    let Some(gpu) = Gpu::new(wgpu::PowerPreference::HighPerformance) else {
        return;
    };
    println!("{}", gpu.name);
    let font = FontConfig {
        family: "Consolas".into(),
        size_pt: 11.0,
        line_height: 1.0,
    };
    let (dark, light) = (dark(), light());

    for scale in [1.0, 1.25, 1.5] {
        let mut r = Renderer::new(&gpu.device, &gpu.queue, FORMAT, &font, scale).unwrap();
        let (cw, ch) = r.cell_size();
        println!("scale {scale}: cell {cw}x{ch}");
        let mut frame = sample();
        frame.cursor = cursor(1, 1, CursorShape::Block);
        let (w, h) = (64.0 * cw, 21.0 * ch);
        for (name, theme) in [("dark", &dark), ("light", &light)] {
            let rect = Rect {
                x: 0.0,
                y: 0.0,
                w,
                h,
            };
            let (focused, cursor_on, preedit) = (true, true, None);
            let pane = PaneView {
                rect,
                frame: &frame,
                theme,
                focused,
                cursor_on,
                transparent: false,
                preedit,
            };
            let path = format!("{dir}/{name}-{scale}.png");
            shoot(&gpu, &mut r, (w as u32, h as u32), &[pane], path);
        }

        // Cursor shapes and a composition, in panes that cut off their last row and column.
        let (w, h) = ((26.0 * cw).round() + 5.0, (8.5 * ch).round());
        let cases = [
            (cursor(1, 0, CursorShape::Block), true, None),
            (cursor(1, 2, CursorShape::Block), true, None),
            (cursor(2, 4, CursorShape::Beam), true, None),
            (cursor(2, 6, CursorShape::Underline), true, Some("안녕 ㅎ")),
            (cursor(2, 6, CursorShape::Underline), true, None),
            (cursor(0, 2, CursorShape::Beam), false, None),
        ];
        let frames = cases.map(|(at, ..)| {
            let mut f = blank(30, 9);
            for (i, text) in ["block", "한글 위", "beam", "underline"].iter().enumerate() {
                put(&mut f, i as u16 * 2, 0, text, plain);
            }
            put(&mut f, 8, 0, "clipped at the pane edge ████", plain);
            f.cursor = at;
            f
        });
        let mut panes = Vec::new();
        for (i, (frame, (_, focused, preedit))) in frames.iter().zip(cases).enumerate() {
            let (x, y) = ((i % 2) as f32 * (w + 4.0), (i / 2) as f32 * (h + 4.0));
            let theme = if i / 2 == 1 { &light } else { &dark };
            let rect = Rect { x, y, w, h };
            panes.push(PaneView {
                rect,
                frame,
                theme,
                focused,
                cursor_on: true,
                transparent: false,
                preedit,
            });
        }
        let size = ((w * 2.0 + 4.0) as u32, (h * 3.0 + 8.0) as u32);
        shoot(
            &gpu,
            &mut r,
            size,
            &panes,
            format!("{dir}/panes-{scale}.png"),
        );
    }
}
