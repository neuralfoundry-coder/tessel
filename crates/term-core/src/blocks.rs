//! Command blocks from shell integration sequences.
//!
//! The grid carries four marks per block (prompt, input, output, end) as row markers, so their
//! positions stay right through scrolling, trimming and reflow. Everything positional is
//! derived from those marks when needed.

use std::time::{SystemTime, UNIX_EPOCH};

use alacritty_terminal::grid::{Dimensions, RowMark as GridMark};
use alacritty_terminal::index::Line;
use alacritty_terminal::term::TermMode;

use crate::terminal::{Terminal, tag_block};
use crate::text::{Pos, range_text};
use crate::{Block, BlockStatus, Event};

/// Longest command text or path kept, in bytes.
const MAX_TEXT: usize = 64 << 10;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum MarkKind {
    Prompt = 0,
    Input = 1,
    Output = 2,
    End = 3,
}

fn tag(id: u64, kind: MarkKind) -> u64 {
    id << 2 | kind as u64
}

/// Where a block is in the grid.
pub struct Region {
    /// Index into `Terminal::blocks`.
    pub index: usize,
    pub start: Pos,
    /// False when the first row was trimmed or cleared.
    has_start: bool,
    /// End of the block, exclusive.
    end: Pos,
    output: Option<Pos>,
    /// The next block starts on the row where this one ends.
    shares_last_row: bool,
}

impl Region {
    /// Whether `line` belongs to this block, given that no later block starts at or above it.
    fn covers(&self, line: i32) -> bool {
        line == self.start.0 || (line, 0) < self.end
    }
}

/// Output rows hidden from view; `end` is exclusive.
pub struct Fold {
    pub index: usize,
    pub start: i32,
    pub end: i32,
}

fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_millis() as u64)
}

fn clip(mut text: String) -> String {
    if text.len() > MAX_TEXT {
        let end = (0..=MAX_TEXT)
            .rev()
            .find(|&i| text.is_char_boundary(i))
            .unwrap_or(0);
        text.truncate(end);
    }
    text
}

impl Terminal {
    /// OSC 133.
    pub(crate) fn on_prompt_mark(&mut self, params: &[u8]) {
        let mut params = params.split(|&byte| byte == b';');
        let alt = self.is_alt();
        match params.next() {
            // Continuation and right prompts are part of the current one.
            Some(b"A") if !alt && !params.any(|p| matches!(p, b"k=s" | b"k=c" | b"k=r")) => {
                self.close_block(None);
                self.open_block();
            }
            Some(b"B") if !alt => {
                if let Some(id) = self.current(BlockStatus::Prompt).map(|block| block.id) {
                    self.place_mark(id, MarkKind::Input);
                }
            }
            Some(b"C") if !alt => {
                if self.current(BlockStatus::Running).is_some() {
                    return;
                }
                if self.current(BlockStatus::Prompt).is_none() {
                    self.open_block();
                }
                let typed = self.typed_command();
                let Some(block) = self.blocks.last_mut() else {
                    return;
                };
                block.status = BlockStatus::Running;
                block.started_unix_ms = Some(now_ms());
                if block.command.is_none() {
                    block.command = typed;
                }
                let id = block.id;
                self.place_mark(id, MarkKind::Output);
                self.blocks_changed = true;
            }
            // Accepted on the alternate screen too: the program may have died without leaving it.
            Some(b"D") => {
                let code = params
                    .next()
                    .and_then(|code| std::str::from_utf8(code).ok()?.trim().parse::<i64>().ok())
                    // Windows reports NTSTATUS codes either signed or unsigned.
                    .map(|code| code as i32);
                self.close_block(code);
                // It may have died without restoring the keyboard either.
                self.term.reset_keyboard_modes();
            }
            _ => {}
        }
    }

    /// OSC 633. Only the command line is used.
    pub(crate) fn on_vscode_mark(&mut self, params: &[u8]) {
        let mut params = params.split(|&byte| byte == b';');
        if params.next() != Some(b"E") {
            return;
        }
        let command = clip(unescape(params.next().unwrap_or_default()));
        let Some(block) = self.blocks.last_mut() else {
            return;
        };
        if !matches!(block.status, BlockStatus::Finished(_)) && !command.trim().is_empty() {
            block.command = Some(command);
            self.blocks_changed = true;
        }
    }

    /// OSC 7, a file URL.
    pub(crate) fn on_cwd_url(&mut self, url: &[u8]) {
        let Some(rest) = url.strip_prefix(b"file://") else {
            return;
        };
        let Some(slash) = rest.iter().position(|&byte| byte == b'/') else {
            return;
        };
        let mut path = Vec::with_capacity(rest.len());
        let mut bytes = rest[slash..].iter().copied();
        while let Some(byte) = bytes.next() {
            let mut ahead = bytes.clone();
            match (byte, hex_pair(&mut ahead)) {
                (b'%', Some(value)) => {
                    path.push(value);
                    bytes = ahead;
                }
                _ => path.push(byte),
            }
        }
        let path = String::from_utf8_lossy(&path);
        let drive = path.as_bytes();
        if drive.len() >= 3 && drive[1].is_ascii_alphabetic() && drive[2] == b':' {
            self.set_cwd(path[1..].replace('/', "\\"));
        } else {
            self.set_cwd(path.into_owned());
        }
    }

    /// OSC 9;9, a Windows path that may be quoted.
    pub(crate) fn on_cwd_path(&mut self, path: &[u8]) {
        let path = String::from_utf8_lossy(path);
        self.set_cwd(path.trim().trim_matches('"').to_owned());
    }

    fn set_cwd(&mut self, cwd: String) {
        if cwd.is_empty() || cwd.len() > MAX_TEXT || cwd.chars().any(char::is_control) {
            return;
        }
        if let Some(block) = self.blocks.last_mut()
            && block.status == BlockStatus::Prompt
            && block.cwd.as_ref() != Some(&cwd)
        {
            block.cwd = Some(cwd.clone());
            self.blocks_changed = true;
        }
        if self.cwd.as_ref() != Some(&cwd) {
            self.push_event(Event::Cwd(cwd.clone()));
            self.cwd = Some(cwd);
        }
    }

    fn current(&self, status: BlockStatus) -> Option<&Block> {
        self.blocks.last().filter(|block| block.status == status)
    }

    fn open_block(&mut self) {
        if self.blocks.len() >= self.prune_at {
            self.blocks = self.known_blocks();
            self.prune_at = self.blocks.len() * 2 + 64;
        }
        let id = self.next_block;
        self.next_block += 1;
        self.blocks.push(Block {
            id,
            command: None,
            cwd: self.cwd.clone(),
            status: BlockStatus::Prompt,
            started_unix_ms: None,
            duration_ms: None,
            folded: false,
        });
        self.place_mark(id, MarkKind::Prompt);
        self.blocks_changed = true;
    }

    /// The latest block and those with a mark left. A block without marks cannot come back,
    /// while one that [`Self::regions`] merely finds empty can, for example when the cursor
    /// that ends it moves.
    pub(crate) fn known_blocks(&self) -> Vec<Block> {
        let grid = self.term.primary_grid();
        let mut known = vec![false; self.blocks.len()];
        if let Some(last) = known.last_mut() {
            *last = true;
        }
        for line in grid.topmost_line().0..grid.screen_lines() as i32 {
            for mark in &grid[Line(line)].marks {
                if let Some(index) = tag_block(mark.tag).and_then(|id| self.block_index(id)) {
                    known[index] = true;
                }
            }
        }
        let blocks = self.blocks.iter().zip(known);
        blocks
            .filter(|(_, known)| *known)
            .map(|(block, _)| block.clone())
            .collect()
    }

    /// Finishes the current block. A prompt at which nothing was run is dropped.
    fn close_block(&mut self, code: Option<i32>) {
        let Some(block) = self.blocks.last_mut() else {
            return;
        };
        match block.status {
            BlockStatus::Finished(_) => return,
            BlockStatus::Prompt if block.command.is_none() => {
                self.blocks.pop();
            }
            _ => {
                block.status = BlockStatus::Finished(code);
                block.duration_ms = block
                    .started_unix_ms
                    .map(|started| now_ms().saturating_sub(started));
                let id = block.id;
                self.place_mark(id, MarkKind::End);
            }
        }
        self.blocks_changed = true;
    }

    fn place_mark(&mut self, id: u64, kind: MarkKind) {
        if self.is_alt() {
            return;
        }
        let previous = self.blocks.iter().rev().nth(1).map(|block| block.id);
        let (line, col) = self.cursor_pos();
        let marks = &mut self.term.primary_grid_mut()[Line(line)].marks;
        let tag = tag(id, kind);
        // Marks of other blocks from here on belong to text that is being overwritten, except
        // the end of the previous block when a prompt follows it directly.
        marks.retain(|mark| {
            mark.tag != tag
                && (mark.col < col
                    || match tag_block(mark.tag) {
                        Some(other) if other == id => true,
                        Some(other) => {
                            kind == MarkKind::Prompt
                                && previous == Some(other)
                                && mark.tag & 3 >= MarkKind::Output as u64
                        }
                        None => true,
                    })
        });
        marks.push(GridMark { col, tag });
    }

    /// Cursor position on the primary screen, past the last column when a wrap is pending.
    fn cursor_pos(&self) -> Pos {
        let cursor = &self.term.primary_grid().cursor;
        (
            cursor.point.line.0,
            cursor.point.column.0 + usize::from(cursor.input_needs_wrap),
        )
    }

    /// Text between the end of the prompt and the cursor, for shells that send no OSC 633.
    fn typed_command(&self) -> Option<String> {
        let id = self.blocks.last()?.id;
        let grid = self.term.primary_grid();
        let end = self.cursor_pos();
        let first = grid.topmost_line().0.max(end.0 - 1000);
        let find = |line: i32, kind| {
            grid[Line(line)]
                .marks
                .iter()
                .find(|mark| mark.tag == tag(id, kind))
                .map(|m| m.col)
        };
        let start = (first..=end.0)
            .rev()
            .take_while(|&line| line == end.0 || find(line + 1, MarkKind::Prompt).is_none())
            .find_map(|line| find(line, MarkKind::Input).map(|col| (line, col)))?;
        if start >= end {
            return None;
        }
        let text = range_text(grid, start, end, |col| self.term.is_tabstop(col.into()));
        Some(clip(text.trim().to_owned())).filter(|text| !text.is_empty())
    }

    /// Locates every block that still has rows, oldest first.
    pub(crate) fn regions(&self) -> Vec<Region> {
        #[derive(Clone, Default)]
        struct Seen {
            marks: [Option<Pos>; 4],
            /// Last mark of another block before the first one of this block.
            bound: Option<Pos>,
        }

        if self.blocks.is_empty() {
            return Vec::new();
        }
        let grid = self.term.primary_grid();
        let top = (grid.topmost_line().0, 0);
        let mut seen = vec![Seen::default(); self.blocks.len()];
        let mut last = (usize::MAX, top);
        let mut row_marks = Vec::new();
        for line in top.0..grid.screen_lines() as i32 {
            let marks = &grid[Line(line)].marks;
            if marks.is_empty() {
                continue;
            }
            row_marks.clear();
            row_marks.extend(marks.iter().map(|mark| (mark.col, mark.tag)));
            row_marks.sort_unstable();
            for &(col, tag) in &row_marks {
                let Some(index) = tag_block(tag).and_then(|id| self.block_index(id)) else {
                    continue;
                };
                let entry = &mut seen[index];
                if entry.bound.is_none() {
                    entry.bound = Some(last.1);
                }
                entry.marks[(tag & 3) as usize] = Some((line, col));
                last = (index, (line, col));
            }
        }

        let cursor = self.cursor_pos();
        let mut next_start: Option<Pos> = None;
        let mut regions = Vec::new();
        for (index, block) in self.blocks.iter().enumerate().rev() {
            let Seen {
                marks: [prompt, _, output, end],
                bound,
            } = seen[index];
            let finished = matches!(block.status, BlockStatus::Finished(_));
            let is_current = index + 1 == self.blocks.len() && !finished;
            let start = match prompt.or(bound) {
                Some(start) => start,
                None if is_current => last.1,
                None => continue,
            };
            let end = if finished {
                end.or(next_start).unwrap_or(cursor)
            } else {
                cursor
            };
            let end = end.max(start);
            // Without the prompt mark, the top of the output may have been trimmed as well.
            let output = match block.status {
                BlockStatus::Prompt => None,
                _ => output
                    .or((prompt.is_none()).then_some(start))
                    .filter(|&pos| pos <= end),
            };
            if prompt.is_none() && !is_current && output.is_none_or(|pos| pos >= end) {
                continue;
            }
            regions.push(Region {
                index,
                start,
                has_start: prompt.is_some(),
                end,
                output,
                shares_last_row: next_start.is_some_and(|next| next.0 == end.0),
            });
            next_start = Some(start);
        }
        regions.reverse();
        regions
    }

    pub(crate) fn block_index(&self, id: u64) -> Option<usize> {
        self.blocks.binary_search_by_key(&id, |block| block.id).ok()
    }

    fn region_of(&self, id: u64) -> Option<Region> {
        let index = self.block_index(id)?;
        self.regions()
            .into_iter()
            .find(|region| region.index == index)
    }

    /// Recomputes the hidden rows. Must follow anything that moves rows or changes folding.
    pub(crate) fn update_folds(&mut self) {
        self.folds.clear();
        if !self.blocks.iter().any(|block| block.folded) {
            return;
        }
        let cursor_line = self.cursor_pos().0;
        for region in self.regions() {
            // Without its first row a block could not be unfolded again.
            let Some(output) = region.output.filter(|_| region.has_start) else {
                continue;
            };
            if !self.blocks[region.index].folded {
                continue;
            }
            let from_next = output.1 > 0 || output.0 == region.start.0;
            let start = output.0 + i32::from(from_next);
            let start = self
                .folds
                .last()
                .map_or(start, |fold: &Fold| start.max(fold.end));
            let partial = region.end.1 > 0 && !region.shares_last_row;
            let end = (region.end.0 + i32::from(partial)).min(cursor_line);
            if start < end {
                self.folds.push(Fold {
                    index: region.index,
                    start,
                    end,
                });
            }
        }
    }

    /// Blocks that still have rows on the screen or in the scrollback, oldest first.
    pub fn blocks(&self) -> Vec<Block> {
        self.regions()
            .iter()
            .map(|region| self.blocks[region.index].clone())
            .collect()
    }

    /// Every block with the index of its first row among the visible lines, of which there
    /// are `history_len + rows`. Empty on the alternate screen.
    pub fn timeline(&self) -> Vec<(Block, usize)> {
        if self.is_alt() {
            return Vec::new();
        }
        let view = self.view();
        self.regions()
            .iter()
            .map(|region| {
                let block = self.blocks[region.index].clone();
                (block, view.index_of(region.start.0))
            })
            .collect()
    }

    /// Block that the viewport row belongs to. `None` on the alternate screen.
    pub fn block_at(&self, row: u16) -> Option<u64> {
        if self.is_alt() {
            return None;
        }
        let line = self.view().line(row.into())?;
        self.regions()
            .iter()
            .rev()
            .find(|region| region.start.0 <= line)
            .filter(|region| region.covers(line))
            .map(|region| self.blocks[region.index].id)
    }

    /// Output of a block so far, without trailing blank lines. `None` before the command
    /// starts; what was trimmed from the scrollback is missing.
    pub fn block_output(&self, id: u64) -> Option<String> {
        let region = self.region_of(id)?;
        let grid = self.term.primary_grid();
        let tabstop = |col: usize| self.term.is_tabstop(col.into());
        let mut text = range_text(grid, region.output?, region.end, tabstop);
        text.truncate(text.trim_end_matches('\n').len());
        Some(text)
    }

    /// Scrolls the start of a block to the top of the view, or as near as possible. False if
    /// the block is gone or the alternate screen is active.
    pub fn scroll_to_block(&mut self, id: u64) -> bool {
        if self.is_alt() {
            return false;
        }
        let Some(region) = self.region_of(id) else {
            return false;
        };
        let top = self.view().index_of(region.start.0);
        self.set_view_top(top);
        true
    }

    /// Hides or shows the output rows of a finished block in `frame()`. Returns whether the
    /// block was toggled, not the new state. Its first row stays in place if it was in view.
    pub fn toggle_fold(&mut self, id: u64) -> bool {
        let Some(region) = self.region_of(id) else {
            return false;
        };
        if !matches!(self.blocks[region.index].status, BlockStatus::Finished(_)) {
            return false;
        }
        let row = self.view().row(region.start.0);
        self.blocks[region.index].folded ^= true;
        self.update_folds();
        if let Some(row) = row
            && !self.is_alt()
        {
            let top = self.view().index_of(region.start.0).saturating_sub(row);
            self.set_view_top(top);
        }
        true
    }

    pub(crate) fn is_alt(&self) -> bool {
        self.term.mode().contains(TermMode::ALT_SCREEN)
    }
}

fn hex_pair(bytes: &mut impl Iterator<Item = u8>) -> Option<u8> {
    let mut digit = || char::from(bytes.next()?).to_digit(16);
    Some((digit()? << 4 | digit()?) as u8)
}

/// Decodes VS Code's `\\` and `\xHH` escapes.
fn unescape(text: &[u8]) -> String {
    let mut out = Vec::with_capacity(text.len());
    let mut bytes = text.iter().copied();
    while let Some(byte) = bytes.next() {
        let mut ahead = bytes.clone();
        match (byte, ahead.next()) {
            (b'\\', Some(b'\\')) => {
                out.push(b'\\');
                bytes = ahead;
            }
            (b'\\', Some(b'x' | b'X')) => match hex_pair(&mut ahead) {
                Some(value) => {
                    out.push(value);
                    bytes = ahead;
                }
                None => out.push(byte),
            },
            _ => out.push(byte),
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}
