//! Box drawing, blocks, Braille, sextants, and Powerline separators drawn to fill the
//! cell exactly, so neighbouring cells join without seams.

struct Canvas {
    w: i32,
    h: i32,
    data: Vec<u8>,
}

impl Canvas {
    fn fill(&mut self, x0: i32, y0: i32, x1: i32, y1: i32, value: u8) {
        for y in y0.max(0)..y1.min(self.h) {
            for x in x0.max(0)..x1.min(self.w) {
                self.data[(y * self.w + x) as usize] = value;
            }
        }
    }

    /// Antialiased coverage from a point-in-shape test.
    fn shape(&mut self, inside: impl Fn(f32, f32) -> bool) {
        const N: i32 = 8;
        for y in 0..self.h {
            for x in 0..self.w {
                let mut hits = 0;
                for sy in 0..N {
                    for sx in 0..N {
                        let px = x as f32 + (sx as f32 + 0.5) / N as f32;
                        let py = y as f32 + (sy as f32 + 0.5) / N as f32;
                        hits += i32::from(inside(px, py));
                    }
                }
                self.blend(x, y, hits as f32 / (N * N) as f32);
            }
        }
    }

    /// Stroke of width `t` around the zero set of a distance function.
    fn stroke(&mut self, t: f32, distance: impl Fn(f32, f32) -> f32) {
        for y in 0..self.h {
            for x in 0..self.w {
                let d = distance(x as f32 + 0.5, y as f32 + 0.5);
                self.blend(x, y, (t / 2.0 + 0.5 - d).clamp(0.0, 1.0));
            }
        }
    }

    fn blend(&mut self, x: i32, y: i32, coverage: f32) {
        let p = &mut self.data[(y * self.w + x) as usize];
        *p = (*p).max((coverage * 255.0).round() as u8);
    }
}

fn segment_distance(px: f32, py: f32, (ax, ay): (f32, f32), (bx, by): (f32, f32)) -> f32 {
    let (dx, dy) = (bx - ax, by - ay);
    let t = (((px - ax) * dx + (py - ay) * dy) / (dx * dx + dy * dy)).clamp(0.0, 1.0);
    (px - ax - t * dx).hypot(py - ay - t * dy)
}

pub fn is_procedural(ch: char) -> bool {
    matches!(ch as u32,
        0x2500..=0x259F | 0x2800..=0x28FF | 0xE0B0..=0xE0BF | 0x1FB00..=0x1FB3B)
}

/// Coverage mask of `w * h` pixels, or `None` when `ch` comes from a font. `t` is the
/// light line thickness.
pub fn draw(ch: char, w: u32, h: u32, t: u32) -> Option<Vec<u8>> {
    if !is_procedural(ch) {
        return None;
    }
    let mut c = Canvas {
        w: w as i32,
        h: h as i32,
        data: vec![0; (w * h) as usize],
    };
    let t = t as i32;
    match ch as u32 {
        cp @ 0x2500..=0x257F => box_drawing(&mut c, cp, t),
        cp @ 0x2580..=0x259F => block(&mut c, cp),
        cp @ 0x2800..=0x28FF => braille(&mut c, cp - 0x2800),
        cp @ 0xE0B0..=0xE0BF => powerline(&mut c, cp, t),
        cp => sextant(&mut c, cp - 0x1FB00),
    }
    Some(c.data)
}

const LIGHT: u8 = 1;
const HEAVY: u8 = 2;
const DOUBLE: u8 = 3;

/// Weights of the up, right, down, left arms for U+2500..=U+257F. Zero means the
/// character has its own drawing code.
#[rustfmt::skip]
const ARMS: [u16; 128] = [
    0x0101, 0x0202, 0x1010, 0x2020, 0, 0, 0, 0, 0, 0, 0, 0, 0x0110, 0x0210, 0x0120, 0x0220,
    0x0011, 0x0012, 0x0021, 0x0022, 0x1100, 0x1200, 0x2100, 0x2200,
    0x1001, 0x1002, 0x2001, 0x2002, 0x1110, 0x1210, 0x2110, 0x1120,
    0x2120, 0x2210, 0x1220, 0x2220, 0x1011, 0x1012, 0x2011, 0x1021,
    0x2021, 0x2012, 0x1022, 0x2022, 0x0111, 0x0112, 0x0211, 0x0212,
    0x0121, 0x0122, 0x0221, 0x0222, 0x1101, 0x1102, 0x1201, 0x1202,
    0x2101, 0x2102, 0x2201, 0x2202, 0x1111, 0x1112, 0x1211, 0x1212,
    0x2111, 0x1121, 0x2121, 0x2112, 0x2211, 0x1122, 0x1221, 0x2212,
    0x1222, 0x2122, 0x2221, 0x2222, 0, 0, 0, 0,
    0x0303, 0x3030, 0x0310, 0x0130, 0x0330, 0x0013, 0x0031, 0x0033,
    0x1300, 0x3100, 0x3300, 0x1003, 0x3001, 0x3003, 0x1310, 0x3130,
    0x3330, 0x1013, 0x3031, 0x3033, 0x0313, 0x0131, 0x0333, 0x1303,
    0x3101, 0x3303, 0x1313, 0x3131, 0x3333, 0, 0, 0,
    0, 0, 0, 0, 0x0001, 0x1000, 0x0100, 0x0010,
    0x0002, 0x2000, 0x0200, 0x0020, 0x0201, 0x1020, 0x0102, 0x2010,
];

fn box_drawing(c: &mut Canvas, cp: u32, t: i32) {
    let (w, h) = (c.w, c.h);
    // Top left of the light strokes through the middle of the cell.
    let (cx, cy) = ((w - t) / 2, (h - t) / 2);
    let heavy = (t * 2).max(t + 1);
    let thickness = |weight| if weight == HEAVY { heavy } else { t };
    // Start of a centred stroke of the given thickness.
    let offset = |thick: i32| (thick - t) / 2;

    match cp {
        0x2504..=0x250B | 0x254C..=0x254F => {
            let (n, weight, vertical) = match cp {
                0x2504..=0x250B => {
                    let i = cp - 0x2504;
                    (3 + (i / 4) as i32, 1 + (i % 2) as u8, i % 4 >= 2)
                }
                _ => (2, 1 + (cp % 2) as u8, cp >= 0x254E),
            };
            let thick = thickness(weight);
            let len = if vertical { h } else { w };
            let gap = (len / (n * 3)).max(1);
            for i in 0..n {
                let a = len * i / n + gap / 2;
                let b = (len * (i + 1) / n + gap / 2 - gap).max(a + 1);
                if vertical {
                    let x = cx - offset(thick);
                    c.fill(x, a, x + thick, b, 255);
                } else {
                    let y = cy - offset(thick);
                    c.fill(a, y, b, y + thick, 255);
                }
            }
        }
        0x256D..=0x2570 => {
            let half = t as f32 / 2.0;
            let (mx, my) = (cx as f32 + half, cy as f32 + half);
            let right = matches!(cp, 0x256D | 0x2570);
            let down = matches!(cp, 0x256D | 0x256E);
            let (sx, sy) = (
                if right { 1.0 } else { -1.0 },
                if down { 1.0 } else { -1.0 },
            );
            let room_x = if right { w as f32 - mx } else { mx };
            let room_y = if down { h as f32 - my } else { my };
            // Half a pixel short, so that the pixel at the cell's edge is a plain line.
            let r = room_x.min(room_y) - 0.5;
            c.stroke(t as f32, |x, y| {
                // Mirrored so that the arc always goes right and down.
                let (dx, dy) = ((x - mx) * sx, (y - my) * sy);
                if dx >= r {
                    dy.abs()
                } else if dy >= r {
                    dx.abs()
                } else {
                    ((dx - r).hypot(dy - r) - r).abs()
                }
            });
        }
        0x2571..=0x2573 => {
            let (wf, hf) = (w as f32, h as f32);
            if cp != 0x2572 {
                c.stroke(t as f32, |x, y| {
                    segment_distance(x, y, (0.0, hf), (wf, 0.0))
                });
            }
            if cp != 0x2571 {
                c.stroke(t as f32, |x, y| {
                    segment_distance(x, y, (0.0, 0.0), (wf, hf))
                });
            }
        }
        _ => {
            let arms = ARMS[(cp - 0x2500) as usize];
            let arm = |shift: u32| ((arms >> shift) & 0xF) as u8;
            let (up, right, down, left) = (arm(12), arm(8), arm(4), arm(0));
            if [up, right, down, left].contains(&DOUBLE) {
                double_lines(c, [up, right, down, left], (cx, cy), t);
                return;
            }
            // Each arm runs to the far side of the thickest perpendicular stroke, which
            // closes corners. A straight line passes through the middle anyway.
            let v_max = thickness(up.max(down));
            let h_max = thickness(left.max(right));
            let (vx0, vx1) = (cx - offset(v_max), cx - offset(v_max) + v_max);
            let (hy0, hy1) = (cy - offset(h_max), cy - offset(h_max) + h_max);
            let mut horizontal = |weight, x0, x1| {
                let thick = thickness(weight);
                if weight != 0 {
                    c.fill(x0, cy - offset(thick), x1, cy - offset(thick) + thick, 255);
                }
            };
            horizontal(left, 0, vx1);
            horizontal(right, vx0, w);
            let mut vertical = |weight, y0, y1| {
                let thick = thickness(weight);
                if weight != 0 {
                    c.fill(cx - offset(thick), y0, cx - offset(thick) + thick, y1, 255);
                }
            };
            vertical(up, 0, hy1);
            vertical(down, hy0, h);
        }
    }
}

/// U+2550..=U+256C. Doubles are drawn as a band three strokes wide with the middle carved
/// out; single strokes are added last so they stop at, or cross, the right rail.
fn double_lines(c: &mut Canvas, [up, right, down, left]: [u8; 4], (cx, cy): (i32, i32), t: i32) {
    let (w, h) = (c.w, c.h);
    let double_v = up == DOUBLE || down == DOUBLE;
    let double_h = left == DOUBLE || right == DOUBLE;
    let single_v = up == LIGHT || down == LIGHT;
    let single_h = left == LIGHT || right == LIGHT;

    // Where double arms begin: past the other double's far rail, at the single's far side,
    // or simply at the centre when they run straight through.
    let reach = |perpendicular_double: bool| if perpendicular_double { t } else { 0 };
    let (rx, ry) = (reach(double_v), reach(double_h));
    let bands = |c: &mut Canvas, spread: i32, rx: i32, ry: i32, value: u8| {
        if left == DOUBLE {
            c.fill(0, cy - spread, cx + t + rx, cy + t + spread, value);
        }
        if right == DOUBLE {
            c.fill(cx - rx, cy - spread, w, cy + t + spread, value);
        }
        if up == DOUBLE {
            c.fill(cx - spread, 0, cx + t + spread, cy + t + ry, value);
        }
        if down == DOUBLE {
            c.fill(cx - spread, cy - ry, cx + t + spread, h, value);
        }
    };
    bands(c, t, rx, ry, 255);
    bands(c, 0, 0, 0, 0);

    let rail = |present: bool| if present { t } else { 0 };
    if single_v {
        let through = up == LIGHT && down == LIGHT;
        let y0 = if up == LIGHT {
            0
        } else if left == DOUBLE && right == DOUBLE {
            cy + t
        } else {
            cy - rail(double_h)
        };
        let y1 = if down == LIGHT {
            h
        } else if left == DOUBLE && right == DOUBLE {
            cy
        } else {
            cy + t + rail(double_h)
        };
        if through {
            c.fill(cx, 0, cx + t, h, 255);
        } else {
            c.fill(cx, y0, cx + t, y1, 255);
        }
    }
    if single_h {
        let through = left == LIGHT && right == LIGHT;
        let x0 = if up == DOUBLE && down == DOUBLE {
            cx + t
        } else {
            cx - rail(double_v)
        };
        let x1 = if up == DOUBLE && down == DOUBLE {
            cx
        } else {
            cx + t + rail(double_v)
        };
        if through {
            c.fill(0, cy, w, cy + t, 255);
        } else if left == LIGHT {
            c.fill(0, cy, x1, cy + t, 255);
        } else {
            c.fill(x0, cy, w, cy + t, 255);
        }
    }
}

/// `n` eighths of `len`, rounded so that complementary blocks share an edge.
fn eighths(len: i32, n: i32) -> i32 {
    (len * n + 4) / 8
}

fn block(c: &mut Canvas, cp: u32) {
    let (w, h) = (c.w, c.h);
    let (mx, my) = (eighths(w, 4), eighths(h, 4));
    match cp {
        0x2580 => c.fill(0, 0, w, my, 255),
        0x2581..=0x2588 => c.fill(0, eighths(h, 0x2588 - cp as i32), w, h, 255),
        0x2589..=0x258F => c.fill(0, 0, eighths(w, 0x2590 - cp as i32), h, 255),
        0x2590 => c.fill(mx, 0, w, h, 255),
        0x2591..=0x2593 => c.fill(0, 0, w, h, [64, 128, 191][(cp - 0x2591) as usize]),
        0x2594 => c.fill(0, 0, w, eighths(h, 1), 255),
        0x2595 => c.fill(eighths(w, 7), 0, w, h, 255),
        _ => {
            // Bits: upper left, upper right, lower left, lower right.
            let quadrants: u8 = [
                0b0100, 0b1000, 0b0001, 0b1101, 0b1001, 0b0111, 0b1011, 0b0010, 0b0110, 0b1110,
            ][(cp - 0x2596) as usize];
            for (bit, (x0, y0, x1, y1)) in [
                (0, 0, mx, my),
                (mx, 0, w, my),
                (0, my, mx, h),
                (mx, my, w, h),
            ]
            .into_iter()
            .enumerate()
            {
                if quadrants >> bit & 1 == 1 {
                    c.fill(x0, y0, x1, y1, 255);
                }
            }
        }
    }
}

fn sextant(c: &mut Canvas, index: u32) {
    // The code points skip the patterns that other blocks already cover.
    let mut bits = index + 1;
    bits += u32::from(bits >= 21);
    bits += u32::from(bits >= 42);
    let xs = [0, eighths(c.w, 4), c.w];
    let ys = [0, (c.h + 1) / 3, (c.h * 2 + 1) / 3, c.h];
    for i in 0..6 {
        if bits >> i & 1 == 1 {
            let (col, row) = (i % 2, i / 2);
            c.fill(xs[col], ys[row], xs[col + 1], ys[row + 1], 255);
        }
    }
}

fn braille(c: &mut Canvas, bits: u32) {
    let size = (c.w / 5).min(c.h / 8).max(1);
    for (bit, (col, row)) in [
        (0, 0),
        (0, 1),
        (0, 2),
        (1, 0),
        (1, 1),
        (1, 2),
        (0, 3),
        (1, 3),
    ]
    .into_iter()
    .enumerate()
    {
        if bits >> bit & 1 == 1 {
            let x = (c.w * (2 * col + 1) / 2 - size) / 2;
            let y = (c.h * (2 * row + 1) / 4 - size) / 2;
            c.fill(x, y, x + size, y + size, 255);
        }
    }
}

fn powerline(c: &mut Canvas, cp: u32, t: i32) {
    let (w, h, t) = (c.w as f32, c.h as f32, t as f32);
    let mid = h / 2.0;
    // Shapes that point left are the mirror image of those that point right.
    let mirrored = matches!(cp, 0xE0B2 | 0xE0B3 | 0xE0B6 | 0xE0B7);
    let flip = |x: f32| if mirrored { w - x } else { x };
    match cp {
        0xE0B0 | 0xE0B2 => c.shape(|x, y| flip(x) <= w * (1.0 - (y - mid).abs() / mid)),
        0xE0B1 | 0xE0B3 => {
            let tip = w - t / 2.0;
            c.stroke(t, |x, y| {
                let x = flip(x);
                segment_distance(x, y, (0.0, 0.0), (tip, mid)).min(segment_distance(
                    x,
                    y,
                    (0.0, h),
                    (tip, mid),
                ))
            });
        }
        0xE0B4 | 0xE0B6 => c.shape(|x, y| (flip(x) / w).hypot((y - mid) / mid) <= 1.0),
        0xE0B5 | 0xE0B7 => c.shape(|x, y| {
            let x = flip(x);
            (x / w).hypot((y - mid) / mid) <= 1.0
                && (x / (w - t)).hypot((y - mid) / (mid - t)) >= 1.0
        }),
        0xE0B8 => c.shape(|x, y| y / h >= x / w),
        0xE0BA => c.shape(|x, y| y / h >= 1.0 - x / w),
        0xE0BC => c.shape(|x, y| y / h <= 1.0 - x / w),
        0xE0BE => c.shape(|x, y| y / h <= x / w),
        0xE0B9 | 0xE0BF => c.stroke(t, |x, y| segment_distance(x, y, (0.0, 0.0), (w, h))),
        _ => c.stroke(t, |x, y| segment_distance(x, y, (0.0, h), (w, 0.0))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const SIZES: [(u32, u32, u32); 4] = [(8, 17, 1), (9, 19, 1), (11, 22, 1), (17, 36, 2)];

    fn at(mask: &[u8], w: u32, x: u32, y: u32) -> u8 {
        mask[(y * w + x) as usize]
    }

    /// Edge pixels lit along the top, right, bottom, and left of the cell.
    fn edges(ch: char, (w, h, t): (u32, u32, u32)) -> [Vec<u32>; 4] {
        let m = draw(ch, w, h, t).unwrap();
        let lit = |n: u32, f: &dyn Fn(u32) -> u8| (0..n).filter(|&i| f(i) == 255).collect();
        [
            lit(w, &|x| at(&m, w, x, 0)),
            lit(h, &|y| at(&m, w, w - 1, y)),
            lit(w, &|x| at(&m, w, x, h - 1)),
            lit(h, &|y| at(&m, w, 0, y)),
        ]
    }

    #[test]
    fn every_arm_meets_its_neighbour() {
        for size in SIZES {
            let reference = |weight: u8| {
                let (v, h) = match weight {
                    LIGHT => ('│', '─'),
                    HEAVY => ('┃', '━'),
                    _ => ('║', '═'),
                };
                (edges(v, size)[0].clone(), edges(h, size)[1].clone())
            };
            for cp in 0x2500..=0x257F_u32 {
                let arms = ARMS[(cp - 0x2500) as usize];
                if arms == 0 {
                    continue;
                }
                let ch = char::from_u32(cp).unwrap();
                let got = edges(ch, size);
                for (side, lit) in got.iter().enumerate() {
                    let weight = (arms >> (12 - 4 * side) & 0xF) as u8;
                    let want = match (weight, side % 2) {
                        (0, _) => vec![],
                        (_, 0) => reference(weight).0,
                        _ => reference(weight).1,
                    };
                    assert_eq!(*lit, want, "{ch} side {side} at {size:?}");
                }
            }
            // Rounded corners end exactly on the light lines.
            let (v, h) = reference(LIGHT);
            assert_eq!(edges('╭', size)[2], v);
            assert_eq!(edges('╭', size)[1], h);
            assert_eq!(edges('╯', size)[0], v);
            assert_eq!(edges('╯', size)[3], h);
        }
    }

    #[test]
    fn complementary_blocks_tile() {
        for (w, h, t) in SIZES {
            for (a, b) in [
                ('▀', '▄'),
                ('▌', '▐'),
                ('▚', '▞'),
                ('▖', '▜'),
                ('▗', '▛'),
                ('▘', '▟'),
            ] {
                let (a, b) = (draw(a, w, h, t).unwrap(), draw(b, w, h, t).unwrap());
                assert!(a.iter().zip(&b).all(|(&a, &b)| (a == 255) != (b == 255)));
            }
            assert!(draw('█', w, h, t).unwrap().iter().all(|&p| p == 255));
        }
    }

    #[test]
    fn sextants_match_their_names() {
        let lit = |ch, x, y| at(&draw(ch, 10, 18, 1).unwrap(), 10, x, y) == 255;
        // BLOCK SEXTANT-1, SEXTANT-12456 (first after the skipped 135), SEXTANT-23456.
        assert!(lit('\u{1FB00}', 1, 1) && !lit('\u{1FB00}', 8, 1));
        assert!(!lit('\u{1FB3B}', 1, 1) && lit('\u{1FB3B}', 8, 1) && lit('\u{1FB3B}', 1, 16));
    }
}
