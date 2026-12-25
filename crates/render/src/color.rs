//! Theme colors resolved to the sRGB bytes that the shader receives.

use term_core::Color;

use crate::Theme;

pub type Rgba = [u8; 4];

pub const fn opaque(c: [u8; 3]) -> Rgba {
    [c[0], c[1], c[2], 255]
}

pub fn mix(a: Rgba, b: Rgba, percent_b: u32) -> Rgba {
    let ch = |i: usize| {
        ((u32::from(a[i]) * (100 - percent_b) + u32::from(b[i]) * percent_b + 50) / 100) as u8
    };
    [ch(0), ch(1), ch(2), 255]
}

pub struct Palette {
    pub fg: Rgba,
    pub bg: Rgba,
    indexed: [Rgba; 256],
}

impl Palette {
    pub fn new(theme: &Theme) -> Self {
        let mut indexed = [[0, 0, 0, 255]; 256];
        for (slot, &c) in indexed.iter_mut().zip(&theme.ansi) {
            *slot = opaque(c);
        }
        let level = |v: usize| if v == 0 { 0 } else { (55 + 40 * v) as u8 };
        for i in 0..216 {
            indexed[16 + i] = [level(i / 36), level(i / 6 % 6), level(i % 6), 255];
        }
        for i in 0..24 {
            let v = (8 + 10 * i) as u8;
            indexed[232 + i] = [v, v, v, 255];
        }
        Self {
            fg: opaque(theme.fg),
            bg: opaque(theme.bg),
            indexed,
        }
    }

    pub fn resolve(&self, color: Color) -> Rgba {
        match color {
            Color::DefaultFg => self.fg,
            Color::DefaultBg => self.bg,
            Color::Indexed(i) => self.indexed[usize::from(i)],
            Color::Rgb(r, g, b) => [r, g, b, 255],
        }
    }

    /// `fg`, or the theme color that reads best when `fg` would be illegible on `bg`.
    pub fn readable(&self, fg: Rgba, bg: Rgba) -> Rgba {
        if contrast(fg, bg) >= 3.0 {
            return fg;
        }
        [self.fg, self.bg].into_iter().fold(fg, |best, c| {
            if contrast(c, bg) > contrast(best, bg) {
                c
            } else {
                best
            }
        })
    }
}

/// WCAG contrast ratio, 1 to 21.
pub fn contrast(a: Rgba, b: Rgba) -> f32 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

fn luminance(c: Rgba) -> f32 {
    let lin = |v: u8| {
        let v = f32::from(v) / 255.0;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * lin(c[0]) + 0.7152 * lin(c[1]) + 0.0722 * lin(c[2])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xterm_palette() {
        let p = Palette::new(&crate::tests::theme());
        assert_eq!(p.resolve(Color::Indexed(16)), [0, 0, 0, 255]);
        assert_eq!(p.resolve(Color::Indexed(196)), [255, 0, 0, 255]);
        assert_eq!(p.resolve(Color::Indexed(67)), [95, 135, 175, 255]);
        assert_eq!(p.resolve(Color::Indexed(231)), [255, 255, 255, 255]);
        assert_eq!(p.resolve(Color::Indexed(255)), [238, 238, 238, 255]);
    }
}
