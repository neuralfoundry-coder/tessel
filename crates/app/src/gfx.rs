//! Window surface, device, and the single render pass shared by panes and egui.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use anyhow::{Context as _, Result};
use render::{FontConfig, PaneView, Renderer};
use winit::window::Window;

pub struct Gfx {
    window: Arc<Window>,
    instance: wgpu::Instance,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    device: wgpu::Device,
    queue: wgpu::Queue,
    lost: Arc<AtomicBool>,
    needs_configure: bool,
    /// The window was asked to let its background shine through, and whether it can.
    pub transparent: Option<bool>,
    pub text: Renderer,
    egui: egui_wgpu::Renderer,
}

/// What the caller should do after [`Gfx::paint`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Painted {
    Done,
    /// Nothing was presented; draw again soon.
    Retry,
    /// The window is hidden; wait for the next event.
    Hidden,
    /// The GPU device is gone; rebuild `Gfx` and re-upload egui textures.
    DeviceLost,
}

impl Gfx {
    /// `transparent` needs a window made with `with_no_redirection_bitmap`.
    pub fn new(window: Arc<Window>, font: &FontConfig, transparent: bool) -> Result<Self> {
        pollster::block_on(Self::new_async(window, font, transparent))
    }

    async fn new_async(window: Arc<Window>, font: &FontConfig, transparent: bool) -> Result<Self> {
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12 | wgpu::Backends::VULKAN;
        if transparent {
            // Only a swapchain for a composition visual can have an alpha channel.
            desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
        }
        let instance = wgpu::Instance::new(desc);
        let surface = instance.create_surface(window.clone())?;
        let adapter = pick_adapter(&instance, &surface, &window).await?;
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor {
                label: Some("tessel"),
                required_limits: wgpu::Limits::default().using_resolution(adapter.limits()),
                memory_hints: wgpu::MemoryHints::MemoryUsage,
                ..Default::default()
            })
            .await?;

        let lost = Arc::new(AtomicBool::new(false));
        let flag = lost.clone();
        device.set_device_lost_callback(move |_, _| flag.store(true, Ordering::Release));

        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .context("the window surface is not supported by the GPU")?;
        // egui blends in gamma space and expects a non-sRGB target.
        let capabilities = surface.get_capabilities(&adapter);
        if let Some(format) = capabilities.formats.iter().find(|f| {
            matches!(
                f,
                wgpu::TextureFormat::Bgra8Unorm | wgpu::TextureFormat::Rgba8Unorm
            )
        }) {
            config.format = *format;
        }
        let premultiplied = wgpu::CompositeAlphaMode::PreMultiplied;
        let transparent = transparent.then(|| capabilities.alpha_modes.contains(&premultiplied));
        if transparent == Some(true) {
            config.alpha_mode = premultiplied;
        }
        config.present_mode = wgpu::PresentMode::AutoVsync;
        config.desired_maximum_frame_latency = 1;
        surface.configure(&device, &config);

        let scale = window.scale_factor() as f32;
        let text = Renderer::new(&device, &queue, config.format, font, scale)?;
        let egui = egui_wgpu::Renderer::new(&device, config.format, Default::default());
        Ok(Self {
            window,
            instance,
            surface,
            config,
            device,
            queue,
            lost,
            needs_configure: false,
            transparent,
            text,
            egui,
        })
    }

    pub fn max_texture_side(&self) -> usize {
        self.device.limits().max_texture_dimension_2d as usize
    }

    pub fn resize(&mut self, width: u32, height: u32) {
        // Minimized windows report a zero size, which cannot be configured.
        if width > 0 && height > 0 && (width, height) != (self.config.width, self.config.height) {
            self.config.width = width;
            self.config.height = height;
            self.needs_configure = true;
        }
    }

    pub fn paint(
        &mut self,
        (clear, opacity): ([u8; 3], f32),
        panes: &[PaneView<'_>],
        primitives: &[egui::ClippedPrimitive],
        textures: &mut egui::TexturesDelta,
        pixels_per_point: f32,
    ) -> Painted {
        if self.lost.load(Ordering::Acquire) {
            return Painted::DeviceLost;
        }
        let screen = egui_wgpu::ScreenDescriptor {
            size_in_pixels: [self.config.width, self.config.height],
            pixels_per_point,
        };

        // Upload textures even if no frame is presented: egui sends each delta once.
        for (id, deltas) in textures.set.drain() {
            for delta in deltas {
                self.egui
                    .update_texture(&self.device, &self.queue, id, &delta);
            }
        }
        let status = self.paint_frame((clear, opacity), panes, primitives, &screen);
        for id in textures.free.drain() {
            self.egui.free_texture(&id);
        }
        if status != Painted::Done {
            // Flush pending writes so staging memory does not pile up.
            self.queue.submit([]);
        }
        status
    }

    fn paint_frame(
        &mut self,
        (clear, opacity): ([u8; 3], f32),
        panes: &[PaneView<'_>],
        primitives: &[egui::ClippedPrimitive],
        screen: &egui_wgpu::ScreenDescriptor,
    ) -> Painted {
        if std::mem::take(&mut self.needs_configure) {
            self.surface.configure(&self.device, &self.config);
        }
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(frame) => frame,
            wgpu::CurrentSurfaceTexture::Suboptimal(frame) => {
                self.needs_configure = true;
                frame
            }
            wgpu::CurrentSurfaceTexture::Occluded => return Painted::Hidden,
            wgpu::CurrentSurfaceTexture::Lost => {
                return match self.instance.create_surface(self.window.clone()) {
                    Ok(surface) => {
                        self.surface = surface;
                        self.needs_configure = true;
                        Painted::Retry
                    }
                    Err(_) => Painted::DeviceLost,
                };
            }
            _ => {
                self.needs_configure = true;
                return Painted::Retry;
            }
        };

        self.text.prepare(
            &self.device,
            &self.queue,
            (self.config.width, self.config.height),
            panes,
        );
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut commands =
            self.egui
                .update_buffers(&self.device, &self.queue, &mut encoder, primitives, screen);
        let view = frame.texture.create_view(&Default::default());
        let opacity = f64::from(opacity);
        let channel = |v: u8| f64::from(v) / 255.0 * opacity;
        {
            let mut pass = encoder
                .begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("tessel"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: channel(clear[0]),
                                g: channel(clear[1]),
                                b: channel(clear[2]),
                                a: opacity,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                        depth_slice: None,
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                    multiview_mask: None,
                })
                .forget_lifetime();
            self.text.render(&mut pass);
            self.egui.render(&mut pass, primitives, screen);
        }
        commands.push(encoder.finish());
        self.queue.submit(commands);
        self.window.pre_present_notify();
        self.queue.present(frame);
        Painted::Done
    }
}

/// Prefers the GPU that drives the window's monitor. Drawing on another one makes
/// Windows copy every frame between GPUs, which stalled for up to 400 ms after idling.
async fn pick_adapter(
    instance: &wgpu::Instance,
    surface: &wgpu::Surface<'static>,
    window: &Window,
) -> Result<wgpu::Adapter> {
    // Draws without a graphics card, for tests and for broken drivers.
    let software = std::env::var_os("TESSEL_SOFTWARE_RENDER").is_some();
    let display = window
        .current_monitor()
        .and_then(|monitor| monitor.name())
        .and_then(|name| crate::platform::display_adapter(&name));
    if let Some(display) = display.filter(|_| !software) {
        let mut adapters = instance.enumerate_adapters(wgpu::Backends::all()).await;
        adapters.retain(|a| a.get_info().name == display && a.is_surface_supported(surface));
        // The same GPU is listed once per graphics API.
        adapters.sort_by_key(|a| a.get_info().backend != wgpu::Backend::Dx12);
        if let Some(adapter) = adapters.into_iter().next() {
            return Ok(adapter);
        }
    }
    let request = |force_fallback_adapter| {
        instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::LowPower,
            force_fallback_adapter,
            compatible_surface: Some(surface),
            apply_limit_buckets: false,
        })
    };
    if !software && let Ok(adapter) = request(false).await {
        return Ok(adapter);
    }
    // Windows includes a renderer that needs only the processor.
    request(true).await.context("no usable graphics adapter")
}
