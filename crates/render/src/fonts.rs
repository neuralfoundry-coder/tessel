//! Font selection, fallback, shaping, and rasterization of single cells.
//!
//! The font for each cell is chosen here rather than by cosmic-text. Its own fallback only
//! accepts exact weight matches and otherwise walks every installed font, which picks odd
//! fonts for bold Korean and stalls on unknown characters.

use std::collections::HashMap;
use std::sync::Arc;

use cosmic_text::skrifa::{self, MetadataProvider as _};
use cosmic_text::{
    Attrs, AttrsList, CacheKey, CacheKeyFlags, Fallback as _, Family, Font, FontSystem, Hinting,
    LayoutLine, PlatformFallback, ShapeLine, Shaping, Style, SwashCache, SwashContent, Weight,
    Wrap, fontdb,
};
use unicode_script::UnicodeScript as _;

use crate::{FontConfig, FontFamily, procedural};

pub const BOLD: u8 = 1;
pub const ITALIC: u8 = 2;
pub const WIDE: u8 = 4;

/// Whole-pixel geometry shared by every cell.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub cell_w: i32,
    pub cell_h: i32,
    pub baseline: i32,
    /// Thickness of underlines and light box lines.
    pub stroke: i32,
    pub underline_y: i32,
    pub strike_y: i32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ImageKind {
    /// Font coverage.
    Text,
    /// Procedural coverage, which must not get text contrast enhancement.
    Shape,
    /// Premultiplied sRGB RGBA.
    Color,
}

/// One rasterized glyph, positioned relative to the cell's top left.
pub struct Image {
    pub kind: ImageKind,
    pub x: i32,
    pub y: i32,
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// Sorted inclusive code point ranges.
type Ranges = Vec<(u32, u32)>;

#[derive(Clone, Debug)]
struct Face {
    id: fontdb::ID,
    family: String,
    /// Weight to request; exactly the face's own weight unless it is variable.
    weight: Weight,
    synthetic_bold: bool,
}

pub struct Fonts {
    system: FontSystem,
    swash: SwashCache,
    family: String,
    px: f32,
    metrics: Metrics,
    /// How far to lower double-width text of each fallback face.
    wide_shift: HashMap<fontdb::ID, i32>,
    /// Code point ranges of every installed face, built on the first character that no
    /// preferred family covers.
    coverage: Option<Vec<(fontdb::ID, Ranges)>>,
}

impl Fonts {
    pub fn new(font: &FontConfig, scale: f32) -> anyhow::Result<Self> {
        let system = FontSystem::new();
        anyhow::ensure!(!system.db().is_empty(), "no fonts are installed");
        let metrics = Metrics {
            cell_w: 1,
            cell_h: 1,
            baseline: 1,
            stroke: 1,
            underline_y: 0,
            strike_y: 0,
        };
        let mut fonts = Self {
            system,
            swash: SwashCache::new(),
            family: String::new(),
            px: 1.0,
            metrics,
            wide_shift: HashMap::new(),
            coverage: None,
        };
        fonts.set(font, scale);
        Ok(fonts)
    }

    pub fn metrics(&self) -> Metrics {
        self.metrics
    }

    pub fn set(&mut self, font: &FontConfig, scale: f32) {
        let scale = if scale.is_finite() && scale > 0.0 {
            scale
        } else {
            1.0
        };
        let size = if font.size_pt.is_finite() {
            font.size_pt.clamp(4.0, 144.0)
        } else {
            11.0
        };
        let line_height = if font.line_height.is_finite() {
            font.line_height.clamp(0.5, 3.0)
        } else {
            1.0
        };
        self.wide_shift.clear();
        self.px = (size * scale * 96.0 / 72.0).min(400.0);
        self.family = [
            font.family.trim(),
            "Cascadia Mono",
            "Consolas",
            "Courier New",
        ]
        .into_iter()
        .find_map(|name| self.installed_name(name))
        .or_else(|| {
            let db = self.system.db();
            let face = db
                .faces()
                .find(|f| f.monospaced)
                .or_else(|| db.faces().next())?;
            Some(face.families.first()?.0.clone())
        })
        .unwrap_or_default();

        let px = self.px;
        let (mut advance, mut ascent, mut descent, mut leading) =
            (px * 0.55, px * 0.8, px * 0.2, 0.0);
        let (mut underline, mut strike, mut stroke) = (-px * 0.1, px * 0.3, px * 0.06);
        if let Some((_, font)) = self.primary(0) {
            let font = font.as_swash();
            let m = font.metrics(&[]).scale(px);
            (ascent, descent, leading) = (m.ascent, m.descent, m.leading.max(0.0));
            (underline, strike, stroke) = (m.underline_offset, m.strikeout_offset, m.stroke_size);
            advance = font
                .glyph_metrics(&[])
                .scale(px)
                .advance_width(font.charmap().map('0'));
        }
        let cell_w = (advance.round() as i32).max(1);
        let cell_h = (((ascent + descent + leading) * line_height).round() as i32).max(1);
        let baseline = ((cell_h as f32 - ascent - descent) / 2.0 + ascent).round() as i32;
        let stroke = (stroke.round() as i32).clamp(1, (cell_h / 4).max(1));
        self.metrics = Metrics {
            cell_w,
            cell_h,
            baseline,
            stroke,
            underline_y: (baseline - underline.round() as i32)
                .max(baseline + 1)
                .min(cell_h - stroke)
                .max(0),
            strike_y: (baseline - strike.round() as i32 - stroke / 2).clamp(0, cell_h - 1),
        };
    }

    pub fn families(&self) -> Vec<FontFamily> {
        let mut found = std::collections::BTreeMap::new();
        for face in self.system.db().faces() {
            // The first name is the English one. `@` marks the variants for vertical text.
            let Some((name, _)) = face.families.first().filter(|(n, _)| !n.starts_with('@')) else {
                continue;
            };
            // Not every fixed-width font says so.
            let lower = name.to_lowercase();
            let named = ["mono", "coding", "code", "consol"]
                .iter()
                .any(|word| lower.contains(word));
            *found.entry(name).or_insert(false) |= face.monospaced || named;
        }
        let family = |(name, monospaced): (&String, bool)| FontFamily {
            name: name.clone(),
            monospaced,
        };
        found.into_iter().map(family).collect()
    }

    pub fn file(&self, family: &str) -> Option<(Vec<u8>, u32)> {
        let db = self.system.db();
        let id = db.query(&fontdb::Query {
            families: &[Family::Name(family)],
            ..Default::default()
        })?;
        db.with_face_data(id, |data, index| (data.to_vec(), index))
    }

    /// The family's name as installed, ignoring case; `None` when it is missing.
    fn installed_name(&self, name: &str) -> Option<String> {
        let wanted = name.to_lowercase();
        self.system
            .db()
            .faces()
            .flat_map(|f| &f.families)
            .find(|(n, _)| n.to_lowercase() == wanted)
            .map(|(n, _)| n.clone())
    }

    fn primary(&mut self, style: u8) -> Option<(Face, Arc<Font>)> {
        let family = self.family.clone();
        self.face(&family, style)
    }

    /// The best face of `family` for a style.
    fn face(&mut self, family: &str, style: u8) -> Option<(Face, Arc<Font>)> {
        let wanted = if style & BOLD != 0 {
            Weight::BOLD
        } else {
            Weight::NORMAL
        };
        let id = self.system.db().query(&fontdb::Query {
            families: &[Family::Name(family)],
            weight: wanted,
            stretch: fontdb::Stretch::Normal,
            style: slant(style),
        })?;
        let own = self.system.db().face(id)?.weight;
        let font = self.system.get_font(id, own)?;
        let wght = u32::from_be_bytes(*b"wght");
        let variable = font.as_swash().variations().find_by_tag(wght).is_some();
        let (weight, font) = if variable {
            (wanted, self.system.get_font(id, wanted)?)
        } else {
            (own, font)
        };
        let synthetic_bold = !variable && style & BOLD != 0 && own.0 < Weight::SEMIBOLD.0;
        Some((
            Face {
                id,
                family: family.to_owned(),
                weight,
                synthetic_bold,
            },
            font,
        ))
    }

    /// Chooses a face that covers `text`, preferring full coverage over just its base.
    fn choose(&mut self, text: &str, style: u8) -> Option<(Face, bool)> {
        let ch = text.chars().next()?;
        let mut families = self.preferred(ch, text, style);
        families.dedup();
        for full in [true, false] {
            for family in &families {
                let Some((face, font)) = self.face(family, style) else {
                    continue;
                };
                let map = font.as_swash().charmap();
                let covered = if full {
                    text.chars().all(|c| is_joiner(c) || map.map(c) != 0)
                } else {
                    map.map(ch) != 0
                };
                if covered {
                    return Some((face, full));
                }
            }
            if text.chars().nth(1).is_none() {
                break;
            }
        }
        let family = self.any_family_with(ch)?;
        Some((self.face(&family, style)?.0, false))
    }

    fn preferred(&self, ch: char, text: &str, style: u8) -> Vec<String> {
        const EMOJI: &str = "Segoe UI Emoji";
        let cp = ch as u32;
        let emoji = text.contains('\u{FE0F}')
            || (style & WIDE != 0
                && !text.contains('\u{FE0E}')
                && (matches!(cp, 0x1F000..=0x1FAFF | 0x2300..=0x2BFF)));
        let mut list: Vec<&str> = Vec::new();
        if emoji {
            list.push(EMOJI);
        }
        list.push(&self.family);
        let locale = self.system.locale();
        let script = ch.script();
        match script {
            unicode_script::Script::Han => {
                let hans = [
                    "Malgun Gothic",
                    "Yu Gothic",
                    "Microsoft YaHei",
                    "Microsoft JhengHei",
                ];
                let first = match locale {
                    l if l.starts_with("ja") => 1,
                    l if l.starts_with("zh-TW") || l.starts_with("zh-HK") => 3,
                    l if l.starts_with("zh") => 2,
                    _ => 0,
                };
                list.push(hans[first]);
                list.extend(hans);
            }
            _ => list.extend(PlatformFallback.script_fallback(script, locale)),
        }
        list.extend([
            "Cascadia Mono",
            "Consolas",
            "Malgun Gothic",
            "Yu Gothic",
            "Symbols Nerd Font Mono",
            "Segoe UI Symbol",
            EMOJI,
            "Segoe UI Historic",
            "Segoe UI",
        ]);
        list.into_iter().map(str::to_owned).collect()
    }

    fn any_family_with(&mut self, ch: char) -> Option<String> {
        let db = self.system.db();
        let coverage = self.coverage.get_or_insert_with(|| {
            db.faces()
                .filter_map(|f| Some((f.id, db.with_face_data(f.id, code_point_ranges)??)))
                .collect()
        });
        let cp = ch as u32;
        let id = coverage.iter().find_map(|(id, ranges)| {
            let i = ranges.partition_point(|r| r.1 < cp);
            ranges.get(i).is_some_and(|r| r.0 <= cp).then_some(*id)
        })?;
        Some(db.face(id)?.families.first()?.0.clone())
    }

    /// Shapes and rasterizes one cell. `text` is a base character and its combining marks.
    pub fn rasterize(&mut self, text: &str, style: u8) -> Vec<Image> {
        let Metrics {
            cell_w,
            cell_h,
            baseline,
            stroke,
            ..
        } = self.metrics;
        let box_w = if style & WIDE != 0 {
            cell_w * 2
        } else {
            cell_w
        };
        let Some(ch) = text.chars().next() else {
            return Vec::new();
        };
        if let Some(data) = procedural::draw(ch, box_w as u32, cell_h as u32, stroke as u32) {
            let (w, h) = (box_w as u32, cell_h as u32);
            return vec![Image {
                kind: ImageKind::Shape,
                x: 0,
                y: 0,
                w,
                h,
                data,
            }];
        }
        let Some((face, full)) = self.choose(text, style) else {
            return vec![missing(box_w, cell_h, baseline, stroke)];
        };
        let base = &text[..ch.len_utf8()];
        let text = if full { text } else { base };

        let mut line = self.shape(text, &face, style, self.px);
        let advance = line.w;
        let is_primary = face.family == self.family;
        // A cell is rounded to whole pixels, so its own font may be a hair wider.
        let slack = if is_primary {
            cell_w as f32 * 0.1 + 0.5
        } else {
            0.5
        };
        if advance <= box_w as f32 + slack {
            let pen = ((box_w as f32 - advance) / 2.0).round();
            let mut images = self.images(&line, &face, pen);
            let lower = if style & WIDE != 0 && !is_primary {
                self.wide_shift(&face)
            } else {
                0
            };
            for image in &mut images {
                image.y = match image.kind {
                    ImageKind::Color => (cell_h - image.h as i32) / 2,
                    _ => image.y + lower,
                };
            }
            return images;
        }

        // Too wide for its cells: shrink until the ink fits, then centre the ink.
        let mut images = self.images(&line, &face, 0.0);
        let mut scale = 1.0;
        for _ in 0..3 {
            let (x0, x1) = ink(&images);
            if x1 - x0 <= box_w {
                break;
            }
            scale *= box_w as f32 / (x1 - x0) as f32 * 0.995;
            line = self.shape(text, &face, style, self.px * scale);
            images = self.images(&line, &face, 0.0);
        }
        let (x0, x1) = ink(&images);
        let dx = (box_w - (x1 - x0)).div_euclid(2) - x0;
        // Keep a shrunken glyph centred on the height of the capitals.
        let dy = (self.px * (1.0 - scale) * 0.35).round() as i32;
        for image in &mut images {
            image.x += dx;
            image.y = match image.kind {
                ImageKind::Color => (cell_h - image.h as i32) / 2,
                _ => image.y - dy,
            };
        }
        images
    }

    /// Hangul and ideographs are taller than Latin capitals, so on a shared baseline they
    /// can stick out of the top of a line sized for a Latin font. Lowering a whole face by
    /// up to a tenth of an em brings them inside and closer to the middle of the line.
    fn wide_shift(&mut self, face: &Face) -> i32 {
        if let Some(&shift) = self.wide_shift.get(&face.id) {
            return shift;
        }
        let map = |ch, font: &Arc<Font>| font.as_swash().charmap().map(ch) != 0;
        let sample = self
            .system
            .get_font(face.id, face.weight)
            .and_then(|font| ['한', '漢', 'あ'].into_iter().find(|&ch| map(ch, &font)));
        let mut shift = 0;
        if let Some(ch) = sample {
            let line = self.shape(ch.encode_utf8(&mut [0; 4]), face, 0, self.px);
            if let Some(ink) = self.images(&line, face, 0.0).first() {
                let centred = (self.metrics.cell_h - ink.h as i32) / 2;
                shift = (centred - ink.y).clamp(0, (self.px * 0.1).ceil() as i32);
            }
        }
        self.wide_shift.insert(face.id, shift);
        shift
    }

    fn shape(&mut self, text: &str, face: &Face, style: u8, px: f32) -> LayoutLine {
        let attrs = Attrs::new()
            .family(Family::Name(&face.family))
            .weight(face.weight)
            .style(slant(style));
        ShapeLine::new(
            &mut self.system,
            text,
            &AttrsList::new(&attrs),
            Shaping::Advanced,
            1,
        )
        .layout(px, None, Wrap::None, None, None, Hinting::Disabled)
        .into_iter()
        .next()
        .unwrap_or(LayoutLine {
            w: 0.0,
            max_ascent: 0.0,
            max_descent: 0.0,
            line_height_opt: None,
            glyphs: Vec::new(),
            decorations: Vec::new(),
        })
    }

    fn images(&mut self, line: &LayoutLine, face: &Face, pen: f32) -> Vec<Image> {
        let baseline = self.metrics.baseline;
        let mut images = Vec::new();
        for glyph in &line.glyphs {
            let size = glyph.font_size;
            let x = (pen + glyph.x + size * glyph.x_offset).round();
            let y = (glyph.y - size * glyph.y_offset).round();
            // cosmic-text may have matched another face of the family with this weight.
            let id = if glyph.glyph_id == 0 {
                face.id
            } else {
                glyph.font_id
            };
            let flags: CacheKeyFlags = glyph.cache_key_flags;
            let (key, x, y) =
                CacheKey::new(id, glyph.glyph_id, size, (x, y), glyph.font_weight, flags);
            let Some(image) = self.swash.get_image_uncached(&mut self.system, key) else {
                continue;
            };
            let p = image.placement;
            if p.width == 0 || p.height == 0 {
                continue;
            }
            let mut out = Image {
                kind: ImageKind::Text,
                x: x + p.left,
                y: baseline + y - p.top,
                w: p.width,
                h: p.height,
                data: image.data,
            };
            match image.content {
                SwashContent::Mask if face.synthetic_bold => embolden(&mut out, size),
                SwashContent::Mask => {}
                SwashContent::Color => {
                    out.kind = ImageKind::Color;
                    // swash's compositing tops out at 253 for opaque pixels.
                    for v in &mut out.data {
                        *v = (u32::from(*v) * 255 / 253).min(255) as u8;
                    }
                }
                SwashContent::SubpixelMask => continue,
            }
            images.push(out);
        }
        images
    }
}

fn slant(style: u8) -> Style {
    if style & ITALIC != 0 {
        Style::Italic
    } else {
        Style::Normal
    }
}

/// Zero-width controls that fonts need not map.
fn is_joiner(c: char) -> bool {
    matches!(c, '\u{200B}'..='\u{200F}' | '\u{FE00}'..='\u{FE0F}' | '\u{E0100}'..='\u{E01EF}')
}

fn code_point_ranges(data: &[u8], index: u32) -> Option<Ranges> {
    let font = skrifa::FontRef::from_index(data, index).ok()?;
    let mut points: Vec<u32> = font
        .charmap()
        .mappings()
        .filter(|(_, glyph)| glyph.to_u32() != 0)
        .map(|(cp, _)| cp)
        .collect();
    points.sort_unstable();
    let mut ranges: Ranges = Vec::new();
    for cp in points {
        match ranges.last_mut() {
            Some(last) if cp <= last.1 + 1 => last.1 = cp,
            _ => ranges.push((cp, cp)),
        }
    }
    Some(ranges)
}

fn ink(images: &[Image]) -> (i32, i32) {
    let x0 = images.iter().map(|i| i.x).min().unwrap_or(0);
    let x1 = images.iter().map(|i| i.x + i.w as i32).max().unwrap_or(0);
    (x0, x1)
}

/// Widens stems by smearing coverage to the right.
fn embolden(image: &mut Image, px: f32) {
    let extra = ((px / 24.0).round() as usize).max(1);
    let (w, new_w) = (image.w as usize, image.w as usize + extra);
    let mut data = vec![0; new_w * image.h as usize];
    for (src, dst) in image.data.chunks_exact(w).zip(data.chunks_exact_mut(new_w)) {
        for (x, &v) in src.iter().enumerate() {
            for d in &mut dst[x..=x + extra] {
                *d = v.max(*d);
            }
        }
    }
    image.data = data;
    image.w = new_w as u32;
}

/// A hollow box for characters that no installed font covers.
fn missing(box_w: i32, cell_h: i32, baseline: i32, t: i32) -> Image {
    let (w, h) = ((box_w - 2 * t).max(1), (baseline * 3 / 4).clamp(1, cell_h));
    let edge = |x: i32, y: i32| x < t || y < t || x >= w - t || y >= h - t;
    let data = (0..h)
        .flat_map(|y| (0..w).map(move |x| if edge(x, y) { 255 } else { 0 }))
        .collect();
    let (x, y) = ((box_w - w) / 2, (baseline - h).max(0));
    Image {
        kind: ImageKind::Shape,
        x,
        y,
        w: w as u32,
        h: h as u32,
        data,
    }
}
