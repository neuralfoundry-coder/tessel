use std::mem;
use std::ops::Range;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use alacritty_terminal::Grid;
use alacritty_terminal::event::{Event as TermEvent, EventListener};
use alacritty_terminal::grid::{Dimensions, RowMark as GridMark, Scroll as GridScroll};
use alacritty_terminal::index::{Column, Line, Point, Side};
use alacritty_terminal::selection::{Selection, SelectionRange, SelectionType};
use alacritty_terminal::term::cell::{Cell as GridCell, Flags};
use alacritty_terminal::term::color::Colors;
use alacritty_terminal::term::{Config, Term, TermMode};
use alacritty_terminal::vte::ansi::{self, Color as GridColor, NamedColor, Rgb};

use crate::blocks::Fold;
use crate::input::{ESC, set_attributes};
use crate::scan::{Scanner, Sink, State};
use crate::snapshot::{PRIVATE_OSC, unhex};
use crate::text::{Match, Query, content_len, is_wrapped, push_row, range_text};
use crate::{
    Block, BlockStatus, Cell, Color, Cursor, CursorShape, Event, Frame, Modes, RowMark, Scroll,
    SelectionKind, Size, ViewPoint, flags,
};

/// Marks the first row of the active search match.
const SEARCH_TAG: u64 = u64::MAX;
/// Rows above and below the view that are searched for matches reaching into it.
const SEARCH_MARGIN: i32 = 64;

/// Block that a grid mark belongs to.
pub fn tag_block(tag: u64) -> Option<u64> {
    (tag != SEARCH_TAG).then_some(tag >> 2)
}

type ColorReply = Arc<dyn Fn(Rgb) -> String + Sync + Send>;

enum Queued {
    Event(Event),
    ColorQuery(usize, ColorReply),
}

#[derive(Clone, Default)]
pub struct Queue(Arc<Mutex<Vec<Queued>>>);

impl Queue {
    fn push(&self, event: Queued) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .push(event);
    }
}

impl EventListener for Queue {
    fn send_event(&self, event: TermEvent) {
        let event = match event {
            TermEvent::Title(title) => Event::Title(title),
            TermEvent::ResetTitle => Event::Title(String::new()),
            TermEvent::Bell => Event::Bell,
            TermEvent::PtyWrite(text) => Event::PtyWrite(text.into_bytes()),
            TermEvent::ClipboardStore(_, text) => Event::ClipboardStore(text),
            TermEvent::ColorRequest(index, reply) => {
                return self.push(Queued::ColorQuery(index, reply));
            }
            // Clipboard reads are never answered. The pixel size is not known here.
            _ => return,
        };
        self.push(Queued::Event(event));
    }
}

/// Applies synchronized updates as they arrive. Holding them back would need a timer, and would
/// make cursor positions stale when marks are placed.
#[derive(Default)]
pub struct NoSync;

impl ansi::Timeout for NoSync {
    fn set_timeout(&mut self, _: Duration) {}
    fn clear_timeout(&mut self) {}
    fn pending_timeout(&self) -> bool {
        false
    }
}

struct Dims(Size);

impl Dims {
    /// A double-width character needs two columns.
    fn new(size: Size) -> Self {
        Self(Size {
            cols: size.cols.max(2),
            rows: size.rows.max(1),
        })
    }
}

impl Dimensions for Dims {
    fn total_lines(&self) -> usize {
        self.screen_lines()
    }
    fn screen_lines(&self) -> usize {
        self.0.rows.into()
    }
    fn columns(&self) -> usize {
        self.0.cols.into()
    }
}

struct Search {
    query: Query,
    matches: Vec<Match>,
    /// Whether `matches` is up to date.
    current: bool,
}

pub struct Terminal {
    pub(crate) term: Term<Queue>,
    pub(crate) parser: ansi::Processor<NoSync>,
    pub(crate) scanner: Scanner,
    queue: Queue,
    /// Oldest first, so sorted by id. May include blocks whose rows are gone.
    pub(crate) blocks: Vec<Block>,
    pub(crate) next_block: u64,
    /// Number of blocks at which those without rows are removed.
    pub(crate) prune_at: usize,
    pub(crate) blocks_changed: bool,
    pub(crate) cwd: Option<String>,
    /// Hidden rows of the primary screen, top to bottom.
    pub(crate) folds: Vec<Fold>,
    search: Option<Search>,
    /// Nothing has been received yet.
    pristine: bool,
    /// Inside a snapshot.
    restoring: bool,
    /// Last character printed, which `REP` repeats.
    pub(crate) last_char: Option<char>,
}

impl Terminal {
    /// Sizes below 2 columns or 1 row are raised to that.
    pub fn new(size: Size, scrollback: usize) -> Self {
        let queue = Queue::default();
        let config = Config {
            scrolling_history: scrollback,
            kitty_keyboard: true,
            ..Config::default()
        };
        Self {
            term: Term::new(config, &Dims::new(size), queue.clone()),
            parser: ansi::Processor::new(),
            scanner: Scanner::default(),
            queue,
            blocks: Vec::new(),
            next_block: 1,
            prune_at: 64,
            blocks_changed: false,
            cwd: None,
            folds: Vec::new(),
            search: None,
            pristine: true,
            restoring: false,
            last_char: None,
        }
    }

    pub fn advance(&mut self, bytes: &[u8]) -> Vec<Event> {
        let mut scanner = mem::take(&mut self.scanner);
        scanner.advance(bytes, self);
        self.scanner = scanner;

        self.content_changed();
        if mem::take(&mut self.blocks_changed) {
            self.push_event(Event::BlocksChanged);
        }
        let queued = mem::take(&mut *self.queue.0.lock().unwrap_or_else(PoisonError::into_inner));
        queued
            .into_iter()
            .filter_map(|event| self.resolve(event))
            .collect()
    }

    fn resolve(&self, queued: Queued) -> Option<Event> {
        match queued {
            Queued::Event(event) => Some(event),
            // Only colors that do not depend on the theme can be reported.
            Queued::ColorQuery(index, reply) => {
                let color = self.term.colors()[index].or_else(|| palette_color(index))?;
                Some(Event::PtyWrite(reply(color).into_bytes()))
            }
        }
    }

    pub(crate) fn push_event(&self, event: Event) {
        self.queue.push(Queued::Event(event));
    }

    fn content_changed(&mut self) {
        if let Some(search) = &mut self.search {
            search.current = false;
        }
        self.update_folds();
    }

    /// How the cursor looks until a program chooses for itself.
    pub fn set_default_cursor(&mut self, shape: CursorShape, blinking: bool) {
        let shape = match shape {
            CursorShape::Block => ansi::CursorShape::Block,
            CursorShape::Underline => ansi::CursorShape::Underline,
            CursorShape::Beam => ansi::CursorShape::Beam,
        };
        self.term
            .set_default_cursor_style(ansi::CursorStyle { shape, blinking });
    }

    pub fn resize(&mut self, size: Size) {
        self.term.resize(Dims::new(size));
        self.content_changed();
    }

    pub fn size(&self) -> Size {
        Size {
            cols: self.term.columns() as u16,
            rows: self.term.screen_lines() as u16,
        }
    }

    pub fn modes(&self) -> Modes {
        let has = |mode| self.term.mode().contains(mode);
        Modes {
            app_cursor: has(TermMode::APP_CURSOR),
            app_keypad: has(TermMode::APP_KEYPAD),
            bracketed_paste: has(TermMode::BRACKETED_PASTE),
            alt_screen: has(TermMode::ALT_SCREEN),
            alternate_scroll: has(TermMode::ALTERNATE_SCROLL),
            focus_events: has(TermMode::FOCUS_IN_OUT),
            mouse_click: has(TermMode::MOUSE_REPORT_CLICK),
            mouse_drag: has(TermMode::MOUSE_DRAG),
            mouse_motion: has(TermMode::MOUSE_MOTION),
            mouse_sgr: has(TermMode::SGR_MOUSE),
            disambiguate_keys: has(TermMode::DISAMBIGUATE_ESC_CODES),
        }
    }

    /// True inside a synchronized update (`CSI ? 2026 h`), when `frame()` may be half drawn. A
    /// UI can keep its previous frame meanwhile, for at most about 150 ms.
    pub fn synchronized(&self) -> bool {
        self.scanner.synchronized
    }

    pub fn frame(&self) -> Frame {
        let grid = self.term.grid();
        let size = self.size();
        let view = self.view();
        let (cols, rows) = (grid.columns(), grid.screen_lines());

        let palette = self.term.colors();
        let overrides = (0..=NamedColor::Cursor as usize).any(|index| palette[index].is_some());
        let palette = overrides.then_some(palette);

        let selection = self
            .term
            .selection
            .as_ref()
            .and_then(|s| s.to_range(&self.term));
        let mut cells = Vec::with_capacity(cols * rows);
        let mut marks = Vec::with_capacity(rows);
        for row in 0..rows {
            let Some(line) = view.line(row) else {
                cells.resize(cells.len() + cols, blank_cell());
                marks.push(None);
                continue;
            };
            let grid_row = &grid[Line(line)];
            cells.extend(grid_row[..].iter().map(|cell| convert_cell(cell, palette)));
            marks.push(self.row_mark(&grid_row.marks));
            if let Some(range) = selection.and_then(|range| selected_columns(&range, line, cols)) {
                set_flags(&mut cells[row * cols..], range, cols, flags::SELECTED);
            }
        }
        if let Some(search) = &self.search {
            self.mark_matches(&search.query, &view, &mut cells);
        }

        Frame {
            size,
            cells,
            cursor: self.cursor(&view),
            marks,
            display_offset: view.history - view.top,
            history_len: view.history,
        }
    }

    /// Where the cursor is, even if the program hides it. `None` when scrolled out of view.
    pub fn cursor_position(&self) -> Option<ViewPoint> {
        self.cursor_in(&self.view())
    }

    fn cursor_in(&self, view: &View) -> Option<ViewPoint> {
        let grid = self.term.grid();
        let point = grid.cursor.point;
        let row = view.row(point.line.0)?;
        let on_spacer = grid[point].flags.contains(Flags::WIDE_CHAR_SPACER);
        let col = point.column.0.saturating_sub(on_spacer.into());
        Some(ViewPoint {
            col: col as u16,
            row: row as u16,
        })
    }
    fn cursor(&self, view: &View) -> Option<Cursor> {
        if !self.term.mode().contains(TermMode::SHOW_CURSOR) {
            return None;
        }
        let style = self.term.cursor_style();
        let shape = match style.shape {
            ansi::CursorShape::Block | ansi::CursorShape::HollowBlock => CursorShape::Block,
            ansi::CursorShape::Underline => CursorShape::Underline,
            ansi::CursorShape::Beam => CursorShape::Beam,
            ansi::CursorShape::Hidden => return None,
        };
        Some(Cursor {
            pos: self.cursor_in(view)?,
            shape,
            blinking: style.blinking,
        })
    }

    fn row_mark(&self, marks: &[GridMark]) -> Option<RowMark> {
        marks
            .iter()
            .filter(|mark| mark.tag != SEARCH_TAG && mark.tag & 3 == 0)
            .filter_map(|mark| self.block_index(mark.tag >> 2))
            .max()
            .map(|index| &self.blocks[index])
            .map(|block| RowMark {
                block: block.id,
                status: block.status,
                folded: block.folded,
            })
    }

    fn mark_matches(&self, query: &Query, view: &View, cells: &mut [Cell]) {
        let grid = self.term.grid();
        let (cols, rows) = (grid.columns(), grid.screen_lines());
        let wraps = |line: i32| is_wrapped(&grid[Line(line)]);
        let mut matches = Vec::new();
        let mut row = 0;
        while let Some(first) = view.line(row).filter(|_| row < rows) {
            // Search runs of adjacent lines, which folds may separate.
            let mut last = first;
            row += 1;
            while row < rows && view.line(row) == Some(last + 1) {
                last += 1;
                row += 1;
            }
            let mut from = first;
            let mut to = last;
            let top = grid.topmost_line().0.max(first - SEARCH_MARGIN);
            while from > top && wraps(from - 1) {
                from -= 1;
            }
            let bottom = grid.bottommost_line().0.min(last + SEARCH_MARGIN);
            while to < bottom && wraps(to) {
                to += 1;
            }
            query.find(grid, from, to, &mut matches);
        }
        for found in matches {
            let (line, col) = found.start;
            let active = grid[Line(line)]
                .marks
                .iter()
                .any(|m| m.tag == SEARCH_TAG && m.col == col);
            let flag = flags::SEARCH_MATCH | if active { flags::SEARCH_ACTIVE } else { 0 };
            for line in line..=found.end.0 {
                let Some(row) = view.row(line) else { continue };
                let from = if line == found.start.0 {
                    found.start.1
                } else {
                    0
                };
                let to = if line == found.end.0 {
                    found.end.1 + 1
                } else {
                    cols
                };
                set_flags(&mut cells[row * cols..], from..to, cols, flag);
            }
        }
    }

    pub(crate) fn view(&self) -> View<'_> {
        let grid = self.term.grid();
        let folds = if self.is_alt() {
            &[][..]
        } else {
            &self.folds[..]
        };
        let hidden: i32 = folds.iter().map(|fold| fold.end - fold.start).sum();
        let mut view = View {
            folds,
            first_line: grid.topmost_line().0,
            total: grid.total_lines() - hidden as usize,
            rows: grid.screen_lines(),
            history: 0,
            top: 0,
        };
        view.history = view.total.saturating_sub(view.rows);
        // The grid's offset fixes the bottom row, which keeps the view still during output.
        view.top = match grid.display_offset() as i32 {
            0 => view.history,
            offset => view
                .index_of(view.rows as i32 - offset)
                .saturating_sub(view.rows)
                .min(view.history),
        };
        view
    }

    /// Scrolls so that the view starts at the given index among visible lines.
    pub(crate) fn set_view_top(&mut self, top: usize) {
        let view = self.view();
        let offset = if top >= view.history {
            0
        } else {
            view.rows as i32 - 1 - view.line_at(top + view.rows - 1)
        };
        let delta = offset - self.term.grid().display_offset() as i32;
        if delta != 0 {
            self.term.scroll_display(GridScroll::Delta(delta));
        }
    }

    pub fn scroll(&mut self, scroll: Scroll) {
        let View { top, rows, .. } = self.view();
        self.set_view_top(match scroll {
            Scroll::Lines(lines) if lines >= 0 => top.saturating_sub(lines as usize),
            Scroll::Lines(lines) => top.saturating_add(lines.unsigned_abs() as usize),
            Scroll::PageUp => top.saturating_sub(rows),
            Scroll::PageDown => top + rows,
            Scroll::Top => 0,
            Scroll::Bottom => usize::MAX,
        });
    }

    fn grid_point(&self, at: ViewPoint) -> Point {
        let grid = self.term.grid();
        let line = self
            .view()
            .line(at.row.into())
            .unwrap_or(grid.bottommost_line().0);
        Point::new(Line(line), Column(at.col.into()).min(grid.last_column()))
    }

    /// `right_half`: the pointer is in the right half of the cell.
    pub fn selection_start(&mut self, kind: SelectionKind, at: ViewPoint, right_half: bool) {
        let kind = match kind {
            SelectionKind::Simple => SelectionType::Simple,
            SelectionKind::Block => SelectionType::Block,
            SelectionKind::Word => SelectionType::Semantic,
            SelectionKind::Line => SelectionType::Lines,
        };
        self.term.selection = Some(Selection::new(kind, self.grid_point(at), side(right_half)));
    }

    pub fn selection_update(&mut self, at: ViewPoint, right_half: bool) {
        let point = self.grid_point(at);
        if let Some(selection) = &mut self.term.selection {
            selection.update(point, side(right_half));
        }
    }

    pub fn selection_clear(&mut self) {
        self.term.selection = None;
    }

    /// Selects everything down to the last line with text.
    pub fn select_all(&mut self) {
        let grid = self.term.grid();
        let top = grid.topmost_line();
        let last = (top.0..=grid.bottommost_line().0)
            .rev()
            .find(|&line| content_len(&grid[Line(line)]) > 0)
            .unwrap_or(top.0);
        let end = Point::new(Line(last), grid.last_column());
        let mut selection = Selection::new(
            SelectionType::Simple,
            Point::new(top, Column(0)),
            Side::Left,
        );
        selection.update(end, Side::Right);
        self.term.selection = Some(selection);
    }

    /// Selected text with `\n` line ends, or `None` if there is none. Rows hidden by a fold
    /// inside the selection are included.
    pub fn selection_text(&self) -> Option<String> {
        let range = self.term.selection.as_ref()?.to_range(&self.term)?;
        let grid = self.term.grid();
        let tabstop = |col: usize| self.term.is_tabstop(Column(col));
        let (start, end) = (range.start, range.end);
        let mut text = String::new();
        if range.is_block {
            for line in start.line.0..=end.line.0 {
                if line > start.line.0 {
                    text.push('\n');
                }
                let row = &grid[Line(line)];
                push_row(&mut text, row, start.column.0, end.column.0 + 1, tabstop);
                text.truncate(text.trim_end_matches(' ').len());
            }
        } else {
            let end = (end.line.0, end.column.0 + 1);
            text = range_text(grid, (start.line.0, start.column.0), end, tabstop);
        }
        Some(text).filter(|text| !text.is_empty())
    }

    /// Target of the OSC 8 link at a cell. Comes from the program; check it before opening.
    pub fn hyperlink_at(&self, at: ViewPoint) -> Option<String> {
        self.view().line(at.row.into())?;
        let cell = &self.term.grid()[self.grid_point(at)];
        cell.hyperlink().map(|link| link.uri().to_owned())
    }

    /// Literal search over the screen and scrollback. Returns the match count and activates and
    /// shows the match nearest the bottom. An empty query clears the search.
    pub fn search(&mut self, query: &str, case_sensitive: bool) -> usize {
        self.set_active_match(None);
        self.search = None;
        if query.is_empty() {
            return 0;
        }
        self.search = Some(Search {
            query: Query::new(query, case_sensitive),
            matches: vec![],
            current: false,
        });
        self.refresh_matches();
        let matches = self
            .search
            .as_ref()
            .map_or(&[][..], |search| &search.matches);
        let (count, last) = (matches.len(), matches.last().copied());
        self.set_active_match(last);
        count
    }

    /// Moves to the next (lower) or previous match, wrapping around, scrolls to it, unfolding
    /// its block if needed, and returns its index counted from the top.
    pub fn search_step(&mut self, forward: bool) -> Option<usize> {
        self.refresh_matches();
        let active = self.active_match();
        let matches = &self.search.as_ref()?.matches;
        let last = matches.len().checked_sub(1)?;
        let index = match (active, forward) {
            (None, true) => 0,
            (None, false) => last,
            (Some(at), true) => match matches.partition_point(|found| found.start <= at) {
                index if index > last => 0,
                index => index,
            },
            (Some(at), false) => matches
                .partition_point(|found| found.start < at)
                .checked_sub(1)
                .unwrap_or(last),
        };
        let found = matches[index];
        self.set_active_match(Some(found));
        Some(index)
    }

    fn refresh_matches(&mut self) {
        let grid = self.term.grid();
        if let Some(search) = self.search.as_mut().filter(|search| !search.current) {
            search.matches.clear();
            let (top, bottom) = (grid.topmost_line().0, grid.bottommost_line().0);
            search.query.find(grid, top, bottom, &mut search.matches);
            search.current = true;
        }
    }

    fn active_match(&self) -> Option<(i32, usize)> {
        let grid = self.term.grid();
        (grid.topmost_line().0..=grid.bottommost_line().0)
            .rev()
            .find_map(|line| {
                let mark = grid[Line(line)]
                    .marks
                    .iter()
                    .find(|mark| mark.tag == SEARCH_TAG)?;
                Some((line, mark.col))
            })
    }

    /// The active match is a mark in the grid, so it follows its text through output and
    /// reflow.
    fn set_active_match(&mut self, found: Option<Match>) {
        if self.search.is_some() {
            clear_search_mark(self.term.grid_mut());
            clear_search_mark(self.term.primary_grid_mut());
        }
        let Some(Match {
            start: (line, col), ..
        }) = found
        else {
            return;
        };
        self.term.grid_mut()[Line(line)].marks.push(GridMark {
            col,
            tag: SEARCH_TAG,
        });

        let fold = self.view().fold_at(line).map(|fold| fold.index);
        if let Some(index) = fold {
            self.blocks[index].folded = false;
            self.update_folds();
        }
        let view = self.view();
        if view.row(line).is_none() {
            let top = view.index_of(line).saturating_sub(view.rows / 2);
            self.set_view_top(top);
        }
    }

    /// Applies one private sequence of a snapshot.
    fn restore(&mut self, body: &[u8]) -> Option<State> {
        let body = std::str::from_utf8(body).ok()?;
        let fields: Vec<&str> = body.split(';').skip(1).collect();
        let int = |index: usize| fields.get(index)?.parse::<i64>().ok();
        let number = |index: usize| fields.get(index)?.parse::<u64>().ok();
        let text = |index: usize| fields.get(index).and_then(|field| unhex(field));

        match *fields.first()? {
            // Cell contents that cannot be written as text.
            "c" => {
                let line = self.term.grid().cursor.point.line;
                let col = number(1)? as usize;
                if col < self.term.columns() {
                    let cell = &mut self.term.grid_mut()[line][Column(col)];
                    cell.flags = Flags::from_bits_truncate(number(2)? as u16);
                    cell.c = char::from_u32(number(3)? as u32)?;
                }
            }
            "m" => {
                let mark = GridMark {
                    col: (number(1)? as usize).min(self.term.columns()),
                    tag: number(2)?,
                };
                let line = self.term.grid().cursor.point.line;
                self.term.grid_mut()[line].marks.push(mark);
            }
            "p" => {
                let (line, col) = (int(2)?, number(3)? as usize);
                let line = line.clamp(0, self.term.screen_lines() as i64 - 1) as i32;
                let point = Point::new(Line(line), Column(col).min(self.term.last_column()));
                let cursor = match fields[1] {
                    "c" => &mut self.term.grid_mut().cursor,
                    _ => &mut self.term.primary_grid_mut().saved_cursor,
                };
                cursor.point = point;
                cursor.input_needs_wrap = number(4)? != 0;
            }
            "b" => {
                let block = Block {
                    id: number(1)?,
                    status: match *fields.get(2)? {
                        "p" => BlockStatus::Prompt,
                        "r" => BlockStatus::Running,
                        _ => BlockStatus::Finished(int(3).map(|code| code as i32)),
                    },
                    folded: number(4)? != 0,
                    started_unix_ms: number(5),
                    duration_ms: number(6),
                    command: text(7),
                    cwd: text(8),
                };
                if self.blocks.last().is_none_or(|last| last.id < block.id) {
                    self.next_block = block.id.checked_add(1)?;
                    self.blocks.push(block);
                    self.blocks_changed = true;
                }
            }
            "t" => {
                self.next_block = self.next_block.max(number(1)?);
                self.cwd = text(2);
                if let Some(cwd) = &self.cwd {
                    self.push_event(Event::Cwd(cwd.clone()));
                }
            }
            "end" => {
                self.restoring = false;
                return Scanner::state_from_code(number(1)?);
            }
            _ => {}
        }
        None
    }
}

impl Sink for Terminal {
    fn text(&mut self, bytes: &[u8]) {
        self.pristine = false;
        self.print(bytes);
    }

    fn sequence(&mut self, bytes: &[u8]) {
        self.pristine = false;
        if let [ESC, b'[', params @ .., b'm'] = bytes
            && set_attributes(&mut self.term, params)
        {
            return;
        }
        self.parser.advance(&mut self.term, bytes);
        if let [ESC, b'[', params @ .., b'b'] = bytes {
            self.repeat(params);
        }
    }

    fn osc(&mut self, body: &[u8], bell: bool) -> Option<State> {
        let pristine = mem::replace(&mut self.pristine, false);
        let split = body
            .iter()
            .position(|&byte| byte == b';')
            .unwrap_or(body.len());
        let (code, params) = (&body[..split], body.get(split + 1..).unwrap_or_default());
        match code {
            PRIVATE_OSC if self.restoring => return self.restore(body),
            PRIVATE_OSC => self.restoring = pristine && params == b"begin",
            b"133" => self.on_prompt_mark(params),
            b"633" => self.on_vscode_mark(params),
            b"7" => self.on_cwd_url(params),
            b"9" => {
                if let Some(path) = params.strip_prefix(b"9;") {
                    self.on_cwd_path(path);
                }
            }
            _ => {
                let end: &[u8] = if bell { b"\x07" } else { b"\x1b\\" };
                for part in [b"\x1b]", body, end] {
                    self.parser.advance(&mut self.term, part);
                }
            }
        }
        None
    }
}

/// Maps viewport rows to grid lines, skipping folded ones.
pub struct View<'a> {
    folds: &'a [Fold],
    first_line: i32,
    /// Lines that are not hidden.
    total: usize,
    pub rows: usize,
    /// Visible lines above the screen when scrolled to the bottom.
    pub history: usize,
    /// Index among visible lines of the first row.
    pub top: usize,
}

impl View<'_> {
    /// Number of visible lines above `line`.
    pub fn index_of(&self, line: i32) -> usize {
        let hidden: i32 = self
            .folds
            .iter()
            .take_while(|fold| fold.start < line)
            .map(|fold| fold.end.min(line) - fold.start)
            .sum();
        (line - self.first_line - hidden).max(0) as usize
    }

    /// The visible line with the given index.
    fn line_at(&self, index: usize) -> i32 {
        let mut line = self.first_line + index as i32;
        for fold in self.folds {
            if line < fold.start {
                break;
            }
            line += fold.end - fold.start;
        }
        line
    }

    fn fold_at(&self, line: i32) -> Option<&Fold> {
        self.folds
            .iter()
            .find(|fold| (fold.start..fold.end).contains(&line))
    }

    /// Grid line shown in a row; `None` below the last line.
    pub fn line(&self, row: usize) -> Option<i32> {
        let index = self.top + row;
        (index < self.total).then(|| self.line_at(index))
    }

    pub fn row(&self, line: i32) -> Option<usize> {
        if self.fold_at(line).is_some() {
            return None;
        }
        self.index_of(line)
            .checked_sub(self.top)
            .filter(|&row| row < self.rows)
    }
}

fn clear_search_mark(grid: &mut Grid<GridCell>) {
    for line in grid.topmost_line().0..=grid.bottommost_line().0 {
        let marks = &mut grid[Line(line)].marks;
        if !marks.is_empty() {
            marks.retain(|mark| mark.tag != SEARCH_TAG);
        }
    }
}

fn side(right_half: bool) -> Side {
    if right_half { Side::Right } else { Side::Left }
}

fn blank_cell() -> Cell {
    Cell {
        ch: ' ',
        combining: None,
        fg: Color::DefaultFg,
        bg: Color::DefaultBg,
        flags: 0,
    }
}

fn convert_cell(cell: &GridCell, palette: Option<&Colors>) -> Cell {
    let mut bits = 0;
    if !cell.flags.is_empty() {
        for (from, to) in [
            (Flags::BOLD, flags::BOLD),
            (Flags::ITALIC, flags::ITALIC),
            (Flags::ALL_UNDERLINES, flags::UNDERLINE),
            (Flags::STRIKEOUT, flags::STRIKEOUT),
            (Flags::DIM, flags::DIM),
            (Flags::INVERSE, flags::INVERSE),
            (Flags::HIDDEN, flags::HIDDEN),
            (Flags::WIDE_CHAR, flags::WIDE),
            (Flags::WIDE_CHAR_SPACER, flags::WIDE_SPACER),
        ] {
            if cell.flags.intersects(from) {
                bits |= to;
            }
        }
    }
    let mut combining = None;
    if cell.extra.is_some() {
        if cell.hyperlink().is_some() {
            bits |= flags::HYPERLINK;
        }
        combining = cell
            .zerowidth()
            .filter(|chars| !chars.is_empty())
            .map(|chars| chars.iter().collect::<String>().into_boxed_str());
    }
    Cell {
        ch: if cell.c == '\t' { ' ' } else { cell.c },
        combining,
        fg: convert_color(cell.fg, palette),
        bg: convert_color(cell.bg, palette),
        flags: bits,
    }
}

/// `palette` holds the colors changed by the program, if any.
fn convert_color(color: GridColor, palette: Option<&Colors>) -> Color {
    let index = match color {
        GridColor::Spec(rgb) => return Color::Rgb(rgb.r, rgb.g, rgb.b),
        GridColor::Indexed(index) => index.into(),
        GridColor::Named(name) => name as usize,
    };
    if let Some(rgb) = palette.and_then(|palette| palette[index]) {
        return Color::Rgb(rgb.r, rgb.g, rgb.b);
    }
    match u8::try_from(index) {
        Ok(index) => Color::Indexed(index),
        Err(_) if index == NamedColor::Background as usize => Color::DefaultBg,
        Err(_) => Color::DefaultFg,
    }
}

/// The part of the 256-color palette that is the same in every theme.
fn palette_color(index: usize) -> Option<Rgb> {
    let index = u8::try_from(index).ok()?;
    let level = |n: u8| if n == 0 { 0 } else { 55 + 40 * n };
    match index {
        0..=15 => None,
        16..=231 => {
            let n = index - 16;
            Some(Rgb {
                r: level(n / 36),
                g: level(n / 6 % 6),
                b: level(n % 6),
            })
        }
        232.. => {
            let gray = 8 + 10 * (index - 232);
            Some(Rgb {
                r: gray,
                g: gray,
                b: gray,
            })
        }
    }
}

fn selected_columns(range: &SelectionRange, line: i32, cols: usize) -> Option<Range<usize>> {
    if line < range.start.line.0 || line > range.end.line.0 {
        return None;
    }
    let whole = |edge: Line| line != edge.0 && !range.is_block;
    let from = if whole(range.start.line) {
        0
    } else {
        range.start.column.0
    };
    let to = if whole(range.end.line) {
        cols
    } else {
        range.end.column.0 + 1
    };
    (from < to).then_some(from..to)
}

/// Sets flags on columns of the first row of `cells`, covering wide characters entirely.
fn set_flags(cells: &mut [Cell], mut range: Range<usize>, cols: usize, flag: u16) {
    if range.start > 0 && cells[range.start].flags & flags::WIDE_SPACER != 0 {
        range.start -= 1;
    }
    if range.end < cols && cells[range.end - 1].flags & flags::WIDE != 0 {
        range.end += 1;
    }
    for cell in &mut cells[range] {
        cell.flags |= flag;
    }
}
