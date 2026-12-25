# Vendored alacritty_terminal 0.26.0

Copied from crates.io (Apache-2.0, see LICENSE-APACHE) and modified. Changes:

- `grid/row.rs`: `RowMark` and `Row::marks`, cleared by `Row::reset`.
- `grid/row.rs`: `grow` and `append` keep `occ` valid. Upstream leaves stale backgrounds behind
  when a widened row is reset.
- `grid/resize.rs`: reflow moves marks with the cells they precede.
- `grid/storage.rs`: `swap` no longer assumes the size of `Row`.
- Bulk input: `Term::input_ascii` and `Term::input_wide` in `term/mod.rs`, on top of `write_ascii`
  and `write_wide` in `grid/mod.rs` and `grid/row.rs`. They must behave exactly like
  `Handler::input`; term-core's `matches_the_plain_parser` test checks that.
- Scrolling: `Storage::rotate` avoids a division, and `Grid::scroll_up` prefetches the row that will
  be recycled next.
- `term/mod.rs`: read accessors, `primary_grid` and `primary_grid_mut`.
- The ref tests, which need large fixtures, are not included.
