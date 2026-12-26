//! Serializes a terminal to VT bytes.
//!
//! Text, colors and modes are ordinary VT. What VT cannot express (soft wraps, block marks,
//! pending wrap, ...) is sent as private `OSC 7717` strings, which are honored only between a
//! `begin` that is the very first thing a terminal receives and the matching `end`, so programs
//! cannot use them.

use std::fmt::Write as _;
use std::io::Write as _;

use alacritty_terminal::Grid;
use alacritty_terminal::grid::{Cursor, Dimensions, Row};
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::TermMode;
use alacritty_terminal::term::cell::{Cell, Flags, Hyperlink};
use alacritty_terminal::vte::ansi::{
    CharsetIndex, Color, CursorShape, NamedColor, StandardCharset,
};
use unicode_width::UnicodeWidthChar;

use crate::BlockStatus;
use crate::terminal::{Terminal, tag_block};

pub const PRIVATE_OSC: &[u8] = b"7717";

/// Flags set through SGR.
const STYLE_FLAGS: Flags = Flags::INVERSE
    .union(Flags::BOLD)
    .union(Flags::ITALIC)
    .union(Flags::DIM)
    .union(Flags::HIDDEN)
    .union(Flags::STRIKEOUT)
    .union(Flags::ALL_UNDERLINES);

/// Mode bit, DEC private mode number, default.
const PRIVATE_MODES: [(TermMode, u16, bool); 13] = [
    (TermMode::LINE_WRAP, 7, false), // Turned off while the snapshot writes rows.
    (TermMode::SHOW_CURSOR, 25, true),
    (TermMode::APP_CURSOR, 1, false),
    (TermMode::MOUSE_REPORT_CLICK, 1000, false),
    (TermMode::MOUSE_DRAG, 1002, false),
    (TermMode::MOUSE_MOTION, 1003, false),
    (TermMode::FOCUS_IN_OUT, 1004, false),
    (TermMode::UTF8_MOUSE, 1005, false),
    (TermMode::SGR_MOUSE, 1006, false),
    (TermMode::ALTERNATE_SCROLL, 1007, true),
    (TermMode::URGENCY_HINTS, 1042, true),
    (TermMode::BRACKETED_PASTE, 2004, false),
    (TermMode::ORIGIN, 6, false),
];

#[derive(Clone, PartialEq)]
struct Style {
    fg: Color,
    bg: Color,
    underline: Option<Color>,
    flags: Flags,
}

impl Style {
    fn of(cell: &Cell) -> Self {
        Self {
            fg: cell.fg,
            bg: cell.bg,
            underline: cell.underline_color(),
            flags: cell.flags & STYLE_FLAGS,
        }
    }
}

struct Writer {
    out: Vec<u8>,
    style: Style,
    link: Option<Hyperlink>,
}

/// Writes formatted bytes; writing to a `Vec` cannot fail.
macro_rules! put {
    ($writer:expr, $($arg:tt)*) => { _ = write!($writer.out, $($arg)*) };
}

impl Writer {
    fn style(&mut self, cell: &Cell) {
        let style = Style::of(cell);
        if style != self.style {
            self.out.extend_from_slice(b"\x1b[0");
            for (flag, code) in [
                (Flags::BOLD, "1"),
                (Flags::DIM, "2"),
                (Flags::ITALIC, "3"),
                (Flags::UNDERLINE, "4"),
                (Flags::DOUBLE_UNDERLINE, "4:2"),
                (Flags::UNDERCURL, "4:3"),
                (Flags::DOTTED_UNDERLINE, "4:4"),
                (Flags::DASHED_UNDERLINE, "4:5"),
                (Flags::INVERSE, "7"),
                (Flags::HIDDEN, "8"),
                (Flags::STRIKEOUT, "9"),
            ] {
                if style.flags.contains(flag) {
                    put!(self, ";{code}");
                }
            }
            self.color(style.fg, 30);
            self.color(style.bg, 40);
            if let Some(color) = style.underline {
                self.color(color, 50);
            }
            self.out.push(b'm');
            self.style = style;
        }

        if cell.extra.is_none() && self.link.is_none() {
            return;
        }
        let link = cell.hyperlink();
        if link != self.link {
            match &link {
                Some(link) => put!(self, "\x1b]8;id={};{}\x07", link.id(), link.uri()),
                None => self.out.extend_from_slice(b"\x1b]8;;\x07"),
            }
            self.link = link;
        }
    }

    /// Adds SGR parameters; `base` is 30 for foreground, 40 for background, 50 for underline.
    fn color(&mut self, color: Color, base: u8) {
        match color {
            Color::Named(name) if base < 50 => match name as usize {
                n @ 0..=7 => put!(self, ";{}", usize::from(base) + n),
                n @ 8..=15 => put!(self, ";{}", usize::from(base) + 60 + n - 8),
                _ => {}
            },
            Color::Named(name) => put!(self, ";58;5;{}", name as usize & 0xff),
            Color::Indexed(n) => put!(self, ";{};5;{n}", base + 8),
            Color::Spec(c) => put!(self, ";{};2;{};{};{}", base + 8, c.r, c.g, c.b),
        }
    }

    fn char(&mut self, c: char) {
        self.out
            .extend_from_slice(c.encode_utf8(&mut [0; 4]).as_bytes());
    }

    fn row(&mut self, row: &Row<Cell>) {
        let mut end = row.len();
        while end > 0 && is_default(&row[Column(end - 1)]) {
            end -= 1;
        }
        let mut col = 0;
        while col < end {
            col += self.cell(row, col);
        }
    }

    /// Writes the cell at `col`, where the cursor must be. Returns the columns written.
    fn cell(&mut self, row: &Row<Cell>, col: usize) -> usize {
        let cell = &row[Column(col)];
        self.style(cell);
        let width = cell.c.width();
        let layout = cell.flags - STYLE_FLAGS;

        let spacer = (layout == Flags::WIDE_CHAR && width == Some(2) && col + 1 < row.len())
            .then(|| &row[Column(col + 1)])
            .filter(|next| {
                next.flags.contains(Flags::WIDE_CHAR_SPACER)
                    && next.c == ' '
                    && Style::of(next) == self.style
                    && next.hyperlink() == self.link
            });
        let printable = spacer.is_some() || width == Some(1);

        self.char(if printable { cell.c } else { ' ' });
        for &c in cell.zerowidth().into_iter().flatten() {
            self.char(c);
        }
        match spacer {
            Some(next) => {
                if next.flags - STYLE_FLAGS != Flags::WIDE_CHAR_SPACER {
                    self.raw_cell(next, col + 1);
                }
                2
            }
            None => {
                if !printable || !layout.is_empty() {
                    self.raw_cell(cell, col);
                }
                1
            }
        }
    }

    fn raw_cell(&mut self, cell: &Cell, col: usize) {
        put!(
            self,
            "\x1b]7717;c;{col};{};{}\x07",
            cell.flags.bits(),
            u32::from(cell.c)
        );
    }

    fn position(&mut self, which: char, cursor: &Cursor<Cell>) {
        let (point, wrap) = (cursor.point, u8::from(cursor.input_needs_wrap));
        put!(
            self,
            "\x1b]7717;p;{which};{};{};{wrap}\x07",
            point.line.0,
            point.column.0
        );
    }

    fn charsets(&mut self, cursor: Option<&Cursor<Cell>>) {
        for (index, slot) in [
            CharsetIndex::G0,
            CharsetIndex::G1,
            CharsetIndex::G2,
            CharsetIndex::G3,
        ]
        .into_iter()
        .zip(['(', ')', '*', '+'])
        {
            let drawing = cursor.is_some_and(|cursor| {
                cursor.charsets[index] == StandardCharset::SpecialCharacterAndLineDrawing
            });
            put!(self, "\x1b{slot}{}", if drawing { '0' } else { 'B' });
        }
    }

    fn cursor(&mut self, cursor: &Cursor<Cell>) {
        self.charsets(Some(cursor));
        self.style(&cursor.template);
        self.position('c', cursor);
    }

    /// Restores the character that a following `REP` sequence repeats, by writing the cell
    /// before the cursor again.
    fn repeat_hint(&mut self, grid: &Grid<Cell>) {
        let cursor = &grid.cursor;
        let row = &grid[cursor.point.line];
        let mut col = cursor.point.column.0;
        if !cursor.input_needs_wrap {
            if col == 0 {
                return;
            }
            col -= 1;
        }
        if row[Column(col)].flags.contains(Flags::WIDE_CHAR_SPACER) {
            if col == 0 {
                return;
            }
            col -= 1;
        }
        let cell = &row[Column(col)];
        let combining = cell.zerowidth().is_some_and(|chars| !chars.is_empty());
        let next_wide =
            col + 1 < row.len() && row[Column(col + 1)].flags.contains(Flags::WIDE_CHAR_SPACER);
        let wide = cell.flags.contains(Flags::WIDE_CHAR);
        // Rewriting a wide character near the left edge would alter the row above.
        if wide && col < 2 {
            return;
        }
        if combining || wide != next_wide || cell.flags.contains(Flags::LEADING_WIDE_CHAR_SPACER) {
            return;
        }
        put!(self, "\x1b]7717;p;c;{};{col};0\x07", cursor.point.line.0);
        if self.cell(row, col) == 1 && wide {
            // Writing half of a mismatched pair cleared the other half.
            self.cell(row, col + 1);
        }
    }
}

fn is_default(cell: &Cell) -> bool {
    cell.c == ' '
        && cell.fg == Color::Named(NamedColor::Foreground)
        && cell.bg == Color::Named(NamedColor::Background)
        && cell.flags.is_empty()
        && (cell.extra.is_none()
            || (cell.zerowidth().is_none_or(<[char]>::is_empty)
                && cell.hyperlink().is_none()
                && cell.underline_color().is_none()))
}

fn hex(text: Option<&str>) -> String {
    let Some(text) = text else { return "-".into() };
    text.bytes()
        .fold(String::with_capacity(text.len() * 2), |mut out, byte| {
            _ = write!(out, "{byte:02x}");
            out
        })
}

pub fn unhex(field: &str) -> Option<String> {
    if field == "-" {
        return None;
    }
    let digits: Option<Vec<u8>> = field
        .chars()
        .map(|c| c.to_digit(16).map(|digit| digit as u8))
        .collect();
    let bytes = digits?
        .chunks(2)
        .map(|pair| pair.iter().fold(0, |n, d| n << 4 | d))
        .collect();
    String::from_utf8(bytes).ok()
}

impl Terminal {
    /// VT bytes that recreate screen, scrollback, modes, cursor, and blocks (with ids and
    /// times) in a fresh `Terminal` of the same size.
    ///
    /// They must be the first thing that terminal receives, and its scrollback limit must not
    /// be smaller. View state is not included: scroll position, selection and search.
    pub fn snapshot(&self) -> Vec<u8> {
        let term = &self.term;
        let primary = term.primary_grid();
        let blocks = self.known_blocks();
        let known = |id| blocks.binary_search_by_key(&id, |block| block.id).is_ok();

        let mut w = Writer {
            out: Vec::with_capacity(primary.total_lines() * 32),
            style: Style::of(&Cell::default()),
            link: None,
        };
        w.out.extend_from_slice(b"\x1b]7717;begin\x07\x1b[?7l");

        for line in primary.topmost_line().0..primary.screen_lines() as i32 {
            if line != primary.topmost_line().0 {
                // Rows scrolled in take the current background.
                w.style(&Cell::default());
                w.out.extend_from_slice(b"\r\n");
            }
            let row = &primary[Line(line)];
            w.row(row);
            for mark in &row.marks {
                if tag_block(mark.tag).is_some_and(known) {
                    put!(w, "\x1b]7717;m;{};{}\x07", mark.col, mark.tag);
                }
            }
        }

        let tabs: Vec<bool> = (0..term.columns())
            .map(|col| term.is_tabstop(Column(col)))
            .collect();
        if tabs
            .iter()
            .enumerate()
            .any(|(col, &set)| set != (col % 8 == 0))
        {
            w.out.extend_from_slice(b"\x1b[3g");
            for (col, _) in tabs.iter().enumerate().filter(|(_, set)| **set) {
                put!(w, "\x1b[{}G\x1bH", col + 1);
            }
        }
        for index in 0..=NamedColor::Cursor as usize {
            if let Some(c) = term.colors()[index] {
                match index {
                    0..=255 => put!(w, "\x1b]4;{index}"),
                    _ => put!(w, "\x1b]{}", index - 256 + 10),
                }
                put!(w, ";rgb:{:02x}/{:02x}/{:02x}\x07", c.r, c.g, c.b);
            }
        }
        for title in term.title_stack() {
            put!(
                w,
                "\x1b]2;{}\x07\x1b[22t",
                title.as_deref().unwrap_or_default()
            );
        }
        if term.title().is_some() || !term.title_stack().is_empty() {
            put!(w, "\x1b]2;{}\x07", term.title().unwrap_or_default());
        }
        let region = term.scroll_region();
        if region.start.0 != 0 || region.end.0 as usize != term.screen_lines() {
            // A region below the screen is clamped to an empty one; the end must still exceed the
            // start to be accepted.
            put!(
                w,
                "\x1b[{};{}r",
                region.start.0 + 1,
                region.end.0.max(region.start.0 + 2)
            );
        }

        let mode = *term.mode();
        let active = term.grid();
        w.cursor(&primary.saved_cursor);
        w.out.extend_from_slice(b"\x1b7");
        let [keyboard, alt_keyboard] = term.keyboard_mode_stacks();
        for flags in keyboard {
            put!(w, "\x1b[>{}u", flags.bits());
        }
        if mode.contains(TermMode::ALT_SCREEN) {
            w.cursor(&primary.cursor);
            w.out.extend_from_slice(b"\x1b[?1049h");
            for flags in alt_keyboard {
                put!(w, "\x1b[>{}u", flags.bits());
            }
            w.position('v', &primary.saved_cursor);
            // The screen was filled with the current background.
            w.style(&Cell::default());
            w.out.extend_from_slice(b"\x1b[2J");
            w.charsets(None);
            for line in 0..active.screen_lines() as i32 {
                put!(w, "\x1b]7717;p;c;{line};0;0\x07");
                w.row(&active[Line(line)]);
            }
            w.cursor(&active.saved_cursor);
            w.out.extend_from_slice(b"\x1b7");
        }
        w.charsets(None);
        w.repeat_hint(active);
        w.cursor(&active.cursor);

        for (bit, number, default) in PRIVATE_MODES {
            if mode.contains(bit) != default {
                put!(w, "\x1b[?{number}{}", if default { 'l' } else { 'h' });
            }
        }
        for (bit, sequence) in [
            (TermMode::INSERT, "\x1b[4h"),
            (TermMode::LINE_FEED_NEW_LINE, "\x1b[20h"),
            (TermMode::APP_KEYPAD, "\x1b="),
        ] {
            if mode.contains(bit) {
                put!(w, "{sequence}");
            }
        }
        if term.active_charset() == CharsetIndex::G1 {
            w.out.push(0x0e);
        }
        // Origin mode moves the cursor.
        w.position('c', &active.cursor);
        if let Some(style) = term.chosen_cursor_style() {
            let shape = match style.shape {
                CursorShape::Underline => 4,
                CursorShape::Beam => 6,
                _ => 2,
            };
            put!(w, "\x1b[{} q", shape - u8::from(style.blinking));
        }

        for block in &blocks {
            let (status, code) = match block.status {
                BlockStatus::Prompt => ('p', None),
                BlockStatus::Running => ('r', None),
                BlockStatus::Finished(code) => ('f', code),
            };
            let number = |n: Option<i128>| n.map_or("-".into(), |n| n.to_string());
            put!(
                w,
                "\x1b]7717;b;{};{status};{};{};{};{};{};{}\x07",
                block.id,
                number(code.map(Into::into)),
                u8::from(block.folded),
                number(block.started_unix_ms.map(Into::into)),
                number(block.duration_ms.map(Into::into)),
                hex(block.command.as_deref()),
                hex(block.cwd.as_deref()),
            );
        }
        put!(
            w,
            "\x1b]7717;t;{};{}\x07",
            self.next_block,
            hex(self.cwd.as_deref())
        );
        if self.synchronized() {
            w.out.extend_from_slice(b"\x1b[?2026h");
        }
        put!(w, "\x1b]7717;end;{}\x07", self.scanner.skip_code());
        self.scanner.unfinished(&mut w.out);
        w.out
    }
}
