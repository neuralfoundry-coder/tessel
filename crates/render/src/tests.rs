//! Pixel tests on an offscreen target.

#[path = "../tests/common/mod.rs"]
mod common;

use std::sync::OnceLock;

use common::{Bounds, Gpu, Pixels, blank, cursor, points, put};
use term_core::{Cell, Color, CursorShape, Frame, flags};

use crate::{FontConfig, PaneView, Rect, Renderer, Theme};

const UNORM: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SRGB: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8UnormSrgb;
const BG: [u8; 3] = [20, 22, 30];
const FG: [u8; 3] = [220, 222, 230];
const CURSOR: [u8; 3] = [250, 200, 60];

pub fn theme() -> Theme {
    Theme {
        fg: FG,
        bg: BG,
        cursor: CURSOR,
        selection: [60, 80, 130],
        search: [100, 90, 30],
        search_active: [240, 170, 50],
        ansi: std::array::from_fn(|i| [i as u8 * 15; 3]),
    }
}

fn font() -> FontConfig {
    FontConfig {
        family: "Consolas".into(),
        size_pt: 11.0,
        line_height: 1.0,
    }
}

/// One device for all tests. Creating and dropping instances and devices from several
/// threads at once deadlocks inside the GPU drivers in about one run in three.
fn gpu() -> Option<&'static Gpu> {
    static GPU: OnceLock<Option<Gpu>> = OnceLock::new();
    let gpu = GPU
        .get_or_init(|| Gpu::new(wgpu::PowerPreference::HighPerformance))
        .as_ref();
    if gpu.is_none() {
        eprintln!("SKIPPED: this test needs a GPU");
    }
    gpu
}

struct Fixture {
    gpu: &'static Gpu,
    r: Renderer,
    theme: Theme,
    format: wgpu::TextureFormat,
    cw: u32,
    ch: u32,
}

impl Fixture {
    fn new(format: wgpu::TextureFormat, scale: f32) -> Option<Self> {
        let gpu = gpu()?;
        let r = Renderer::new(&gpu.device, &gpu.queue, format, &font(), scale).unwrap();
        let (cw, ch) = r.cell_size();
        assert_eq!((cw.fract(), ch.fract()), (0.0, 0.0));
        Some(Self {
            gpu,
            r,
            theme: theme(),
            format,
            cw: cw as u32,
            ch: ch as u32,
        })
    }

    /// Draws one focused pane that fills the target.
    fn draw(&mut self, frame: &Frame) -> Pixels {
        self.draw_with(frame, true, true, None)
    }

    fn draw_with(
        &mut self,
        frame: &Frame,
        focused: bool,
        cursor_on: bool,
        preedit: Option<&str>,
    ) -> Pixels {
        let size = (
            u32::from(frame.size.cols) * self.cw,
            u32::from(frame.size.rows) * self.ch,
        );
        let rect = Rect {
            x: 0.0,
            y: 0.0,
            w: size.0 as f32,
            h: size.1 as f32,
        };
        let pane = PaneView {
            rect,
            frame,
            theme: &self.theme,
            focused,
            cursor_on,
            transparent: false,
            preedit,
        };
        self.r
            .prepare(&self.gpu.device, &self.gpu.queue, size, &[pane]);
        self.gpu
            .capture(size, self.format, |pass| self.r.render(pass))
    }

    fn cells(&self, col: u32, row: u32, cells: u32) -> Bounds {
        (
            col * self.cw,
            row * self.ch,
            (col + cells) * self.cw,
            (row + 1) * self.ch,
        )
    }
}

fn plain(_: &mut Cell) {}

fn flag(bits: u16) -> impl Fn(&mut Cell) {
    move |c| c.flags |= bits
}

#[test]
fn backgrounds_are_exact_on_both_target_kinds() {
    for format in [UNORM, SRGB] {
        let Some(mut f) = Fixture::new(format, 1.0) else {
            return;
        };
        let mut frame = blank(6, 1);
        put(&mut frame, 0, 1, " ", |c| c.bg = Color::Rgb(200, 100, 3));
        put(&mut frame, 0, 2, " ", |c| c.bg = Color::Indexed(196));
        put(&mut frame, 0, 3, " ", flag(flags::INVERSE));
        put(&mut frame, 0, 4, " ", flag(flags::SELECTED));
        let px = f.draw(&frame);
        let want = [BG, [200, 100, 3], [255, 0, 0], FG, f.theme.selection, BG];
        for (col, want) in want.into_iter().enumerate() {
            for (x, y) in points(f.cells(col as u32, 0, 1)) {
                let got = px.at(x, y);
                let close = got.iter().zip(want).all(|(a, b)| a.abs_diff(b) <= 1);
                assert!(close, "{format:?} column {col}: {got:?} != {want:?}");
            }
        }
    }
}

#[test]
fn text_looks_the_same_on_srgb_and_unorm_targets() {
    let mut shots = Vec::new();
    for format in [UNORM, SRGB] {
        let Some(mut f) = Fixture::new(format, 1.0) else {
            return;
        };
        let mut frame = blank(20, 2);
        put(&mut frame, 0, 0, "Hamburgefons 한글", plain);
        put(&mut frame, 1, 0, "Hamburgefons 한글", flag(flags::INVERSE));
        shots.push(f.draw(&frame));
    }
    let worst = shots[0]
        .data
        .iter()
        .zip(&shots[1].data)
        .map(|(a, b)| a.abs_diff(*b))
        .max();
    assert!(worst.unwrap() <= 6, "worst difference {worst:?}");
}

#[test]
fn korean_fills_two_cells_on_the_latin_baseline() {
    for scale in [1.0, 1.25, 1.5, 2.0] {
        let Some(mut f) = Fixture::new(UNORM, scale) else {
            return;
        };
        let mut frame = blank(8, 3);
        put(&mut frame, 1, 0, "H한국H", plain);
        let px = f.draw(&frame);
        for row in [0, 2] {
            assert_eq!(
                px.ink(f.cells(0, row, 8), BG),
                None,
                "sticks out at {scale}"
            );
        }
        let ink = |col, cells| px.ink(f.cells(col, 1, cells), BG).expect("ink");
        let (h, han, guk) = (ink(0, 1), ink(1, 2), ink(3, 2));
        for (col, i) in [(1, han), (3, guk)] {
            let (left, right) = (i.0 - col * f.cw, (col + 2) * f.cw - i.2);
            assert!(i.2 - i.0 > f.cw * 5 / 4, "too narrow at {scale}");
            assert!(
                left.abs_diff(right) <= 1 + f.cw / 4,
                "off centre: {left} {right}"
            );
        }
        // Hangul syllables reach slightly below the baseline that H sits on.
        assert!(
            han.3.abs_diff(h.3) <= f.ch / 5,
            "{han:?} vs {h:?} at {scale}"
        );
        assert_eq!(
            ink(5, 1).0 - 5 * f.cw,
            h.0,
            "H is shifted by the Korean text"
        );
    }
}

#[test]
fn fallback_keeps_bold_korean_and_fits_color_emoji() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(12, 1);
    put(&mut frame, 0, 0, "한", plain);
    put(&mut frame, 0, 3, "한", flag(flags::BOLD));
    put(&mut frame, 0, 6, "😀", plain);
    put(&mut frame, 0, 9, "❤\u{FE0F}", plain);
    let px = f.draw(&frame);
    let weight = |col| {
        points(f.cells(col, 0, 2))
            .map(|(x, y)| u32::from(px.at(x, y)[0]))
            .sum::<u32>()
    };
    assert!(weight(3) > weight(0) * 21 / 20, "bold is not heavier");
    let colored = |col, cells| {
        points(f.cells(col, 0, cells)).any(|(x, y)| {
            let [r, _, b] = px.at(x, y);
            r > b.saturating_add(100)
        })
    };
    assert!(colored(6, 2) && colored(9, 1), "emoji are not in color");
    for (col, cells) in [(5, 1), (8, 1), (10, 2)] {
        assert_eq!(
            px.ink(f.cells(col, 0, cells), BG),
            None,
            "emoji spills over"
        );
    }
}

#[test]
fn cursor_shapes() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(4, 1);
    put(&mut frame, 0, 0, "가", plain);
    let (cw, ch) = (f.cw, f.ch);

    frame.cursor = cursor(0, 0, CursorShape::Block);
    let px = f.draw(&frame);
    assert_eq!(
        [px.at(0, 0), px.at(2 * cw - 1, ch - 1)],
        [CURSOR; 2],
        "wide block"
    );
    assert_eq!(px.at(2 * cw, 0), BG);

    let px = f.draw_with(&frame, false, false, None);
    let outline = [px.at(0, 0), px.at(2 * cw - 1, ch - 1), px.at(0, ch / 2)];
    assert_eq!(
        outline, [CURSOR; 3],
        "hollow when unfocused, whatever the blink phase"
    );
    assert_eq!(px.at(1, 1), BG, "hollow inside");

    let hidden = f.draw_with(&frame, true, false, None);
    assert_eq!(hidden.at(0, 0), BG, "blinked off");

    frame.cursor = cursor(2, 0, CursorShape::Beam);
    let px = f.draw(&frame);
    let beam = [
        px.at(2 * cw, 0),
        px.at(2 * cw, ch - 1),
        px.at(3 * cw - 1, ch / 2),
    ];
    assert_eq!(beam, [CURSOR, CURSOR, BG]);

    frame.cursor = cursor(2, 0, CursorShape::Underline);
    let px = f.draw(&frame);
    let line = [
        px.at(2 * cw, ch - 1),
        px.at(3 * cw - 1, ch - 1),
        px.at(2 * cw, 0),
    ];
    assert_eq!(line, [CURSOR, CURSOR, BG]);
}

#[test]
fn text_under_a_block_cursor_stays_readable() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(1, 1);
    put(&mut frame, 0, 0, "M", plain);
    frame.cursor = cursor(0, 0, CursorShape::Block);
    let ink = f.draw(&frame).ink(f.cells(0, 0, 1), CURSOR);
    assert!(ink.is_some_and(|i| i.2 - i.0 > f.cw / 2));
    // An inverse cell whose background is the cursor color.
    f.theme.fg = CURSOR;
    frame.cells[0].flags = flags::INVERSE;
    assert_ne!(f.draw(&frame).at(0, 0), CURSOR, "cursor vanished");
}

#[test]
fn preedit_is_wide_underlined_and_kept_in_the_row() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(8, 2);
    put(&mut frame, 0, 0, "xxxxxxxx", plain);
    let before = f.draw(&frame);
    frame.cursor = cursor(2, 0, CursorShape::Block);
    let px = f.draw_with(&frame, true, true, Some("한ㅎ"));
    let underline = f.ch - 1;
    assert!((2 * f.cw..6 * f.cw).all(|x| px.at(x, underline) == FG));
    assert_eq!(
        px.at(2 * f.cw, 0),
        BG,
        "the block cursor is hidden while composing"
    );
    for col in [1, 7] {
        assert!(
            px.same_in(&before, f.cells(col, 0, 1)),
            "column {col} changed"
        );
    }

    // At the right edge it shifts left; without a cursor it goes to the last row.
    frame.cursor = cursor(7, 0, CursorShape::Block);
    let edge = f.draw_with(&frame, true, true, Some("한국"));
    assert!((4 * f.cw..8 * f.cw - 2).all(|x| edge.at(x, underline) == FG));
    frame.cursor = None;
    let hidden = f.draw_with(&frame, true, true, Some("한"));
    assert!((0..2 * f.cw).all(|x| hidden.at(x, f.ch + underline) == FG));
    // Longer than the row, empty, and control characters must not panic.
    for text in ["아주 긴 조합 문자열입니다", "", "\n\u{2029}"] {
        f.draw_with(&frame, true, true, Some(text));
    }
}

#[test]
fn boxes_join_without_seams() {
    for scale in [1.0, 1.25, 1.5] {
        let Some(mut f) = Fixture::new(UNORM, scale) else {
            return;
        };
        let mut frame = blank(4, 4);
        put(&mut frame, 0, 0, "────", plain);
        for row in 1..4 {
            put(&mut frame, row, 0, "│", plain);
            put(&mut frame, row, 1, "███", plain);
        }
        let px = f.draw(&frame);
        assert!((0..f.ch).any(|y| (0..4 * f.cw).all(|x| px.at(x, y) == FG)));
        assert!((0..f.cw).any(|x| (f.ch..4 * f.ch).all(|y| px.at(x, y) == FG)));
        assert!(points((f.cw, f.ch, 4 * f.cw, 4 * f.ch)).all(|(x, y)| px.at(x, y) == FG));
    }
}

#[test]
fn hidden_and_decorations() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(8, 1);
    put(
        &mut frame,
        0,
        0,
        "pw",
        flag(flags::HIDDEN | flags::UNDERLINE),
    );
    put(&mut frame, 0, 3, "  ", flag(flags::UNDERLINE));
    put(&mut frame, 0, 6, "  ", flag(flags::STRIKEOUT));
    let px = f.draw(&frame);
    assert_eq!(px.ink(f.cells(0, 0, 3), BG), None);
    let m = f.r.glyphs.fonts.metrics();
    let line = |y: i32| Some((y as u32, (y + m.stroke) as u32));
    let rows = |col| px.ink(f.cells(col, 0, 2), BG).map(|i| (i.1, i.3));
    assert_eq!((rows(3), rows(6)), (line(m.underline_y), line(m.strike_y)));
}

#[test]
fn panes_clip_and_the_scissor_is_restored() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(20, 10);
    for row in 0..10 {
        put(&mut frame, row, 0, "████████████████████", plain);
    }
    let size = (200, 100);
    let theme = f.theme.clone();
    let view = |x, y, w, h| {
        let (focused, cursor_on, preedit) = (true, true, None);
        let rect = Rect { x, y, w, h };
        PaneView {
            rect,
            frame: &frame,
            theme: &theme,
            focused,
            cursor_on,
            transparent: false,
            preedit,
        }
    };
    // The last two are partly and wholly outside the target.
    let panes = [
        view(10.0, 10.0, 50.0, 30.0),
        view(70.0, 10.0, 41.0, 77.0),
        view(150.0, 80.0, 500.0, 500.0),
        view(900.0, -50.0, 10.0, 10.0),
    ];
    f.r.prepare(&f.gpu.device, &f.gpu.queue, size, &panes);
    let draw = |after: bool| {
        f.gpu.capture(size, UNORM, |pass| {
            pass.set_scissor_rect(0, 0, 1, 1);
            f.r.render(pass);
            if after {
                // The first pane's background again, under the scissor that was left.
                pass.draw(0..4, 0..1);
            }
        })
    };
    let px = draw(false);
    let inside = |x: u32, y: u32| {
        (10..60).contains(&x) && (10..40).contains(&y)
            || (70..111).contains(&x) && (10..87).contains(&y)
            || x >= 150 && y >= 80
    };
    for (x, y) in points((0, 0, 200, 100)) {
        assert_eq!(px.at(x, y) != [0; 3], inside(x, y), "at {x},{y}");
    }
    // The extra quad lies outside the last pane's scissor, so it only shows if that was
    // reset to the full target.
    let px = draw(true);
    assert!(points((10, 10, 60, 40)).all(|(x, y)| px.at(x, y) == BG));
}

/// A frame of `cols * rows` distinct Hangul syllables starting at `from`.
fn syllables(cols: u16, rows: u16, from: u32) -> Frame {
    let mut frame = blank(cols * 2, rows);
    let n = u32::from(cols);
    for row in 0..rows {
        let start = from + u32::from(row) * n;
        let text: String = (start..start + n).filter_map(char::from_u32).collect();
        put(&mut frame, row, 0, &text, plain);
    }
    frame
}

#[test]
fn atlas_growth_and_eviction_keep_glyphs_right() {
    let Some(mut f) = Fixture::new(UNORM, 2.0) else {
        return;
    };
    let first = syllables(40, 25, 0xAC00);
    let reference = f.draw(&first);

    // Outgrow the pages, with room to add more: old glyphs survive the copy.
    let pages = f.r.glyphs.mask_pages();
    for i in 1..5 {
        f.draw(&syllables(40, 25, 0xAC00 + i * 1000));
    }
    assert!(f.r.glyphs.mask_pages() > pages, "the atlas never grew");
    let rasterized = f.r.glyphs.rasterized;
    assert!(f.draw(&first) == reference, "growth damaged cached glyphs");
    assert_eq!(
        f.r.glyphs.rasterized, rasterized,
        "growth lost cached glyphs"
    );

    // At the limit: evicting mid-frame must give the same pixels as a fresh atlas.
    let pages = f.r.glyphs.mask_pages();
    (f.r.glyphs.soft_pages, f.r.glyphs.hard_pages) = (pages, pages);
    for i in 5..11 {
        f.draw(&syllables(40, 25, 0xAC00 + i * 1000));
        assert!(
            f.draw(&first) == reference,
            "eviction {i} damaged the frame"
        );
    }
    assert!(
        f.r.glyphs.rasterized > rasterized + 6000,
        "nothing was evicted"
    );
    assert_eq!(f.r.glyphs.mask_pages(), pages);
}

#[test]
fn a_frame_too_big_for_the_atlas_drops_glyphs_instead_of_mixing_them() {
    let frame = syllables(60, 40, 0xAC00);
    let mut shots = Vec::new();
    // Plenty of room, room only beyond the soft limit, and not enough room at all.
    for (soft, hard) in [(8, 8), (1, 8), (1, 1)] {
        let Some(mut f) = Fixture::new(UNORM, 2.0) else {
            return;
        };
        (f.r.glyphs.soft_pages, f.r.glyphs.hard_pages) = (soft, hard);
        let px = f.draw(&frame);
        shots.push((px, f));
    }
    let reference = &shots[0].0;
    assert!(shots[1].0 == *reference, "the hard limit was not used");
    let (px, f) = &shots[2];
    let (mut right, mut empty) = (0, 0);
    for (i, row) in points((0, 0, 60, 40)) {
        let area = f.cells(i * 2, row, 2);
        if px.ink(area, BG).is_none() {
            empty += 1;
        } else {
            // Ink may overhang into a neighbour, so compare pixels rather than whole cells.
            let known = |(x, y)| px.at(x, y) == reference.at(x, y) || px.at(x, y) == BG;
            assert!(points(area).all(known), "wrong glyph at {i},{row}");
            right += u32::from(px.same_in(reference, area));
        }
    }
    assert!(right > 100 && empty > 100, "right {right}, empty {empty}");
}

#[test]
fn unchanged_cells_are_not_shaped_again() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(40, 3);
    put(&mut frame, 0, 0, "abc 한글 😀 e\u{301} \u{F0001} ─", plain);
    let first = f.draw(&frame);
    let count = f.r.glyphs.rasterized;
    assert!(f.draw(&frame) == first);
    assert_eq!(f.r.glyphs.rasterized, count);
}

#[test]
fn set_font_changes_metrics_and_bad_input_is_survivable() {
    let Some(mut f) = Fixture::new(UNORM, 1.0) else {
        return;
    };
    let mut frame = blank(4, 1);
    put(&mut frame, 0, 0, "Ab가", plain);
    let before = f.draw(&frame);
    f.r.set_font(&font(), 1.5);
    let (cw, ch) = f.r.cell_size();
    assert!(cw as u32 > f.cw && ch as u32 > f.ch);
    f.r.set_font(
        &FontConfig {
            family: "consolas".into(),
            ..font()
        },
        1.0,
    );
    assert!(f.draw(&frame) == before, "family names ignore case");

    for (family, size_pt, line_height, scale) in [
        ("No Such Font", 11.0, 1.0, 1.0),
        ("", f32::NAN, f32::INFINITY, 0.0),
        ("Consolas", 0.0, -1.0, 1.0),
        ("Segoe UI Emoji", 1e9, 99.0, 9.0),
    ] {
        f.r.set_font(
            &FontConfig {
                family: family.into(),
                size_pt,
                line_height,
            },
            scale,
        );
        let (cw, ch) = f.r.cell_size();
        assert!(cw >= 1.0 && ch >= 1.0);
        (f.cw, f.ch) = (cw as u32, ch as u32);
        f.draw(&frame);
    }
    // Degenerate frames and characters.
    f.r.set_font(&font(), 1.0);
    (f.cw, f.ch) = (8, 17);
    let mut odd = blank(2, 1);
    odd.cells[0].ch = '\0';
    odd.cells[1].combining = Some("\u{301}\u{2029}\n".into());
    odd.cursor = cursor(9, 9, CursorShape::Block);
    f.draw(&odd);
    odd.cells.clear();
    f.draw(&odd);
}
