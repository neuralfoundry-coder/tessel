//! Draws terminal frames as instanced quads inside a caller-owned wgpu render pass.

mod atlas;
mod color;
mod fonts;
mod glyphs;
mod pane;
mod procedural;

#[cfg(test)]
mod tests;

use color::{Rgba, opaque};
use glyphs::{Glyphs, Gpu, Overflow};
use term_core::Frame;

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub fg: [u8; 3],
    pub bg: [u8; 3],
    pub cursor: [u8; 3],
    pub selection: [u8; 3],
    pub search: [u8; 3],
    pub search_active: [u8; 3],
    pub ansi: [[u8; 3]; 16],
}

#[derive(Clone, Debug, PartialEq)]
pub struct FontConfig {
    /// Falls back to an installed monospace family when missing.
    pub family: String,
    pub size_pt: f32,
    /// Multiple of the font's natural line height.
    pub line_height: f32,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FontFamily {
    pub name: String,
    pub monospaced: bool,
}

/// Physical pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

pub struct PaneView<'a> {
    pub rect: Rect,
    pub frame: &'a Frame,
    pub theme: &'a Theme,
    pub focused: bool,
    /// Blink phase. Unfocused panes always show a hollow cursor.
    pub cursor_on: bool,
    /// Leaves out the theme's background, so that what is behind the pane shows.
    pub transparent: bool,
    /// IME composition text, drawn at the cursor.
    pub preedit: Option<&'a str>,
}

/// What an [`Instance`] samples; matches the constants in `shader.wgsl`.
mod kind {
    pub const SOLID: u16 = 0;
    pub const TEXT: u16 = 1;
    pub const SHAPE: u16 = 2;
    pub const COLOR: u16 = 3;
}

#[repr(C)]
#[derive(Clone, Copy, Debug, bytemuck::Pod, bytemuck::Zeroable)]
struct Instance {
    pos: [i16; 2],
    size: [u16; 2],
    uv: [u16; 2],
    kind_layer: [u16; 2],
    fg: Rgba,
    /// What a glyph is drawn over, used to correct its coverage. Alpha is the opacity of
    /// color glyphs.
    bg: Rgba,
}

impl Instance {
    fn solid(x: i32, y: i32, w: i32, h: i32, color: Rgba) -> Self {
        Self {
            pos: [x as i16, y as i16],
            size: [w.max(0) as u16, h.max(0) as u16],
            uv: [0; 2],
            kind_layer: [kind::SOLID, 0],
            fg: color,
            bg: color,
        }
    }
}

struct Draw {
    scissor: [u32; 4],
    instances: std::ops::Range<u32>,
}

pub struct Renderer {
    glyphs: Glyphs,
    font: FontConfig,
    scale: f32,
    srgb: bool,
    pipeline: wgpu::RenderPipeline,
    layout: wgpu::BindGroupLayout,
    globals: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    bound_views: [wgpu::TextureView; 2],
    buffer: wgpu::Buffer,
    /// All panes, each as backgrounds followed by everything drawn over them.
    instances: Vec<Instance>,
    /// The part of the current pane that goes over the backgrounds.
    over: Vec<Instance>,
    draws: Vec<Draw>,
    viewport: (u32, u32),
}

impl Renderer {
    /// The pass given to [`Renderer::render`] must have one single-sampled color attachment
    /// of `format` and no depth attachment. Loads the system fonts, which can take a while.
    pub fn new(
        device: &wgpu::Device,
        _queue: &wgpu::Queue,
        format: wgpu::TextureFormat,
        font: &FontConfig,
        scale: f32,
    ) -> anyhow::Result<Self> {
        let glyphs = Glyphs::new(device, font, scale)?;
        let layout = bind_group_layout(device);
        let globals = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("terminal globals"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bound_views = glyphs.views().map(Clone::clone);
        Ok(Self {
            font: font.clone(),
            scale,
            srgb: format.is_srgb(),
            pipeline: pipeline(device, &layout, format),
            bind_group: bind(device, &layout, &globals, &bound_views),
            layout,
            globals,
            bound_views,
            buffer: instance_buffer(device, 16 * 1024),
            glyphs,
            instances: Vec::new(),
            over: Vec::new(),
            draws: Vec::new(),
            viewport: (0, 0),
        })
    }

    /// Takes effect at the next [`Renderer::prepare`].
    pub fn set_font(&mut self, font: &FontConfig, scale: f32) {
        if self.font == *font && self.scale == scale {
            return;
        }
        self.font = font.clone();
        self.scale = scale;
        self.glyphs.fonts.set(font, scale);
        self.glyphs.clear();
    }

    /// The installed font families by name.
    pub fn families(&self) -> Vec<FontFamily> {
        self.glyphs.fonts.families()
    }

    /// The font file of a family's regular face, and the face's index in it.
    pub fn font_file(&self, family: &str) -> Option<(Vec<u8>, u32)> {
        self.glyphs.fonts.file(family)
    }

    /// Whole physical pixels.
    pub fn cell_size(&self) -> (f32, f32) {
        let m = self.glyphs.fonts.metrics();
        (m.cell_w as f32, m.cell_h as f32)
    }

    /// Builds and uploads everything [`Renderer::render`] draws. Call it once per
    /// submission: a later call replaces the glyphs an unsubmitted pass refers to.
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        viewport: (u32, u32),
        panes: &[PaneView],
    ) {
        let gpu = Gpu { device, queue };
        self.viewport = viewport;
        self.glyphs.begin_frame();
        if self.build(&gpu, panes).is_err() {
            // The working set outgrew the atlas. Nothing has been drawn with it yet, so
            // start over with only what this frame needs.
            self.glyphs.begin_last_resort();
            let _ = self.build(&gpu, panes);
        }

        let views = self.glyphs.views();
        if views != [&self.bound_views[0], &self.bound_views[1]] {
            self.bound_views = views.map(Clone::clone);
            self.bind_group = bind(device, &self.layout, &self.globals, &self.bound_views);
        }
        let srgb = if self.srgb { 1.0 } else { 0.0 };
        let globals = [viewport.0 as f32, viewport.1 as f32, srgb, 0.0_f32];
        queue.write_buffer(&self.globals, 0, bytemuck::bytes_of(&globals));
        let bytes: &[u8] = bytemuck::cast_slice(&self.instances);
        if bytes.len() as u64 > self.buffer.size() {
            self.buffer = instance_buffer(device, self.instances.len().next_power_of_two());
        }
        if !bytes.is_empty() {
            queue.write_buffer(&self.buffer, 0, bytes);
        }
    }

    /// Draws the prepared panes. Sets the viewport, and leaves both it and the scissor rect
    /// covering the full target; the pipeline and its bindings stay changed.
    pub fn render(&self, pass: &mut wgpu::RenderPass<'_>) {
        let (w, h) = self.viewport;
        if self.draws.is_empty() || w == 0 || h == 0 {
            return;
        }
        pass.set_viewport(0.0, 0.0, w as f32, h as f32, 0.0, 1.0);
        pass.set_pipeline(&self.pipeline);
        pass.set_bind_group(0, &self.bind_group, &[]);
        pass.set_vertex_buffer(0, self.buffer.slice(..));
        for draw in &self.draws {
            let [x, y, w, h] = draw.scissor;
            pass.set_scissor_rect(x, y, w, h);
            pass.draw(0..4, draw.instances.clone());
        }
        pass.set_scissor_rect(0, 0, w, h);
    }

    fn build(&mut self, gpu: &Gpu, panes: &[PaneView]) -> Result<(), Overflow> {
        self.instances.clear();
        self.draws.clear();
        for pane in panes {
            let clamp = |v: f32, max: u32| (v.round().max(0.0) as u32).min(max);
            let Rect { x, y, w, h } = pane.rect;
            let (x0, x1) = (clamp(x, self.viewport.0), clamp(x + w, self.viewport.0));
            let (y0, y1) = (clamp(y, self.viewport.1), clamp(y + h, self.viewport.1));
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            let scissor = [x0, y0, x1 - x0, y1 - y0];
            let start = self.instances.len() as u32;
            let [fx, fy, fw, fh] = scissor.map(|v| v as i32);
            if !pane.transparent {
                self.instances
                    .push(Instance::solid(fx, fy, fw, fh, opaque(pane.theme.bg)));
            }
            self.over.clear();
            pane::build(
                gpu,
                &mut self.glyphs,
                pane,
                (x.round() as i32, y.round() as i32),
                y0 as i32..y1 as i32,
                &mut self.instances,
                &mut self.over,
            )?;
            self.instances.extend_from_slice(&self.over);
            self.draws.push(Draw {
                scissor,
                instances: start..self.instances.len() as u32,
            });
        }
        Ok(())
    }
}

fn instance_buffer(device: &wgpu::Device, instances: usize) -> wgpu::Buffer {
    device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("terminal instances"),
        size: (instances * size_of::<Instance>()) as u64,
        usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    })
}

fn bind_group_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let texture = |binding| wgpu::BindGroupLayoutEntry {
        binding,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: false },
            view_dimension: wgpu::TextureViewDimension::D2Array,
            multisampled: false,
        },
        count: None,
    };
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("terminal"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            texture(1),
            texture(2),
        ],
    })
}

fn bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    globals: &wgpu::Buffer,
    [masks, colors]: &[wgpu::TextureView; 2],
) -> wgpu::BindGroup {
    let entry = |binding, resource| wgpu::BindGroupEntry { binding, resource };
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("terminal"),
        layout,
        entries: &[
            entry(0, globals.as_entire_binding()),
            entry(1, wgpu::BindingResource::TextureView(masks)),
            entry(2, wgpu::BindingResource::TextureView(colors)),
        ],
    })
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    format: wgpu::TextureFormat,
) -> wgpu::RenderPipeline {
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("terminal"),
        source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("terminal"),
        bind_group_layouts: &[Some(layout)],
        immediate_size: 0,
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("terminal"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(wgpu::VertexBufferLayout {
                array_stride: size_of::<Instance>() as u64,
                step_mode: wgpu::VertexStepMode::Instance,
                attributes: &wgpu::vertex_attr_array![
                    0 => Sint16x2, 1 => Uint16x2, 2 => Uint16x2, 3 => Uint16x2,
                    4 => Unorm8x4, 5 => Unorm8x4],
            })],
        },
        primitive: wgpu::PrimitiveState {
            topology: wgpu::PrimitiveTopology::TriangleStrip,
            ..Default::default()
        },
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: Some("fs_main"),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    })
}
