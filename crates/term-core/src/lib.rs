//! Terminal state: VT emulation, scrollback, selection, search and command blocks.

mod blocks;
mod input;
mod scan;
mod snapshot;
mod terminal;
mod text;
mod types;

pub use terminal::Terminal;
pub use types::*;
