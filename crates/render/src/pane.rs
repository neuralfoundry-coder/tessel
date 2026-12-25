//! Turns one pane into quads.

use std::ops::Range;

use term_core::{Cell, Color, CursorShape, flags};
use unicode_segmentation::UnicodeSegmentation as _;
use unicode_width::UnicodeWidthStr as _;

use crate::color::{Palette, Rgba, contrast, mix, opaque};
use crate::fonts::{BOLD, ITALIC, Metrics, WIDE};
use crate::glyphs::{Glyphs, Gpu, Overflow, is_blank};
use crate::{Instance, PaneView};

/// Appends backgrounds to `under`, and everything drawn on top of them to `over`.
/// `rows` is the visible range of pixel rows.
pub fn build(
    gpu: &Gpu,
    glyphs: &mut Glyphs,
    pane: &PaneView,
    origin: (i32, i32),
    rows: Range<i32>,
    under: &mut Vec<Instance>,
    over: &mut Vec<Instance>,
) -> Result<(), Overflow> {
    let palette = Palette::new(pane.theme);
    let metrics = glyphs.fonts.metrics();
    Builder {
        gpu,
        glyphs,
        under,
        over,
        pane,
        palette,
        origin,
        metrics,
    }
    .build(rows)
}

struct Builder<'a> {
    gpu: &'a Gpu<'a>,
    glyphs: &'a mut Glyphs,
    under: &'a mut Vec<Instance>,
    over: &'a mut Vec<Instance>,
    pane: &'a PaneView<'a>,
    palette: Palette,
    origin: (i32, i32),
    metrics: Metrics,
}

#[derive(Clone, Copy, PartialEq)]
enum CursorStyle {
    /// Filled, with the text on it recolored to stay readable.
    Block,
    Hollow,
    Underline,
    Beam,
}

impl Builder<'_> {
    fn build(&mut self, visible: Range<i32>) -> Result<(), Overflow> {
        let frame = self.pane.frame;
        let cols = usize::from(frame.size.cols);
        if cols == 0 {
            return Ok(());
        }
        let preedit = self.pane.preedit.filter(|p| !p.is_empty());
        let cursor = frame.cursor.filter(|c| usize::from(c.pos.col) < cols);
        let style = match cursor {
            _ if preedit.is_some() => None,
            Some(_) if !self.pane.focused => Some(CursorStyle::Hollow),
            Some(c) if self.pane.cursor_on => Some(match c.shape {
                CursorShape::Block => CursorStyle::Block,
                CursorShape::Underline => CursorStyle::Underline,
                CursorShape::Beam => CursorStyle::Beam,
            }),
            _ => None,
        };

        let cell_h = self.metrics.cell_h;
        for (row, cells) in frame.cells.chunks_exact(cols).enumerate() {
            let y = self.origin.1 + row as i32 * cell_h;
            if y >= visible.end {
                break;
            }
            if y + cell_h <= visible.start {
                continue;
            }
            let cursor = cursor
                .zip(style)
                .filter(|(c, _)| usize::from(c.pos.row) == row);
            let cursor = cursor.map(|(c, style)| {
                let col = usize::from(c.pos.col);
                // Cover the whole character when the cursor sits on its trailing half.
                let trailing = col > 0 && cells[col].flags & flags::WIDE_SPACER != 0;
                (col - usize::from(trailing), style)
            });
            self.row(cells, y, cursor)?;
        }
        match preedit {
            Some(text) => self.preedit(text),
            None => Ok(()),
        }
    }

    fn row(
        &mut self,
        cells: &[Cell],
        y: i32,
        cursor: Option<(usize, CursorStyle)>,
    ) -> Result<(), Overflow> {
        let Metrics {
            cell_w,
            stroke,
            underline_y,
            strike_y,
            ..
        } = self.metrics;
        let origin_x = self.origin.0;
        let x_of = |col: usize| origin_x + col as i32 * cell_w;
        let default_bg = self.palette.bg;
        // The run of equal backgrounds being extended.
        let (mut run_start, mut run_bg) = (0, default_bg);
        // Neighbours usually share attributes, so remember the last resolved colors.
        let mut last_key = (Color::DefaultFg, Color::DefaultBg, 0);
        let mut last_colors = (self.palette.fg, default_bg);

        for (col, cell) in cells.iter().enumerate() {
            let key = (cell.fg, cell.bg, cell.flags);
            if key != last_key {
                last_key = key;
                last_colors = self.cell_colors(cell);
            }
            let (mut fg, mut bg) = last_colors;
            if bg != run_bg {
                self.background(x_of(run_start), x_of(col), y, run_bg);
                (run_start, run_bg) = (col, bg);
            }
            if cursor == Some((col, CursorStyle::Block)) {
                let color = self.cursor_color(fg, bg);
                (fg, bg) = (self.palette.readable(bg, color), color);
            }
            if cell.flags & flags::HIDDEN != 0 {
                continue;
            }

            let x = x_of(col);
            let has_ink = !is_blank(cell.ch) || cell.combining.is_some();
            if has_ink && cell.flags & flags::WIDE_SPACER == 0 {
                let bit = |flag, style| if cell.flags & flag != 0 { style } else { 0 };
                let style =
                    bit(flags::BOLD, BOLD) | bit(flags::ITALIC, ITALIC) | bit(flags::WIDE, WIDE);
                let sprites = self.glyphs.cell(self.gpu, cell, style)?;
                if cell.flags & flags::DIM != 0 {
                    bg[3] = 153; // Opacity of color glyphs; other kinds ignore it.
                }
                self.glyphs.push(self.over, sprites, (x, y), fg, bg);
            }
            if cell.flags & flags::UNDERLINE != 0 {
                self.over
                    .push(Instance::solid(x, y + underline_y, cell_w, stroke, fg));
            } else if cell.flags & flags::HYPERLINK != 0 {
                // Dotted, so that links differ from underlined text.
                let dots = (cell_w / (3 * stroke)).max(1);
                for i in 0..dots {
                    let x = x + cell_w * i / dots;
                    self.over
                        .push(Instance::solid(x, y + underline_y, stroke, stroke, fg));
                }
            }
            if cell.flags & flags::STRIKEOUT != 0 {
                self.over
                    .push(Instance::solid(x, y + strike_y, cell_w, stroke, fg));
            }
        }
        self.background(x_of(run_start), x_of(cells.len()), y, run_bg);

        if let Some((col, style)) = cursor {
            let (fg, bg) = self.cell_colors(&cells[col]);
            let color = self.cursor_color(fg, bg);
            let wide = cells[col].flags & flags::WIDE != 0;
            let width = if wide { cell_w * 2 } else { cell_w };
            self.cursor(style, x_of(col), y, width, color);
        }
        Ok(())
    }

    fn background(&mut self, x0: i32, x1: i32, y: i32, color: Rgba) {
        if color != self.palette.bg && x1 > x0 {
            self.under
                .push(Instance::solid(x0, y, x1 - x0, self.metrics.cell_h, color));
        }
    }

    /// The theme's cursor color, unless it would vanish into the cell.
    fn cursor_color(&self, fg: Rgba, bg: Rgba) -> Rgba {
        let color = opaque(self.pane.theme.cursor);
        if contrast(color, bg) < 1.5 { fg } else { color }
    }

    fn cursor(&mut self, style: CursorStyle, x: i32, y: i32, w: i32, color: Rgba) {
        let Metrics {
            cell_w,
            cell_h: h,
            stroke: t,
            ..
        } = self.metrics;
        // Thicker than text stems, so that it stands out.
        let bold = (cell_w / 6).max(t).max(2);
        match style {
            CursorStyle::Block => self.under.push(Instance::solid(x, y, w, h, color)),
            CursorStyle::Beam => self.over.push(Instance::solid(x, y, bold, h, color)),
            CursorStyle::Underline => {
                self.over
                    .push(Instance::solid(x, y + h - bold, w, bold, color));
            }
            CursorStyle::Hollow => self.over.extend([
                Instance::solid(x, y, w, t, color),
                Instance::solid(x, y + h - t, w, t, color),
                Instance::solid(x, y + t, t, h - 2 * t, color),
                Instance::solid(x + w - t, y + t, t, h - 2 * t, color),
            ]),
        }
    }

    /// Final colors after inverse, highlights, and dim.
    fn cell_colors(&self, cell: &Cell) -> (Rgba, Rgba) {
        let mut fg = self.palette.resolve(cell.fg);
        let mut bg = self.palette.resolve(cell.bg);
        if cell.flags & flags::INVERSE != 0 {
            (fg, bg) = (bg, fg);
        }
        let theme = self.pane.theme;
        // The active match stays visible inside a selection; other matches do not.
        let highlight = if cell.flags & flags::SEARCH_ACTIVE != 0 {
            Some(theme.search_active)
        } else if cell.flags & flags::SELECTED != 0 {
            Some(theme.selection)
        } else if cell.flags & flags::SEARCH_MATCH != 0 {
            Some(theme.search)
        } else {
            None
        };
        if let Some(color) = highlight {
            bg = opaque(color);
            fg = self.palette.readable(fg, bg);
        }
        if cell.flags & flags::DIM != 0 {
            fg = mix(fg, bg, 40);
        }
        (fg, bg)
    }

    /// Draws the composition over the grid. It shifts left to stay in the row, and keeps
    /// its end in view when it is longer than the row.
    fn preedit(&mut self, text: &str) -> Result<(), Overflow> {
        let m = self.metrics;
        let size = self.pane.frame.size;
        // Full-screen programs often hide the cursor, but the composition must be visible.
        let (col, row) = match self.pane.frame.cursor {
            Some(c) => (i32::from(c.pos.col), i32::from(c.pos.row)),
            None => (0, i32::from(size.rows) - 1),
        };
        let cols = i32::from(size.cols);
        let clusters: Vec<(&str, i32)> = text
            .graphemes(true)
            .map(|g| (g, (g.width() as i32).clamp(1, 2)))
            .collect();
        let mut width: i32 = clusters.iter().map(|c| c.1).sum();
        let mut skip = 0;
        while width > cols {
            width -= clusters[skip].1;
            skip += 1;
        }

        let (fg, bg) = (self.palette.fg, self.palette.bg);
        let x = self.origin.0 + col.min(cols - width) * m.cell_w;
        let y = self.origin.1 + row * m.cell_h;
        self.over
            .push(Instance::solid(x, y, width * m.cell_w, m.cell_h, bg));
        let mut pen = x;
        for &(text, cells) in &clusters[skip..] {
            if !text.chars().any(is_blank) {
                let style = if cells == 2 { WIDE } else { 0 };
                let sprites = self.glyphs.cluster(self.gpu, text, style)?;
                self.glyphs.push(self.over, sprites, (pen, y), fg, bg);
            }
            pen += cells * m.cell_w;
        }
        // At the very bottom, clear of Hangul, which reaches lower than Latin letters.
        self.over.push(Instance::solid(
            x,
            y + m.cell_h - m.stroke,
            pen - x,
            m.stroke,
            fg,
        ));
        let caret = pen.min(self.origin.0 + cols * m.cell_w - 2);
        let color = self.cursor_color(fg, bg);
        self.cursor(CursorStyle::Beam, caret, y, m.cell_w, color);
        Ok(())
    }
}
