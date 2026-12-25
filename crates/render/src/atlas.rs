//! Texture-array atlases for glyph masks and color glyphs.
//!
//! Pages are added by doubling the array. When the working set outgrows the soft limit the
//! caller evicts everything and rebuilds the frame, so live UVs are never overwritten.

use wgpu::{Device, Queue};

pub const PAGE: u32 = 1024;

#[derive(Clone, Copy)]
struct Shelf {
    y: u32,
    h: u32,
    x: u32,
}

#[derive(Default)]
struct Page {
    shelves: Vec<Shelf>,
}

impl Page {
    fn alloc(&mut self, w: u32, h: u32) -> Option<(u32, u32)> {
        // Reject shelves that would waste more than half their height.
        let fit = self
            .shelves
            .iter_mut()
            .filter(|s| s.h >= h && s.h <= h * 2 && s.x + w <= PAGE)
            .min_by_key(|s| s.h);
        if let Some(s) = fit {
            let x = s.x;
            s.x += w;
            return Some((x, s.y));
        }
        let y = self.shelves.last().map_or(0, |s| s.y + s.h);
        let h = h.next_multiple_of(4);
        if w > PAGE || y + h > PAGE {
            return None;
        }
        self.shelves.push(Shelf { y, h, x: w });
        Some((0, y))
    }
}

pub struct Atlas {
    texture: wgpu::Texture,
    view: wgpu::TextureView,
    pages: Vec<Page>,
    format: wgpu::TextureFormat,
    bytes_per_pixel: u32,
}

impl Atlas {
    pub fn new(device: &Device, format: wgpu::TextureFormat, bytes_per_pixel: u32) -> Self {
        let (texture, view) = create(device, format, 1);
        Self {
            texture,
            view,
            pages: vec![Page::default()],
            format,
            bytes_per_pixel,
        }
    }

    pub fn view(&self) -> &wgpu::TextureView {
        &self.view
    }

    #[cfg(test)]
    pub fn page_count(&self) -> usize {
        self.pages.len()
    }

    pub fn clear(&mut self) {
        for page in &mut self.pages {
            page.shelves.clear();
        }
    }

    /// Stores an image and returns `(layer, x, y)`, or `None` when it does not fit within
    /// `max_pages`.
    pub fn insert(
        &mut self,
        device: &Device,
        queue: &Queue,
        max_pages: usize,
        (w, h): (u32, u32),
        data: &[u8],
    ) -> Option<(u32, u32, u32)> {
        let (layer, (x, y)) = loop {
            let found = self
                .pages
                .iter_mut()
                .enumerate()
                .find_map(|(i, p)| Some((i, p.alloc(w, h)?)));
            if let Some(found) = found {
                break found;
            }
            if self.pages.len() >= max_pages || w > PAGE || h > PAGE {
                return None;
            }
            self.grow(device, queue, (self.pages.len() * 2).min(max_pages));
        };
        queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.texture,
                mip_level: 0,
                origin: wgpu::Origin3d {
                    x,
                    y,
                    z: layer as u32,
                },
                aspect: wgpu::TextureAspect::All,
            },
            data,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * self.bytes_per_pixel),
                rows_per_image: None,
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        Some((layer as u32, x, y))
    }

    fn grow(&mut self, device: &Device, queue: &Queue, pages: usize) {
        let (texture, view) = create(device, self.format, pages as u32);
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_texture(
            self.texture.as_image_copy(),
            texture.as_image_copy(),
            self.texture.size(),
        );
        // Submitted now so that later uploads to the new texture land after the copy.
        queue.submit([encoder.finish()]);
        self.texture = texture;
        self.view = view;
        self.pages.resize_with(pages, Page::default);
    }
}

fn create(
    device: &Device,
    format: wgpu::TextureFormat,
    layers: u32,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("glyph atlas"),
        size: wgpu::Extent3d {
            width: PAGE,
            height: PAGE,
            depth_or_array_layers: layers,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::TEXTURE_BINDING
            | wgpu::TextureUsages::COPY_DST
            | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::D2Array),
        ..Default::default()
    });
    (texture, view)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn page_allocations_do_not_overlap() {
        let mut page = Page::default();
        let mut placed: Vec<(u32, u32, u32, u32)> = Vec::new();
        for i in 0.. {
            let (w, h) = (5 + i * 7 % 60, 3 + i * 13 % 50);
            let Some((x, y)) = page.alloc(w, h) else {
                break;
            };
            assert!(x + w <= PAGE && y + h <= PAGE);
            for &(px, py, pw, ph) in &placed {
                assert!(x >= px + pw || px >= x + w || y >= py + ph || py >= y + h);
            }
            placed.push((x, y, w, h));
        }
        let used: u32 = placed.iter().map(|p| p.2 * p.3).sum();
        assert!(used > PAGE * PAGE / 2, "poor packing: {used}");
    }
}
