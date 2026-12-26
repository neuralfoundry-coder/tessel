//! Shared, renderer-agnostic types. This file is a contract between crates.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Size {
    pub cols: u16,
    pub rows: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Color {
    DefaultFg,
    DefaultBg,
    Indexed(u8),
    Rgb(u8, u8, u8),
}

/// Bit flags for [`Cell::flags`].
pub mod flags {
    pub const BOLD: u16 = 1 << 0;
    pub const ITALIC: u16 = 1 << 1;
    pub const UNDERLINE: u16 = 1 << 2;
    pub const STRIKEOUT: u16 = 1 << 3;
    pub const DIM: u16 = 1 << 4;
    /// The renderer swaps fg and bg; colors in the cell are not pre-swapped.
    pub const INVERSE: u16 = 1 << 5;
    pub const HIDDEN: u16 = 1 << 6;
    /// Leading half of a double-width character.
    pub const WIDE: u16 = 1 << 7;
    /// Trailing half of a double-width character; draws background only.
    pub const WIDE_SPACER: u16 = 1 << 8;
    pub const SELECTED: u16 = 1 << 9;
    pub const SEARCH_MATCH: u16 = 1 << 10;
    pub const SEARCH_ACTIVE: u16 = 1 << 11;
    pub const HYPERLINK: u16 = 1 << 12;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Cell {
    pub ch: char,
    /// Combining characters that follow `ch`, if any.
    pub combining: Option<Box<str>>,
    pub fg: Color,
    pub bg: Color,
    pub flags: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Block,
    Underline,
    Beam,
}

/// Viewport position, zero-based from the top left.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ViewPoint {
    pub col: u16,
    pub row: u16,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Cursor {
    pub pos: ViewPoint,
    pub shape: CursorShape,
    pub blinking: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockStatus {
    /// Prompt shown, command not yet started.
    Prompt,
    Running,
    /// Exit code is `None` when the shell did not report one.
    Finished(Option<i32>),
}

/// Attached to the viewport row where a command block starts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowMark {
    pub block: u64,
    pub status: BlockStatus,
    pub folded: bool,
}

/// Everything needed to draw one terminal viewport.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Frame {
    pub size: Size,
    /// Row-major, exactly `cols * rows` long.
    pub cells: Vec<Cell>,
    /// `None` when hidden or scrolled out of view.
    pub cursor: Option<Cursor>,
    /// One entry per row.
    pub marks: Vec<Option<RowMark>>,
    /// Lines scrolled up from the bottom.
    pub display_offset: usize,
    pub history_len: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Block {
    pub id: u64,
    /// Command text, when known.
    pub command: Option<String>,
    pub cwd: Option<String>,
    pub status: BlockStatus,
    pub started_unix_ms: Option<u64>,
    pub duration_ms: Option<u64>,
    pub folded: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    Title(String),
    Bell,
    /// Reply to a terminal query. Only the host forwards this to the PTY.
    PtyWrite(Vec<u8>),
    /// OSC 52 store. OSC 52 load requests are always dropped.
    ClipboardStore(String),
    Cwd(String),
    BlocksChanged,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Modes {
    pub app_cursor: bool,
    pub app_keypad: bool,
    pub bracketed_paste: bool,
    pub alt_screen: bool,
    pub alternate_scroll: bool,
    pub focus_events: bool,
    pub mouse_click: bool,
    pub mouse_drag: bool,
    pub mouse_motion: bool,
    pub mouse_sgr: bool,
    /// Kitty keyboard protocol: keys that are ambiguous in xterm arrive as `CSI u`.
    pub disambiguate_keys: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scroll {
    /// Positive scrolls up into history.
    Lines(i32),
    PageUp,
    PageDown,
    Top,
    Bottom,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SelectionKind {
    Simple,
    Block,
    Word,
    Line,
}
