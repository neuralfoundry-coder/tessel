//! Defines the Row type which makes up lines in the grid.

use std::cmp::{max, min};
use std::ops::{Index, IndexMut, Range, RangeFrom, RangeFull, RangeTo, RangeToInclusive};
use std::{ptr, slice};

#[cfg(feature = "serde")]
use serde::{Deserialize, Serialize};

use crate::grid::GridCell;
use crate::index::Column;
use crate::term::cell::{Cell, Flags, ResetDiscriminant};

/// Tessel: a marker anchored to a logical position in a row.
///
/// Markers travel with their row through scrolling and with their column through reflow. They
/// are dropped when the row is reset or trimmed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RowMark {
    /// Column the marker precedes; equals the row length when it follows the last cell.
    pub col: usize,
    /// Opaque to the grid.
    pub tag: u64,
}

/// A row in the grid.
#[derive(Default, Clone, Debug)]
#[cfg_attr(feature = "serde", derive(Serialize, Deserialize))]
pub struct Row<T> {
    inner: Vec<T>,

    /// Maximum number of occupied entries.
    ///
    /// This is the upper bound on the number of elements in the row, which have been modified
    /// since the last reset. All cells after this point are guaranteed to be equal.
    pub(crate) occ: usize,

    /// Tessel: markers in no particular order.
    #[cfg_attr(feature = "serde", serde(skip))]
    pub marks: Vec<RowMark>,
}

impl<T: PartialEq> PartialEq for Row<T> {
    fn eq(&self, other: &Self) -> bool {
        self.inner == other.inner
    }
}

impl<T: Default> Row<T> {
    /// Create a new terminal row.
    ///
    /// Ideally the `template` should be `Copy` in all performance sensitive scenarios.
    pub fn new(columns: usize) -> Row<T> {
        debug_assert!(columns >= 1);

        let mut inner: Vec<T> = Vec::with_capacity(columns);

        // This is a slightly optimized version of `std::vec::Vec::resize`.
        unsafe {
            let mut ptr = inner.as_mut_ptr();

            for _ in 1..columns {
                ptr::write(ptr, T::default());
                ptr = ptr.offset(1);
            }
            ptr::write(ptr, T::default());

            inner.set_len(columns);
        }

        Row {
            inner,
            occ: 0,
            marks: Vec::new(),
        }
    }

    /// Increase the number of columns in the row.
    #[inline]
    pub fn grow(&mut self, columns: usize) {
        if self.inner.len() >= columns {
            return;
        }

        // Tessel: the existing cells may differ from the new ones, so a reset must visit them.
        self.occ = self.inner.len();
        self.inner.resize_with(columns, T::default);
    }

    /// Reduce the number of columns in the row.
    ///
    /// This will return all non-empty cells that were removed.
    pub fn shrink(&mut self, columns: usize) -> Option<Vec<T>>
    where
        T: GridCell,
    {
        if self.inner.len() <= columns {
            return None;
        }

        // Split off cells for a new row.
        let mut new_row = self.inner.split_off(columns);
        let index = new_row
            .iter()
            .rposition(|c| !c.is_empty())
            .map_or(0, |i| i + 1);
        new_row.truncate(index);

        self.occ = min(self.occ, columns);

        if new_row.is_empty() {
            None
        } else {
            Some(new_row)
        }
    }

    /// Reset all cells in the row to the `template` cell.
    #[inline]
    pub fn reset<D>(&mut self, template: &T)
    where
        T: ResetDiscriminant<D> + GridCell,
        D: PartialEq,
    {
        debug_assert!(!self.inner.is_empty());

        self.marks.clear();

        // Mark all cells as dirty if template cell changed.
        let len = self.inner.len();
        if self.inner[len - 1].discriminant() != template.discriminant() {
            self.occ = len;
        }

        // Reset every dirty cell in the row.
        for item in &mut self.inner[0..self.occ] {
            item.reset(template);
        }

        self.occ = 0;
    }
}

#[allow(clippy::len_without_is_empty)]
impl<T> Row<T> {
    #[inline]
    pub fn from_vec(vec: Vec<T>, occ: usize) -> Row<T> {
        Row {
            inner: vec,
            occ,
            marks: Vec::new(),
        }
    }

    #[inline]
    pub fn len(&self) -> usize {
        self.inner.len()
    }

    #[inline]
    pub fn last(&self) -> Option<&T> {
        self.inner.last()
    }

    #[inline]
    pub fn last_mut(&mut self) -> Option<&mut T> {
        self.occ = self.inner.len();
        self.inner.last_mut()
    }

    #[inline]
    pub fn append(&mut self, vec: &mut Vec<T>)
    where
        T: GridCell,
    {
        self.inner.append(vec);
        // Tessel: as in `grow`.
        self.occ = self.inner.len();
    }

    #[inline]
    pub fn append_front(&mut self, mut vec: Vec<T>) {
        self.occ += vec.len();

        vec.append(&mut self.inner);
        self.inner = vec;
    }

    /// Tessel: ask the CPU to load the cells that a reset will visit.
    #[inline]
    pub(crate) fn prefetch(&self) {
        #[cfg(target_arch = "x86_64")]
        {
            use std::arch::x86_64::{_MM_HINT_T0, _mm_prefetch};
            const LINE: usize = 64;

            let bytes = self.occ.max(1) * size_of::<T>();
            let start = self.inner.as_ptr().cast::<i8>();
            // SAFETY: a prefetch has no effect on memory, whatever the address.
            unsafe {
                for offset in (0..bytes).step_by(LINE) {
                    _mm_prefetch::<_MM_HINT_T0>(start.wrapping_add(offset));
                }
                let last = self.inner.len().saturating_sub(1) * size_of::<T>();
                _mm_prefetch::<_MM_HINT_T0>(start.wrapping_add(last));
            }
        }
    }

    /// Check if all cells in the row are empty.
    #[inline]
    pub fn is_clear(&self) -> bool
    where
        T: GridCell,
    {
        self.inner.iter().all(GridCell::is_empty)
    }

    #[inline]
    pub fn front_split_off(&mut self, at: usize) -> Vec<T> {
        self.occ = self.occ.saturating_sub(at);

        let mut split = self.inner.split_off(at);
        std::mem::swap(&mut split, &mut self.inner);
        split
    }
}

/// Tessel: bulk writes for the common case of output that overwrites no wide characters.
impl Row<Cell> {
    /// Write printable ASCII from `column` on, with the attributes of `template`.
    ///
    /// Returns `false` without writing if a wide character is in the way.
    #[inline]
    pub(crate) fn write_ascii(&mut self, column: usize, text: &[u8], template: &Cell) -> bool {
        self.write(
            column,
            text.len(),
            template,
            text.iter().map(|&b| (b as char, Flags::empty())),
        )
    }

    /// Write a wide character and its spacer, with the attributes of `template`.
    ///
    /// Returns `false` without writing if another wide character is in the way.
    #[inline]
    pub(crate) fn write_wide(&mut self, column: usize, c: char, template: &Cell) -> bool {
        let cells = [(c, Flags::WIDE_CHAR), (' ', Flags::WIDE_CHAR_SPACER)];
        self.write(column, 2, template, cells.into_iter())
    }

    #[inline(always)]
    fn write(
        &mut self,
        column: usize,
        len: usize,
        template: &Cell,
        mut contents: impl Iterator<Item = (char, Flags)>,
    ) -> bool {
        // Cells from `occ` on are as `reset` or `new` left them: not wide, without extra.
        let end = column + len;
        let (used, clean) =
            self.inner[column..end].split_at_mut(self.occ.clamp(column, end) - column);
        if used.iter().any(|c| {
            c.flags
                .intersects(Flags::WIDE_CHAR | Flags::WIDE_CHAR_SPACER)
        }) {
            return false;
        }

        let &Cell {
            fg,
            bg,
            flags,
            ref extra,
            ..
        } = template;
        for (cell, (c, layout)) in used.iter_mut().zip(contents.by_ref()) {
            *cell = Cell {
                c,
                fg,
                bg,
                flags: flags | layout,
                extra: extra.clone(),
            };
        }
        if extra.is_none() {
            for (cell, (c, layout)) in clean.iter_mut().zip(contents) {
                // SAFETY: `cell` is a valid reference. Skipping the drop of the old value could
                // at worst leak, and there is nothing to drop in a clean cell.
                unsafe {
                    ptr::write(
                        cell,
                        Cell {
                            c,
                            fg,
                            bg,
                            flags: flags | layout,
                            extra: None,
                        },
                    )
                };
            }
        } else {
            for (cell, (c, layout)) in clean.iter_mut().zip(contents) {
                *cell = Cell {
                    c,
                    fg,
                    bg,
                    flags: flags | layout,
                    extra: extra.clone(),
                };
            }
        }
        self.occ = max(self.occ, end);
        true
    }
}

impl<'a, T> IntoIterator for &'a Row<T> {
    type IntoIter = slice::Iter<'a, T>;
    type Item = &'a T;

    #[inline]
    fn into_iter(self) -> slice::Iter<'a, T> {
        self.inner.iter()
    }
}

impl<'a, T> IntoIterator for &'a mut Row<T> {
    type IntoIter = slice::IterMut<'a, T>;
    type Item = &'a mut T;

    #[inline]
    fn into_iter(self) -> slice::IterMut<'a, T> {
        self.occ = self.len();
        self.inner.iter_mut()
    }
}

impl<T> Index<Column> for Row<T> {
    type Output = T;

    #[inline]
    fn index(&self, index: Column) -> &T {
        &self.inner[index.0]
    }
}

impl<T> IndexMut<Column> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: Column) -> &mut T {
        self.occ = max(self.occ, *index + 1);
        &mut self.inner[index.0]
    }
}

impl<T> Index<Range<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: Range<Column>) -> &[T] {
        &self.inner[(index.start.0)..(index.end.0)]
    }
}

impl<T> IndexMut<Range<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: Range<Column>) -> &mut [T] {
        self.occ = max(self.occ, *index.end);
        &mut self.inner[(index.start.0)..(index.end.0)]
    }
}

impl<T> Index<RangeTo<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: RangeTo<Column>) -> &[T] {
        &self.inner[..(index.end.0)]
    }
}

impl<T> IndexMut<RangeTo<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: RangeTo<Column>) -> &mut [T] {
        self.occ = max(self.occ, *index.end);
        &mut self.inner[..(index.end.0)]
    }
}

impl<T> Index<RangeFrom<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: RangeFrom<Column>) -> &[T] {
        &self.inner[(index.start.0)..]
    }
}

impl<T> IndexMut<RangeFrom<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: RangeFrom<Column>) -> &mut [T] {
        self.occ = self.len();
        &mut self.inner[(index.start.0)..]
    }
}

impl<T> Index<RangeFull> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, _: RangeFull) -> &[T] {
        &self.inner[..]
    }
}

impl<T> IndexMut<RangeFull> for Row<T> {
    #[inline]
    fn index_mut(&mut self, _: RangeFull) -> &mut [T] {
        self.occ = self.len();
        &mut self.inner[..]
    }
}

impl<T> Index<RangeToInclusive<Column>> for Row<T> {
    type Output = [T];

    #[inline]
    fn index(&self, index: RangeToInclusive<Column>) -> &[T] {
        &self.inner[..=(index.end.0)]
    }
}

impl<T> IndexMut<RangeToInclusive<Column>> for Row<T> {
    #[inline]
    fn index_mut(&mut self, index: RangeToInclusive<Column>) -> &mut [T] {
        self.occ = max(self.occ, *index.end + 1);
        &mut self.inner[..=(index.end.0)]
    }
}
