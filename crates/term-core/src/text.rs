//! Text extraction and search over grid rows.

use alacritty_terminal::Grid;
use alacritty_terminal::grid::Row;
use alacritty_terminal::index::{Column, Line};
use alacritty_terminal::term::cell::{Cell, Flags};
use memchr::memmem;

/// Line (negative in the scrollback) and column. Ordered top to bottom, left to right.
pub type Pos = (i32, usize);

const SPACERS: Flags = Flags::WIDE_CHAR_SPACER.union(Flags::LEADING_WIDE_CHAR_SPACER);

pub fn is_wrapped(row: &Row<Cell>) -> bool {
    row[Column(row.len() - 1)].flags.contains(Flags::WRAPLINE)
}

/// Columns up to the last one with text; all of them when the line continues on the next row.
pub fn content_len(row: &Row<Cell>) -> usize {
    if is_wrapped(row) {
        return row.len();
    }
    row[..]
        .iter()
        .rposition(|cell| cell.c != ' ' || cell.zerowidth().is_some_and(|chars| !chars.is_empty()))
        .map_or(0, |last| last + 1)
}

/// Appends the text of columns `from..to`.
pub fn push_row(
    out: &mut String,
    row: &Row<Cell>,
    from: usize,
    to: usize,
    is_tabstop: impl Fn(usize) -> bool,
) {
    let mut from = from;
    if from > 0 && from < row.len() && row[Column(from)].flags.contains(Flags::WIDE_CHAR_SPACER) {
        from -= 1;
    }
    let mut in_tab = false;
    for col in from..to.min(content_len(row)) {
        let cell = &row[Column(col)];
        // A tab is one cell followed by blanks up to the next tabstop.
        if in_tab && cell.c == ' ' && !is_tabstop(col) {
            continue;
        }
        in_tab = cell.c == '\t';
        if !cell.flags.intersects(SPACERS) {
            out.push(cell.c);
            out.extend(cell.zerowidth().into_iter().flatten());
        }
    }
}

/// Text from `start` up to but excluding `end`, joining soft-wrapped rows.
pub fn range_text(
    grid: &Grid<Cell>,
    start: Pos,
    end: Pos,
    is_tabstop: impl Fn(usize) -> bool,
) -> String {
    let mut out = String::new();
    for line in start.0..=end.0 {
        let row = &grid[Line(line)];
        let from = if line == start.0 { start.1 } else { 0 };
        let to = if line == end.0 { end.1 } else { row.len() };
        push_row(&mut out, row, from, to, &is_tabstop);
        if line < end.0 && !is_wrapped(row) {
            out.push('\n');
        }
    }
    out
}

/// A match, with both ends inclusive.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Match {
    pub start: Pos,
    pub end: Pos,
}

pub struct Query {
    needle: String,
    case_sensitive: bool,
}

impl Query {
    pub fn new(query: &str, case_sensitive: bool) -> Self {
        let mut needle = String::with_capacity(query.len());
        for c in query.chars() {
            push_folded(&mut needle, c, case_sensitive);
        }
        Self {
            needle,
            case_sensitive,
        }
    }

    /// Appends the matches in lines `from..=to`, treating soft-wrapped rows as one line.
    pub fn find(&self, grid: &Grid<Cell>, from: i32, to: i32, out: &mut Vec<Match>) {
        let finder = memmem::Finder::new(&self.needle);
        let mut text = String::new();
        // Cell of every byte in `text`.
        let mut cells: Vec<(i32, u16)> = Vec::new();

        for line in from..=to {
            let row = &grid[Line(line)];
            for (col, cell) in row[..content_len(row).into()].iter().enumerate() {
                if cell.flags.intersects(SPACERS) {
                    continue;
                }
                push_folded(&mut text, cell.c, self.case_sensitive);
                for &c in cell.zerowidth().into_iter().flatten() {
                    push_folded(&mut text, c, self.case_sensitive);
                }
                cells.resize(text.len(), (line, col as u16));
            }
            if is_wrapped(row) && line < to {
                continue;
            }
            for at in finder.find_iter(text.as_bytes()) {
                let (first, last) = (cells[at], cells[at + self.needle.len() - 1]);
                let wide = grid[Line(last.0)][Column(last.1.into())].flags;
                let last_col = usize::from(last.1) + usize::from(wide.contains(Flags::WIDE_CHAR));
                out.push(Match {
                    start: (first.0, first.1.into()),
                    end: (last.0, last_col),
                });
            }
            text.clear();
            cells.clear();
        }
    }
}

fn push_folded(out: &mut String, c: char, case_sensitive: bool) {
    match c {
        '\t' => out.push(' '),
        _ if case_sensitive => out.push(c),
        _ if c.is_ascii() => out.push(c.to_ascii_lowercase()),
        _ => out.extend(c.to_lowercase()),
    }
}
