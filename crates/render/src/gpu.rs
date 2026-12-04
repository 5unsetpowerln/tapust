//! The GPU, window surfaces, and the textures frames are drawn into.

use std::sync::{Arc, Mutex};

use wgpu::{CompositeAlphaMode, CurrentSurfaceTexture, PresentMode, TextureFormat, TextureUsages};

use crate::renderer::Pipelines;

/// The device frames are drawn with. Clones share it.
#[derive(Clone)]
pub struct Gpu {
    pub instance: wgpu::Instance,
    pub adapter: wgpu::Adapter,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// The renderers' pipelines for each target format, made once.
    pipelines: Arc<Mutex<Vec<FormatPipelines>>>,
}

type FormatPipelines = (TextureFormat, Arc<Pipelines>);

impl Gpu {
    /// Opens a GPU without a window, so that it can be done on another
    /// thread while the window is made: the first of `BACKENDS` with a GPU,
    /// else the first adapter that runs on the CPU (lavapipe, llvmpipe,
    /// WARP).
    ///
    /// `display` is the window system's connection (winit's
    /// `OwnedDisplayHandle`), which wgpu's OpenGL backend needs to present
    /// to Wayland surfaces; the others do not use it.
    pub fn new(display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>) -> Result<Gpu, String> {
        let mut display = display;
        let mut on_cpu_found = None;
        let mut found = None;
        for backends in BACKENDS {
            let display = if backends == wgpu::Backends::GL { display.take() } else { None };
            match request(backends, display) {
                Some(gpu) if !on_cpu(&gpu.1) => {
                    found = Some(gpu);
                    break;
                }
                cpu => on_cpu_found = on_cpu_found.or(cpu),
            }
        }
        let (instance, adapter) = found.or(on_cpu_found).ok_or("no GPU adapter")?;
        let descriptor = wgpu::DeviceDescriptor {
            label: Some("tapust"),
            // Windows as large as the adapter's textures.
            required_limits: adapter.limits(),
            memory_hints: wgpu::MemoryHints::MemoryUsage,
            ..Default::default()
        };
        let (device, queue) = pollster::block_on(adapter.request_device(&descriptor)).map_err(|e| e.to_string())?;
        Ok(Gpu { instance, adapter, device, queue, pipelines: Arc::default() })
    }

    pub(crate) fn pipelines(&self, format: TextureFormat) -> Arc<Pipelines> {
        let mut made = self.pipelines.lock().expect("the pipelines");
        if let Some((_, pipelines)) = made.iter().find(|(f, _)| *f == format) {
            return pipelines.clone();
        }
        let pipelines = Arc::new(Pipelines::new(&self.device, format));
        made.push((format, pipelines.clone()));
        pipelines
    }
}

/// The backends tried in turn: the platform's own first (Direct3D 12 on
/// Windows), then Vulkan, then OpenGL.
#[cfg(windows)]
const BACKENDS: [wgpu::Backends; 3] = [wgpu::Backends::DX12, wgpu::Backends::VULKAN, wgpu::Backends::GL];
#[cfg(not(windows))]
const BACKENDS: [wgpu::Backends; 2] = [wgpu::Backends::VULKAN, wgpu::Backends::GL];

/// The first adapter of `backends`, integrated GPUs before discrete ones.
fn request(
    backends: wgpu::Backends,
    display: Option<Box<dyn wgpu::wgt::WgpuHasDisplayHandle>>,
) -> Option<(wgpu::Instance, wgpu::Adapter)> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
        backends,
        flags: wgpu::InstanceFlags::from_build_config().with_env(),
        display,
        ..wgpu::InstanceDescriptor::new_without_display_handle()
    });
    let options =
        wgpu::RequestAdapterOptions { power_preference: wgpu::PowerPreference::LowPower, ..Default::default() };
    let adapter = pollster::block_on(instance.request_adapter(&options)).ok()?;
    Some((instance, adapter))
}

fn on_cpu(adapter: &wgpu::Adapter) -> bool {
    adapter.get_info().device_type == wgpu::DeviceType::Cpu
}

/// A window's surface, which gives the textures its frames are drawn into.
pub struct WindowSurface {
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    /// The last frame was suboptimal: configure again before the next.
    stale: bool,
}

impl WindowSurface {
    /// The surface of `window` (an `Arc<winit::window::Window>`), which gives
    /// frames once `resize` has given it a size.
    pub fn new(gpu: &Gpu, window: impl Into<wgpu::SurfaceTarget<'static>>) -> Result<WindowSurface, String> {
        let surface = gpu.instance.create_surface(window).map_err(|e| e.to_string())?;
        let caps = surface.get_capabilities(&gpu.adapter);
        // The frames' values are blended and shown as they are, without sRGB
        // encoding, like the OpenGL renderer's.
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| matches!(f, TextureFormat::Bgra8Unorm | TextureFormat::Rgba8Unorm))
            .ok_or_else(|| format!("no 8-bit RGBA format among the surface's {:?}", caps.formats))?;
        // Premultiplied frames let a translucent background show what is behind the window.
        let alpha_mode = if caps.alpha_modes.contains(&CompositeAlphaMode::PreMultiplied) {
            CompositeAlphaMode::PreMultiplied
        } else {
            caps.alpha_modes[0]
        };
        // FIFO can wait for a frame callback that a hidden Wayland window never gets.
        let present_mode =
            if caps.present_modes.contains(&PresentMode::Mailbox) { PresentMode::Mailbox } else { PresentMode::Fifo };
        let config = wgpu::SurfaceConfiguration {
            // Copies, where the surface allows them, give tests a window's pixels.
            usage: TextureUsages::RENDER_ATTACHMENT | (caps.usages & TextureUsages::COPY_SRC),
            format,
            color_space: Default::default(),
            width: 0,
            height: 0,
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: Vec::new(),
        };
        Ok(WindowSurface { surface, config, stale: false })
    }

    pub fn format(&self) -> TextureFormat {
        self.config.format
    }

    /// The configuration the surface's frames have: format, alpha mode,
    /// present mode, usages.
    pub fn config(&self) -> &wgpu::SurfaceConfiguration {
        &self.config
    }

    /// Sets the size of the next frames in pixels.
    pub fn resize(&mut self, gpu: &Gpu, width: u32, height: u32) {
        (self.config.width, self.config.height) = (width, height);
        if width > 0 && height > 0 {
            self.surface.configure(&gpu.device, &self.config);
        }
    }

    /// The texture to draw the next frame into, or None while the window
    /// has no size or takes no frames (hidden, timed out).
    pub fn frame(&mut self, gpu: &Gpu) -> Option<Target> {
        if self.config.width == 0 || self.config.height == 0 {
            return None;
        }
        if std::mem::take(&mut self.stale) {
            self.surface.configure(&gpu.device, &self.config);
        }
        for _ in 0..2 {
            match self.surface.get_current_texture() {
                CurrentSurfaceTexture::Success(frame) => return Some(Target::new(frame.texture.clone(), Some(frame))),
                CurrentSurfaceTexture::Suboptimal(frame) => {
                    self.stale = true;
                    return Some(Target::new(frame.texture.clone(), Some(frame)));
                }
                CurrentSurfaceTexture::Outdated | CurrentSurfaceTexture::Lost => {
                    self.surface.configure(&gpu.device, &self.config)
                }
                CurrentSurfaceTexture::Timeout
                | CurrentSurfaceTexture::Occluded
                | CurrentSurfaceTexture::Validation => {
                    return None;
                }
            }
        }
        None
    }
}

/// A texture a frame is drawn into: a window's next frame, or an offscreen
/// texture. It starts transparent black.
pub struct Target {
    pub(crate) texture: wgpu::Texture,
    pub(crate) view: wgpu::TextureView,
    /// Nothing has been drawn yet: the first pass clears it.
    pub(crate) fresh: bool,
    frame: Option<wgpu::SurfaceTexture>,
}

impl Target {
    pub(crate) fn new(texture: wgpu::Texture, frame: Option<wgpu::SurfaceTexture>) -> Target {
        let view = texture.create_view(&Default::default());
        Target { texture, view, fresh: true, frame }
    }

    /// An RGBA texture of `width` x `height` pixels, for tests and screenshots.
    pub fn offscreen(gpu: &Gpu, width: u32, height: u32) -> Target {
        let texture = gpu.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("offscreen"),
            size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: TextureFormat::Rgba8Unorm,
            usage: TextureUsages::RENDER_ATTACHMENT | TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        Target::new(texture, None)
    }

    pub fn format(&self) -> TextureFormat {
        self.texture.format()
    }

    pub fn size(&self) -> (u32, u32) {
        (self.texture.width(), self.texture.height())
    }

    /// Shows a window's frame; an offscreen target is dropped.
    pub fn present(self, gpu: &Gpu) {
        if let Some(frame) = self.frame {
            gpu.queue.present(frame);
        }
    }

    /// The pixels drawn so far, RGBA row by row. A window's frame has them
    /// only where its surface allows copies (`WindowSurface::config`).
    pub fn pixels(&self, gpu: &Gpu) -> Vec<u8> {
        assert!(self.texture.usage().contains(TextureUsages::COPY_SRC), "this surface's frames cannot be read");
        let (width, height) = self.size();
        let row = width * 4;
        let stride = row.next_multiple_of(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buffer = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("readback"),
            size: u64::from(stride * height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let layout = wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: None };
        let copy = wgpu::TexelCopyBufferInfo { buffer: &buffer, layout };
        encoder.copy_texture_to_buffer(self.texture.as_image_copy(), copy, self.texture.size());
        gpu.queue.submit([encoder.finish()]);
        buffer.map_async(wgpu::MapMode::Read, .., |_| {});
        gpu.device.poll(wgpu::PollType::wait_indefinitely()).expect("the readback");
        let mapped = buffer.get_mapped_range(..).expect("the mapped readback");
        let mut pixels = Vec::with_capacity((row * height) as usize);
        for line in mapped.chunks(stride as usize) {
            pixels.extend_from_slice(&line[..row as usize]);
        }
        if self.format() == TextureFormat::Bgra8Unorm {
            pixels.chunks_exact_mut(4).for_each(|px| px.swap(0, 2));
        }
        pixels
    }
}
