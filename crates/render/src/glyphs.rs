//! Cache of shaped and rasterized cells, backed by the atlases.

use std::collections::HashMap;
use std::hash::{BuildHasherDefault, Hasher};

use term_core::Cell;

use crate::atlas::{self, Atlas};
use crate::color::Rgba;
use crate::fonts::{Fonts, Image, ImageKind};
use crate::{FontConfig, Instance, kind};

pub struct Gpu<'a> {
    pub device: &'a wgpu::Device,
    pub queue: &'a wgpu::Queue,
}

/// The atlas is at its page limit; the frame has to be rebuilt after an eviction.
#[derive(Debug)]
pub struct Overflow;

/// A glyph image in the atlas, positioned relative to its cell.
#[derive(Clone, Copy)]
struct Sprite {
    offset: [i16; 2],
    size: [u16; 2],
    uv: [u16; 2],
    kind_layer: [u16; 2],
}

/// Start and length in [`Glyphs::sprites`].
#[derive(Clone, Copy)]
pub struct Sprites(u32, u32);

/// FxHash: the keys are code points, so speed matters more than flood resistance.
#[derive(Default)]
struct FastHasher(u64);

impl Hasher for FastHasher {
    fn finish(&self) -> u64 {
        self.0
    }
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.write_u32(u32::from(b));
        }
    }
    fn write_u32(&mut self, v: u32) {
        self.0 = (self.0.rotate_left(5) ^ u64::from(v)).wrapping_mul(0x517c_c1b7_2722_0a95);
    }
}

const STYLES: usize = 8;
const ASCII: usize = 128;

pub struct Glyphs {
    pub fonts: Fonts,
    masks: Atlas,
    colors: Atlas,
    sprites: Vec<Sprite>,
    ascii: Box<[Option<Sprites>; ASCII * STYLES]>,
    chars: HashMap<u32, Sprites, BuildHasherDefault<FastHasher>>,
    clusters: HashMap<String, [Option<Sprites>; STYLES]>,
    scratch: String,
    /// Pages per atlas (1 MiB each for masks, 4 MiB for color) before eviction.
    pub soft_pages: usize,
    /// Bound for a single frame that needs more than the soft limit.
    pub hard_pages: usize,
    /// Second attempt at a frame: use the hard limit and drop what still does not fit.
    last_resort: bool,
    /// Cells rasterized so far, for tests.
    pub rasterized: u64,
}

impl Glyphs {
    pub fn new(device: &wgpu::Device, font: &FontConfig, scale: f32) -> anyhow::Result<Self> {
        let layers = device.limits().max_texture_array_layers as usize;
        Ok(Self {
            fonts: Fonts::new(font, scale)?,
            masks: Atlas::new(device, wgpu::TextureFormat::R8Unorm, 1),
            colors: Atlas::new(device, wgpu::TextureFormat::Rgba8Unorm, 4),
            sprites: Vec::new(),
            ascii: Box::new([None; ASCII * STYLES]),
            chars: HashMap::default(),
            clusters: HashMap::new(),
            scratch: String::new(),
            soft_pages: 8.min(layers),
            hard_pages: 64.min(layers),
            last_resort: false,
            rasterized: 0,
        })
    }

    /// Mask and color atlas views; they change when an atlas grows.
    pub fn views(&self) -> [&wgpu::TextureView; 2] {
        [self.masks.view(), self.colors.view()]
    }

    #[cfg(test)]
    pub fn mask_pages(&self) -> usize {
        self.masks.page_count()
    }

    pub fn clear(&mut self) {
        self.masks.clear();
        self.colors.clear();
        self.sprites.clear();
        self.ascii.fill(None);
        self.chars.clear();
        self.clusters.clear();
    }

    pub fn begin_frame(&mut self) {
        self.last_resort = false;
        // Blank or tiny glyphs could otherwise grow the maps without ever filling pages.
        if self.sprites.len() > 1 << 17 || self.clusters.len() > 1 << 15 {
            self.clear();
        }
    }

    pub fn begin_last_resort(&mut self) {
        self.clear();
        self.last_resort = true;
    }

    fn char(&mut self, gpu: &Gpu, ch: char, style: u8) -> Result<Sprites, Overflow> {
        let cp = ch as u32;
        let key = cp << 3 | u32::from(style);
        let is_ascii = (cp as usize) < ASCII;
        let cached = if is_ascii {
            self.ascii[key as usize]
        } else {
            self.chars.get(&key).copied()
        };
        if let Some(sprites) = cached {
            return Ok(sprites);
        }
        let (sprites, complete) = self.load(gpu, ch.encode_utf8(&mut [0; 4]), style)?;
        if complete {
            if is_ascii {
                self.ascii[key as usize] = Some(sprites);
            } else {
                self.chars.insert(key, sprites);
            }
        }
        Ok(sprites)
    }

    pub fn cluster(&mut self, gpu: &Gpu, text: &str, style: u8) -> Result<Sprites, Overflow> {
        if let Some(Some(sprites)) = self.clusters.get(text).map(|c| c[usize::from(style)]) {
            return Ok(sprites);
        }
        let (sprites, complete) = self.load(gpu, text, style)?;
        if complete {
            self.clusters.entry(text.to_owned()).or_default()[usize::from(style)] = Some(sprites);
        }
        Ok(sprites)
    }

    pub fn cell(&mut self, gpu: &Gpu, cell: &Cell, style: u8) -> Result<Sprites, Overflow> {
        let Some(combining) = &cell.combining else {
            return self.char(gpu, cell.ch, style);
        };
        let mut text = std::mem::take(&mut self.scratch);
        text.clear();
        text.push(if is_blank(cell.ch) { ' ' } else { cell.ch });
        // Bounded so that a pathological stack of marks cannot stall a frame.
        text.extend(combining.chars().filter(|c| !is_blank(*c)).take(16));
        let sprites = self.cluster(gpu, &text, style);
        self.scratch = text;
        sprites
    }

    /// Rasterizes a cell into the atlas. The flag is false when part of it did not fit.
    #[cold]
    fn load(&mut self, gpu: &Gpu, text: &str, style: u8) -> Result<(Sprites, bool), Overflow> {
        self.rasterized += 1;
        let start = self.sprites.len() as u32;
        let mut complete = true;
        let pages = if self.last_resort {
            self.hard_pages
        } else {
            self.soft_pages
        };
        for Image {
            kind,
            x,
            y,
            w,
            h,
            data,
        } in self.fonts.rasterize(text, style)
        {
            let (atlas, kind) = match kind {
                ImageKind::Text => (&mut self.masks, kind::TEXT),
                ImageKind::Shape => (&mut self.masks, kind::SHAPE),
                ImageKind::Color => (&mut self.colors, kind::COLOR),
            };
            match atlas.insert(gpu.device, gpu.queue, pages, (w, h), &data) {
                Some((layer, u, v)) => self.sprites.push(Sprite {
                    offset: [x as i16, y as i16],
                    size: [w as u16, h as u16],
                    uv: [u as u16, v as u16],
                    kind_layer: [kind, layer as u16],
                }),
                // Larger than a page: no eviction can help.
                None if w > atlas::PAGE || h > atlas::PAGE => {}
                None if self.last_resort => complete = false,
                None => return Err(Overflow),
            }
        }
        Ok((Sprites(start, self.sprites.len() as u32 - start), complete))
    }

    pub fn push(
        &self,
        out: &mut Vec<Instance>,
        Sprites(start, len): Sprites,
        (x, y): (i32, i32),
        fg: Rgba,
        bg: Rgba,
    ) {
        for s in &self.sprites[start as usize..(start + len) as usize] {
            out.push(Instance {
                pos: [
                    (x + i32::from(s.offset[0])) as i16,
                    (y + i32::from(s.offset[1])) as i16,
                ],
                size: s.size,
                uv: s.uv,
                kind_layer: s.kind_layer,
                fg,
                bg,
            });
        }
    }
}

/// Characters without ink, including the line separators that the shaper rejects.
pub fn is_blank(ch: char) -> bool {
    matches!(ch, '\0'..=' ' | '\u{7F}'..='\u{A0}' | '\u{2028}' | '\u{2029}' | '\u{3000}')
}
