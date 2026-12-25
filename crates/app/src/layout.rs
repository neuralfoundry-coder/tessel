//! The split tree of one tab. All geometry is in whole physical pixels.

use std::collections::HashSet;

use protocol::SessionId;
use render::Rect;
use serde::{Deserialize, Deserializer, Serialize, de};
use serde_json::Value;

const DEFAULT_MIN_SIZE: (u32, u32) = (80, 48);
/// Deeper trees could not be read back: JSON parsers limit nesting.
const MAX_DEPTH: usize = 48;

/// How the two halves of a split are arranged.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Axis {
    /// Side by side.
    Horizontal,
    /// One above the other.
    Vertical,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    fn axis(self) -> Axis {
        match self {
            Direction::Left | Direction::Right => Axis::Horizontal,
            Direction::Up | Direction::Down => Axis::Vertical,
        }
    }

    fn sign(self) -> i64 {
        match self {
            Direction::Left | Direction::Up => -1,
            Direction::Right | Direction::Down => 1,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseOutcome {
    /// The pane is gone; focus this one next.
    Closed {
        focus: SessionId,
    },
    /// It was the only pane. The tree is unchanged; close the tab.
    LastPane,
    NotFound,
}

/// Identifies a split for as long as the tree's structure does not change.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct DividerId(usize);

#[derive(Clone, Debug)]
pub struct Divider {
    pub id: DividerId,
    /// Axis of the split: `Horizontal` means a vertical bar dragged left and right.
    pub axis: Axis,
    /// Exactly the gap between the two halves, so empty when the gap is 0.
    pub rect: Rect,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(untagged)]
enum Node {
    Pane {
        pane: SessionId,
    },
    Split {
        axis: Axis,
        ratio: f64,
        first: Box<Node>,
        second: Box<Node>,
    },
}

/// A binary split tree whose leaves are sessions. It always has at least one pane.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(transparent)]
pub struct PaneTree {
    root: Node,
    #[serde(skip)]
    min_size: (u32, u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Px {
    x: i64,
    y: i64,
    w: i64,
    h: i64,
}

impl Px {
    fn from_area(area: &Rect) -> Self {
        // Round the edges, not the size, so neighbouring areas still meet.
        let edge = |v: f32| if v.is_finite() { v.round() as i64 } else { 0 };
        let (x, y) = (edge(area.x), edge(area.y));
        Self {
            x,
            y,
            w: (edge(area.x + area.w) - x).max(0),
            h: (edge(area.y + area.h) - y).max(0),
        }
    }

    fn to_rect(self) -> Rect {
        Rect {
            x: self.x as f32,
            y: self.y as f32,
            w: self.w as f32,
            h: self.h as f32,
        }
    }

    fn start(&self, axis: Axis) -> i64 {
        if axis == Axis::Horizontal {
            self.x
        } else {
            self.y
        }
    }

    fn len(&self, axis: Axis) -> i64 {
        if axis == Axis::Horizontal {
            self.w
        } else {
            self.h
        }
    }

    fn slice(&self, axis: Axis, offset: i64, len: i64) -> Self {
        match axis {
            Axis::Horizontal => Self {
                x: self.x + offset,
                w: len,
                ..*self
            },
            Axis::Vertical => Self {
                y: self.y + offset,
                h: len,
                ..*self
            },
        }
    }
}

fn cross(axis: Axis) -> Axis {
    match axis {
        Axis::Horizontal => Axis::Vertical,
        Axis::Vertical => Axis::Horizontal,
    }
}

fn whole_gap(gap: f32) -> i64 {
    if gap.is_finite() {
        gap.round().max(0.0) as i64
    } else {
        0
    }
}

/// Pixel sizes that apply to a whole layout pass.
#[derive(Clone, Copy)]
struct Metrics {
    gap: i64,
    min: (u32, u32),
}

/// A split with its place on screen.
struct PlacedSplit {
    axis: Axis,
    area: Px,
    gap: i64,
    /// Length of the first half and the range it may take.
    first_len: i64,
    range: (i64, i64),
}

impl PlacedSplit {
    fn new(axis: Axis, ratio: f64, first: &Node, second: &Node, area: Px, m: Metrics) -> Self {
        let gap = m.gap.min(area.len(axis));
        let room = area.len(axis) - gap;
        let (min_first, min_second) = (first.min_len(axis, m), second.min_len(axis, m));
        let range = if min_first + min_second <= room {
            (min_first, room - min_second)
        } else {
            // Too small for both minimums: shrink the halves in proportion.
            let share = room * min_first / (min_first + min_second).max(1);
            (share, share)
        };
        let wanted = (room as f64 * ratio).round() as i64;
        Self {
            axis,
            area,
            gap,
            first_len: wanted.clamp(range.0, range.1),
            range,
        }
    }

    fn room(&self) -> i64 {
        self.area.len(self.axis) - self.gap
    }

    fn first(&self) -> Px {
        self.area.slice(self.axis, 0, self.first_len)
    }

    fn divider(&self) -> Px {
        self.area.slice(self.axis, self.first_len, self.gap)
    }

    fn second(&self) -> Px {
        self.area.slice(
            self.axis,
            self.first_len + self.gap,
            self.room() - self.first_len,
        )
    }
}

impl Node {
    fn min_len(&self, axis: Axis, m: Metrics) -> i64 {
        match self {
            Node::Pane { .. } => i64::from(if axis == Axis::Horizontal {
                m.min.0
            } else {
                m.min.1
            }),
            Node::Split {
                axis: split,
                first,
                second,
                ..
            } => {
                let (a, b) = (first.min_len(axis, m), second.min_len(axis, m));
                if *split == axis {
                    a + m.gap + b
                } else {
                    a.max(b)
                }
            }
        }
    }

    /// Visits panes and splits top-down, first half before second.
    fn place(
        &self,
        area: Px,
        m: Metrics,
        on_pane: &mut impl FnMut(SessionId, Px),
        on_split: &mut impl FnMut(&PlacedSplit),
    ) {
        match self {
            Node::Pane { pane } => on_pane(*pane, area),
            Node::Split {
                axis,
                ratio,
                first,
                second,
            } => {
                let placed = PlacedSplit::new(*axis, *ratio, first, second, area, m);
                on_split(&placed);
                first.place(placed.first(), m, on_pane, on_split);
                second.place(placed.second(), m, on_pane, on_split);
            }
        }
    }

    fn collect(&self, out: &mut Vec<SessionId>) {
        match self {
            Node::Pane { pane } => out.push(*pane),
            Node::Split { first, second, .. } => {
                first.collect(out);
                second.collect(out);
            }
        }
    }

    fn first_pane(&self) -> SessionId {
        match self {
            Node::Pane { pane } => *pane,
            Node::Split { first, .. } => first.first_pane(),
        }
    }

    fn last_pane(&self) -> SessionId {
        match self {
            Node::Pane { pane } => *pane,
            Node::Split { second, .. } => second.last_pane(),
        }
    }

    fn contains(&self, id: SessionId) -> bool {
        match self {
            Node::Pane { pane } => *pane == id,
            Node::Split { first, second, .. } => first.contains(id) || second.contains(id),
        }
    }

    fn find_mut(&mut self, id: SessionId, depth: usize) -> Option<(&mut Node, usize)> {
        match self {
            Node::Pane { pane } if *pane == id => Some((self, depth)),
            Node::Pane { .. } => None,
            Node::Split { first, second, .. } => {
                if first.contains(id) {
                    first.find_mut(id, depth + 1)
                } else {
                    second.find_mut(id, depth + 1)
                }
            }
        }
    }

    /// Removes a pane from below this node and returns the pane to focus next.
    fn remove(&mut self, id: SessionId) -> Option<SessionId> {
        let Node::Split { first, second, .. } = self else {
            return None;
        };
        let is_target = |node: &Node| matches!(node, Node::Pane { pane } if *pane == id);
        let (survivor, focus) = if is_target(first) {
            let focus = second.first_pane();
            (second, focus)
        } else if is_target(second) {
            let focus = first.last_pane();
            (first, focus)
        } else {
            return first.remove(id).or_else(|| second.remove(id));
        };
        *self = std::mem::replace(survivor, Node::Pane { pane: id });
        Some(focus)
    }

    /// The `index`-th split in the order `place` visits them, with its area.
    fn split_mut(
        &mut self,
        index: &mut usize,
        area: Px,
        m: Metrics,
    ) -> Option<(PlacedSplit, &mut f64)> {
        let Node::Split {
            axis,
            ratio,
            first,
            second,
        } = self
        else {
            return None;
        };
        let placed = PlacedSplit::new(*axis, *ratio, first, second, area, m);
        if *index == 0 {
            return Some((placed, ratio));
        }
        *index -= 1;
        first
            .split_mut(index, placed.first(), m)
            .or_else(|| second.split_mut(index, placed.second(), m))
    }

    /// Index (as in `split_mut`) of the innermost split around `id` along `axis`.
    fn nearest_split(&self, id: SessionId, wanted: Axis, next: &mut usize) -> Option<usize> {
        let Node::Split {
            axis,
            first,
            second,
            ..
        } = self
        else {
            return None;
        };
        let own = *next;
        *next += 1;
        let inner = if first.contains(id) {
            first.nearest_split(id, wanted, next)
        } else {
            *next += first.split_count();
            second.nearest_split(id, wanted, next)
        };
        inner.or((*axis == wanted).then_some(own))
    }

    fn split_count(&self) -> usize {
        match self {
            Node::Pane { .. } => 0,
            Node::Split { first, second, .. } => 1 + first.split_count() + second.split_count(),
        }
    }

    /// Reads what it can: bad or repeated panes vanish and their sibling takes the space.
    fn from_json(value: &Value, seen: &mut HashSet<SessionId>) -> Option<Node> {
        if let Some(pane) = value.get("pane").and_then(Value::as_u64) {
            return seen.insert(pane).then_some(Node::Pane { pane });
        }
        let mut half = |key| value.get(key).and_then(|v| Node::from_json(v, seen));
        match (half("first"), half("second")) {
            (Some(first), Some(second)) => {
                let axis = match value.get("axis").and_then(Value::as_str) {
                    Some("vertical") => Axis::Vertical,
                    _ => Axis::Horizontal,
                };
                let ratio = value.get("ratio").and_then(Value::as_f64).unwrap_or(0.5);
                Some(Node::Split {
                    axis,
                    ratio: ratio.clamp(0.0, 1.0),
                    first: Box::new(first),
                    second: Box::new(second),
                })
            }
            (first, second) => first.or(second),
        }
    }
}

impl<'de> Deserialize<'de> for PaneTree {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = Value::deserialize(deserializer)?;
        let root = Node::from_json(&value, &mut HashSet::new())
            .ok_or_else(|| de::Error::custom("the layout has no usable pane"))?;
        Ok(Self {
            root,
            min_size: DEFAULT_MIN_SIZE,
        })
    }
}

impl PaneTree {
    pub fn new(id: SessionId) -> Self {
        Self {
            root: Node::Pane { pane: id },
            min_size: DEFAULT_MIN_SIZE,
        }
    }

    /// Smallest pane size in pixels. Not serialized; set it again after loading and when
    /// the cell size changes.
    pub fn set_min_size(&mut self, width: u32, height: u32) {
        self.min_size = (width.max(1), height.max(1));
    }

    /// Panes in layout order.
    pub fn sessions(&self) -> Vec<SessionId> {
        let mut out = Vec::new();
        self.root.collect(&mut out);
        out
    }

    pub fn contains(&self, id: SessionId) -> bool {
        self.root.contains(id)
    }

    /// Whether halving the pane leaves both halves at least the minimum size.
    pub fn can_split(&self, target: SessionId, axis: Axis, area: &Rect, gap: f32) -> bool {
        let m = self.metrics(gap);
        let min = i64::from(if axis == Axis::Horizontal {
            m.min.0
        } else {
            m.min.1
        });
        self.placed(area, m)
            .iter()
            .any(|(id, px)| *id == target && px.len(axis) >= 2 * min + m.gap)
    }

    /// Splits `target` in half and puts `new` on the right or bottom. Returns false if
    /// `target` is missing, `new` is already present, or the tree is too deep.
    /// Check [`PaneTree::can_split`] first; this does not look at pixel sizes.
    pub fn split(&mut self, target: SessionId, new: SessionId, axis: Axis) -> bool {
        if self.contains(new) {
            return false;
        }
        let Some((node, depth)) = self.root.find_mut(target, 0) else {
            return false;
        };
        if depth >= MAX_DEPTH {
            return false;
        }
        *node = Node::Split {
            axis,
            ratio: 0.5,
            first: Box::new(Node::Pane { pane: target }),
            second: Box::new(Node::Pane { pane: new }),
        };
        true
    }

    /// Removes a pane; its sibling takes over the space.
    pub fn close(&mut self, id: SessionId) -> CloseOutcome {
        match &self.root {
            Node::Pane { pane } if *pane == id => CloseOutcome::LastPane,
            _ => match self.root.remove(id) {
                Some(focus) => CloseOutcome::Closed { focus },
                None => CloseOutcome::NotFound,
            },
        }
    }

    /// Puts another session in a pane, e.g. after restoring a dead one.
    pub fn replace(&mut self, old: SessionId, new: SessionId) -> bool {
        if self.contains(new) {
            return false;
        }
        match self.root.find_mut(old, 0) {
            Some((node, _)) => {
                *node = Node::Pane { pane: new };
                true
            }
            None => false,
        }
    }

    fn metrics(&self, gap: f32) -> Metrics {
        Metrics {
            gap: whole_gap(gap),
            min: self.min_size,
        }
    }

    fn placed(&self, area: &Rect, m: Metrics) -> Vec<(SessionId, Px)> {
        let mut out = Vec::new();
        self.root.place(
            Px::from_area(area),
            m,
            &mut |id, px| out.push((id, px)),
            &mut |_| {},
        );
        out
    }

    /// Pane rectangles. With the dividers they tile the (rounded) area exactly. Panes keep
    /// their minimum size as long as the area has room for all of them.
    pub fn rects(&self, area: &Rect, gap: f32) -> Vec<(SessionId, Rect)> {
        self.placed(area, self.metrics(gap))
            .into_iter()
            .map(|(id, px)| (id, px.to_rect()))
            .collect()
    }

    pub fn dividers(&self, area: &Rect, gap: f32) -> Vec<Divider> {
        let mut out = Vec::new();
        self.root.place(
            Px::from_area(area),
            self.metrics(gap),
            &mut |_, _| {},
            &mut |split| {
                out.push(Divider {
                    id: DividerId(out.len()),
                    axis: split.axis,
                    rect: split.divider().to_rect(),
                });
            },
        );
        out
    }

    /// The closest pane in a direction, by position on screen. Among equally close panes
    /// the one sharing the longest edge wins, then the top or left one.
    pub fn focus_direction(
        &self,
        from: SessionId,
        direction: Direction,
        area: &Rect,
        gap: f32,
    ) -> Option<SessionId> {
        let panes = self.placed(area, self.metrics(gap));
        let (_, origin) = *panes.iter().find(|(id, _)| *id == from)?;
        let axis = direction.axis();
        let side = cross(axis);
        let end = |px: &Px, axis| px.start(axis) + px.len(axis);
        panes
            .iter()
            .filter(|(id, _)| *id != from)
            .filter_map(|(id, px)| {
                let distance = if direction.sign() > 0 {
                    px.start(axis) - end(&origin, axis)
                } else {
                    origin.start(axis) - end(px, axis)
                };
                let overlap =
                    end(px, side).min(end(&origin, side)) - px.start(side).max(origin.start(side));
                (distance >= 0 && overlap > 0)
                    .then_some(((distance, -overlap, px.start(side)), *id))
            })
            .min()
            .map(|(_, id)| id)
    }

    /// Moves the divider nearest to a pane by `pixels`. Returns false if nothing moved.
    pub fn resize_split(
        &mut self,
        id: SessionId,
        direction: Direction,
        pixels: f32,
        area: &Rect,
        gap: f32,
    ) -> bool {
        if !self.contains(id) {
            return false;
        }
        let Some(index) = self.root.nearest_split(id, direction.axis(), &mut 0) else {
            return false;
        };
        let delta = direction.sign() * whole_gap(pixels);
        self.move_divider(index, area, gap, |split| split.first_len + delta)
    }

    /// Moves a divider so that it starts at `position`, an x or y coordinate in the same
    /// space as `area`. Returns false if nothing moved.
    pub fn drag_divider(&mut self, id: DividerId, position: f32, area: &Rect, gap: f32) -> bool {
        if !position.is_finite() {
            return false;
        }
        let position = position.round() as i64;
        self.move_divider(id.0, area, gap, |split| {
            position - split.area.start(split.axis)
        })
    }

    fn move_divider(
        &mut self,
        mut index: usize,
        area: &Rect,
        gap: f32,
        target: impl FnOnce(&PlacedSplit) -> i64,
    ) -> bool {
        let m = self.metrics(gap);
        let Some((split, ratio)) = self.root.split_mut(&mut index, Px::from_area(area), m) else {
            return false;
        };
        let new_len = target(&split).clamp(split.range.0, split.range.1);
        if new_len == split.first_len {
            return false;
        }
        *ratio = new_len as f64 / split.room() as f64;
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(w: f32, h: f32) -> Rect {
        Rect {
            x: 0.0,
            y: 0.0,
            w,
            h,
        }
    }

    /// 1 on the left; 2 over 3 on the right.
    fn sample() -> PaneTree {
        let mut tree = PaneTree::new(1);
        assert!(tree.split(1, 2, Axis::Horizontal));
        assert!(tree.split(2, 3, Axis::Vertical));
        tree
    }

    fn tuple(r: &Rect) -> (f32, f32, f32, f32) {
        (r.x, r.y, r.w, r.h)
    }

    fn rect_of(tree: &PaneTree, id: SessionId, area: &Rect, gap: f32) -> (f32, f32, f32, f32) {
        let rects = tree.rects(area, gap);
        tuple(&rects.iter().find(|(i, _)| *i == id).unwrap().1)
    }

    /// Counts how often each pixel is covered by a pane or a divider.
    fn assert_tiles(tree: &PaneTree, area: &Rect, gap: f32) {
        let px = Px::from_area(area);
        let mut grid = vec![0u8; (px.w * px.h) as usize];
        let mut fill = |r: &Rect| {
            assert_eq!(
                tuple(r),
                (r.x.round(), r.y.round(), r.w.round(), r.h.round())
            );
            for y in r.y as i64..(r.y + r.h) as i64 {
                for x in r.x as i64..(r.x + r.w) as i64 {
                    grid[((y - px.y) * px.w + (x - px.x)) as usize] += 1;
                }
            }
        };
        tree.rects(area, gap).iter().for_each(|(_, r)| fill(r));
        tree.dividers(area, gap).iter().for_each(|d| fill(&d.rect));
        assert!(grid.iter().all(|n| *n == 1), "{area:?} gap {gap}");
    }

    #[test]
    fn rects_tile_exactly() {
        let mut tree = sample();
        tree.split(3, 4, Axis::Horizontal);
        tree.split(1, 5, Axis::Vertical);
        tree.set_min_size(20, 10);
        for gap in [0.0, 1.0, 2.4, 7.0] {
            for (w, h) in [
                (301.0, 199.0),
                (100.0, 57.0),
                (33.0, 9.0),
                (5.0, 5.0),
                (0.0, 10.0),
            ] {
                assert_tiles(&tree, &area(w, h), gap);
            }
            assert_tiles(
                &tree,
                &Rect {
                    x: 3.4,
                    y: 7.6,
                    w: 200.3,
                    h: 100.9,
                },
                gap,
            );
        }
    }

    #[test]
    fn layout_positions() {
        let tree = sample();
        let area = area(1002.0, 602.0);
        assert_eq!(rect_of(&tree, 1, &area, 2.0), (0.0, 0.0, 500.0, 602.0));
        assert_eq!(rect_of(&tree, 2, &area, 2.0), (502.0, 0.0, 500.0, 300.0));
        assert_eq!(rect_of(&tree, 3, &area, 2.0), (502.0, 302.0, 500.0, 300.0));
        assert_eq!(tree.dividers(&area, 2.0).len(), 2);
    }

    #[test]
    fn closing_collapses_the_parent() {
        let mut tree = sample();
        assert_eq!(tree.close(9), CloseOutcome::NotFound);
        assert_eq!(tree.close(2), CloseOutcome::Closed { focus: 3 });
        assert_eq!(
            rect_of(&tree, 3, &area(1000.0, 600.0), 0.0),
            (500.0, 0.0, 500.0, 600.0)
        );
        assert_eq!(tree.close(1), CloseOutcome::Closed { focus: 3 });
        assert_eq!(tree, PaneTree::new(3));
        assert_eq!(tree.close(3), CloseOutcome::LastPane);
        assert_eq!(tree.sessions(), [3]);
    }

    #[test]
    fn split_and_replace_reject_bad_ids() {
        let mut tree = sample();
        assert!(!tree.split(9, 10, Axis::Vertical));
        assert!(!tree.split(1, 3, Axis::Vertical));
        assert!(!tree.replace(1, 2));
        assert!(!tree.replace(9, 10));
        assert!(tree.replace(2, 7));
        assert_eq!(tree.sessions(), [1, 7, 3]);
    }

    #[test]
    fn focus_follows_geometry() {
        let mut tree = sample();
        tree.split(1, 4, Axis::Vertical); // 1 over 4 on the left
        let area = area(1000.0, 600.0);
        let go = |tree: &PaneTree, from, dir| tree.focus_direction(from, dir, &area, 2.0);
        assert_eq!(go(&tree, 1, Direction::Right), Some(2));
        assert_eq!(go(&tree, 4, Direction::Right), Some(3));
        assert_eq!(go(&tree, 3, Direction::Left), Some(4));
        assert_eq!(go(&tree, 3, Direction::Up), Some(2));
        assert_eq!(go(&tree, 1, Direction::Left), None);
        assert_eq!(go(&tree, 1, Direction::Up), None);
        assert_eq!(go(&tree, 99, Direction::Up), None);

        // With the left divider lower, pane 1 shares most of pane 3's edge.
        assert!(tree.resize_split(1, Direction::Down, 200.0, &area, 2.0));
        assert_eq!(go(&tree, 3, Direction::Left), Some(1));
    }

    #[test]
    fn resizing_moves_the_nearest_divider_and_stops_at_the_minimum() {
        let mut tree = sample();
        tree.set_min_size(100, 50);
        let area = area(1000.0, 600.0);
        assert!(tree.resize_split(3, Direction::Up, 30.0, &area, 0.0));
        assert_eq!(rect_of(&tree, 3, &area, 0.0), (500.0, 270.0, 500.0, 330.0));
        assert!(tree.resize_split(3, Direction::Left, 9999.0, &area, 0.0));
        assert_eq!(rect_of(&tree, 1, &area, 0.0).2, 100.0);
        assert!(!tree.resize_split(3, Direction::Left, 10.0, &area, 0.0));
        // The limit does not build up: moving back takes effect at once.
        assert!(tree.resize_split(3, Direction::Right, 10.0, &area, 0.0));
        assert_eq!(rect_of(&tree, 1, &area, 0.0).2, 110.0);
        assert!(!tree.resize_split(1, Direction::Up, 10.0, &area, 0.0));
        assert!(!tree.resize_split(99, Direction::Left, 10.0, &area, 0.0));
    }

    #[test]
    fn dragging_places_the_divider() {
        let mut tree = sample();
        tree.split(1, 4, Axis::Vertical);
        let area = Rect {
            x: 10.0,
            y: 20.0,
            w: 1000.0,
            h: 600.0,
        };
        for (i, target) in [(0, 300.0), (1, 200.0), (2, 400.0)] {
            let id = tree.dividers(&area, 4.0)[i].id;
            assert!(tree.drag_divider(id, target, &area, 4.0));
            let divider = &tree.dividers(&area, 4.0)[i];
            let at = if divider.axis == Axis::Horizontal {
                divider.rect.x
            } else {
                divider.rect.y
            };
            assert_eq!(at, target);
        }
        assert!(!tree.drag_divider(DividerId(77), 5.0, &area, 4.0));
        assert!(!tree.drag_divider(DividerId(0), f32::NAN, &area, 4.0));
    }

    #[test]
    fn minimum_size_is_kept_when_shrinking() {
        let mut tree = sample();
        tree.set_min_size(100, 50);
        let large = area(1000.0, 600.0);
        tree.resize_split(1, Direction::Left, 350.0, &large, 0.0); // 150 : 850
        assert_eq!(rect_of(&tree, 1, &area(300.0, 100.0), 0.0).2, 100.0);
        assert!(tree.can_split(1, Axis::Vertical, &large, 0.0));
        assert!(!tree.can_split(1, Axis::Horizontal, &large, 0.0));
        assert!(!tree.can_split(99, Axis::Vertical, &large, 0.0));
    }

    #[test]
    fn json_round_trip_even_when_deep() {
        let mut tree = sample();
        tree.resize_split(1, Direction::Left, 123.0, &area(1000.0, 600.0), 2.0);
        for id in 4.. {
            if !tree.split(id - 1, id, Axis::Vertical) {
                break;
            }
        }
        let json = serde_json::to_string(&tree).unwrap();
        assert_eq!(serde_json::from_str::<PaneTree>(&json).unwrap(), tree);
    }

    #[test]
    fn damaged_json_keeps_what_it_can() {
        let parse = |json: &str| serde_json::from_str::<PaneTree>(json);
        let tree = parse(
            r#"{"axis":"diagonal","ratio":"x","extra":1,
                "first":{"pane":1},
                "second":{"axis":"vertical","ratio":7,"first":{"pane":1},"second":{"pane":2}}}"#,
        )
        .unwrap();
        assert_eq!(tree.sessions(), [1, 2]);
        assert_eq!(rect_of(&tree, 1, &area(1000.0, 600.0), 0.0).2, 500.0);
        assert_eq!(parse(r#"{"first":{"pane":5}}"#).unwrap(), PaneTree::new(5));
        for bad in ["{}", "null", "3", r#"{"pane":-1}"#] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
