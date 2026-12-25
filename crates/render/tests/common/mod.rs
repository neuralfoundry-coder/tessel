//! Offscreen GPU and frame-building helpers shared by the unit tests and the examples.
#![allow(dead_code)]

use std::pin::pin;
use std::task::{Context, Poll, Waker};

use term_core::{Cell, Color, Cursor, CursorShape, Frame, Size, ViewPoint, flags};

pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub name: String,
}

fn block_on<T>(future: impl Future<Output = T>) -> T {
    let mut future = pin!(future);
    let mut cx = Context::from_waker(Waker::noop());
    loop {
        if let Poll::Ready(v) = future.as_mut().poll(&mut cx) {
            return v;
        }
        std::thread::yield_now();
    }
}

impl Gpu {
    /// `None`, with a visible message, when the machine has no usable adapter.
    pub fn new(power: wgpu::PowerPreference) -> Option<Self> {
        let instance =
            wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle_from_env());
        let options = wgpu::RequestAdapterOptions {
            power_preference: power,
            ..Default::default()
        };
        let adapter = match block_on(instance.request_adapter(&options)) {
            Ok(adapter) => adapter,
            Err(e) => {
                eprintln!("SKIPPED: no GPU adapter: {e}");
                return None;
            }
        };
        let info = adapter.get_info();
        let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
        Some(Self {
            device,
            queue,
            name: format!("{} ({:?})", info.name, info.backend),
        })
    }

    /// Runs `draw` in a pass over a black texture and reads the pixels back as RGBA.
    pub fn capture(
        &self,
        (w, h): (u32, u32),
        format: wgpu::TextureFormat,
        draw: impl FnOnce(&mut wgpu::RenderPass<'_>),
    ) -> Pixels {
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: None,
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let stride = (w * 4).next_multiple_of(256);
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(stride * h),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            draw(&mut pass);
        }
        encoder.copy_texture_to_buffer(
            texture.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            size,
        );
        self.queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |r| r.unwrap());
        self.device
            .poll(wgpu::PollType::wait_indefinitely())
            .unwrap();
        let mapped = buffer.get_mapped_range(..).unwrap();
        let mut data = Vec::with_capacity((w * h * 4) as usize);
        for row in mapped.chunks_exact(stride as usize) {
            data.extend_from_slice(&row[..(w * 4) as usize]);
        }
        Pixels { w, h, data }
    }
}

#[derive(Clone, PartialEq)]
pub struct Pixels {
    pub w: u32,
    pub h: u32,
    pub data: Vec<u8>,
}

/// `(x0, y0, x1, y1)`.
pub type Bounds = (u32, u32, u32, u32);

impl Pixels {
    pub fn at(&self, x: u32, y: u32) -> [u8; 3] {
        let i = ((y * self.w + x) * 4) as usize;
        [self.data[i], self.data[i + 1], self.data[i + 2]]
    }

    /// Bounds of the pixels within `area` that differ from `bg`.
    pub fn ink(&self, area: Bounds, bg: [u8; 3]) -> Option<Bounds> {
        let mut found: Option<Bounds> = None;
        for (x, y) in points(area).filter(|&(x, y)| self.at(x, y) != bg) {
            let f = found.get_or_insert((x, y, x + 1, y + 1));
            *f = (f.0.min(x), f.1.min(y), f.2.max(x + 1), f.3.max(y + 1));
        }
        found
    }

    pub fn same_in(&self, other: &Self, area: Bounds) -> bool {
        points(area).all(|(x, y)| self.at(x, y) == other.at(x, y))
    }
}

pub fn points((x0, y0, x1, y1): Bounds) -> impl Iterator<Item = (u32, u32)> {
    (y0..y1).flat_map(move |y| (x0..x1).map(move |x| (x, y)))
}

pub fn cell(ch: char) -> Cell {
    Cell {
        ch,
        combining: None,
        fg: Color::DefaultFg,
        bg: Color::DefaultBg,
        flags: 0,
    }
}

/// Whether a terminal gives the character two cells; enough for the test strings.
fn is_wide(ch: char) -> bool {
    matches!(ch as u32,
        0x1100..=0x115F | 0x2E80..=0xA4CF | 0xAC00..=0xD7A3 | 0xF900..=0xFAFF
        | 0xFF00..=0xFF60 | 0x1F300..=0x1FAFF | 0x2705 | 0x274C | 0x26A1 | 0x2B50)
}

fn is_combining(ch: char) -> bool {
    matches!(ch as u32, 0x0300..=0x036F | 0x20D0..=0x20FF | 0xFE00..=0xFE0F | 0x200D)
}

pub fn blank(cols: u16, rows: u16) -> Frame {
    Frame {
        size: Size { cols, rows },
        cells: vec![cell(' '); usize::from(cols) * usize::from(rows)],
        cursor: None,
        marks: vec![None; usize::from(rows)],
        display_offset: 0,
        history_len: 0,
    }
}

/// Writes text and returns the column after it. `style` adjusts each written cell.
pub fn put(frame: &mut Frame, row: u16, col: u16, text: &str, style: impl Fn(&mut Cell)) -> u16 {
    let cols = usize::from(frame.size.cols);
    let start = usize::from(row) * cols;
    let cells = &mut frame.cells[start..start + cols];
    let mut col = usize::from(col);
    for ch in text.chars() {
        if is_combining(ch) {
            let trailing = cells[col - 1].flags & flags::WIDE_SPACER != 0;
            let c = &mut cells[col - 1 - usize::from(trailing)];
            let mut s = c.combining.take().map(String::from).unwrap_or_default();
            s.push(ch);
            c.combining = Some(s.into());
            continue;
        }
        let wide = is_wide(ch);
        if col + usize::from(wide) >= cols {
            break;
        }
        let mut c = cell(ch);
        style(&mut c);
        if wide {
            let mut spacer = c.clone();
            spacer.ch = ' ';
            spacer.flags |= flags::WIDE_SPACER;
            c.flags |= flags::WIDE;
            cells[col + 1] = spacer;
        }
        cells[col] = c;
        col += 1 + usize::from(wide);
    }
    col as u16
}

pub fn cursor(col: u16, row: u16, shape: CursorShape) -> Option<Cursor> {
    Some(Cursor {
        pos: ViewPoint { col, row },
        shape,
        blinking: false,
    })
}
