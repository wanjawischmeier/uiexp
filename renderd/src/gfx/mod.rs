//! wgpu setup and the one pipeline that draws everything.
//!
//! The content of the windows is in pages (see `pages`) and only uploaded where it changes. The overlay
//! has a small buffer of its own, rewritten every frame.

use log::{debug, error, info, warn};
mod instance;
mod pages;
mod rect;
mod timer;

pub use instance::{rgba8, Entry, Instance, MAX_SLOTS};
pub use pages::{Draw, Range, Ranges};
pub use rect::{drawn_area, Rect, MAX_RECTS, NO_CLIP};
use crate::text::{Bitmap, PAGE_SIZE, POOL_PAGES};
use pages::Pages;
use timer::GpuTimer;
use std::{sync::Arc, time::Duration, time::Instant};
use winit::window::Window;

const OVERLAY: usize = 3; // rects
pub const INSTANCE_BYTES: u64 = std::mem::size_of::<Instance>() as u64;
const ENTRY_BYTES: u64 = std::mem::size_of::<Entry>() as u64;

const SHADER: &str = include_str!("quad.wgsl");

/// Instances to be copied to this place in a page.
pub struct Write {
    pub page: u32,
    pub start: u32,
    pub instances: std::ops::Range<usize>, // of `Uploads::instances`
}

/// What composing a window changed. Scratch, shared by all windows.
#[derive(Default)]
pub struct Uploads {
    pub instances: Vec<Instance>,
    pub writes: Vec<Write>,
    pub boxes: Vec<Entry>, // the second part of the window's position table
}

/// The position table of a window, in a page.
#[derive(Clone, Copy)]
pub struct Table<'a> {
    pub page: u32,
    pub start: u32,
    pub slots: &'a [Entry], // the first part of it, which the window keeps
    pub boxes_at: u32,      // the index where the second part starts
}

/// What a frame cost. GPU time comes later, from `Gfx::gpu_times`.
pub struct FrameCost {
    pub acquire_us: u64,
    pub work_us: u64, // encoding and submitting
    pub present_us: u64,
    pub uploaded: u64, // bytes, since the previous frame
    pub draws: u32,
    pub instances: u32,
    pub area: f32, // of all instances, clipped, as a multiple of the surface
}

/// An acquired surface image, to be drawn into and presented.
pub struct Frame {
    surface: wgpu::SurfaceTexture,
    acquire_us: u64,
}

pub struct Gfx {
    pub window: Arc<Window>,
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bind_group: wgpu::BindGroup, // what is the same for all windows
    uniform: wgpu::Buffer,
    pages: Pages,
    pub ranges: Ranges, // what is free in them
    overlay: wgpu::Buffer, // its position table, of one entry, and its instances
    overlay_table: wgpu::BindGroup,
    atlas_tex: wgpu::Texture,
    uploaded: u64, // bytes since the last `draw`
    timer: Option<GpuTimer>,
}

impl Gfx {
    pub fn new(window: Arc<Window>) -> Gfx {
        let t0 = Instant::now();
        let instance = wgpu::Instance::new(&wgpu::InstanceDescriptor {
            backends: wgpu::Backends::VULKAN, // explicit: no silent GL/llvmpipe fallback
            ..Default::default()
        });
        let surface = instance.create_surface(window.clone()).expect("create_surface failed");

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            compatible_surface: Some(&surface),
            force_fallback_adapter: false,
        }))
        .expect("no suitable GPU adapter");

        let info = adapter.get_info();
        info!(
            "gfx: adapter '{}' type={:?} backend={:?} driver='{}' driver_info='{}' vendor={:#x} device={:#x}",
            info.name, info.device_type, info.backend, info.driver, info.driver_info, info.vendor, info.device
        );
        if info.device_type == wgpu::DeviceType::Cpu {
            warn!("gfx: adapter is a CPU/software renderer (llvmpipe?) - this is NOT the iGPU");
        }

        let descriptor = wgpu::DeviceDescriptor {
            required_features: adapter.features() & wgpu::Features::TIMESTAMP_QUERY,
            ..Default::default()
        };
        let (device, queue) =
            pollster::block_on(adapter.request_device(&descriptor, None)).expect("request_device failed");
        device.on_uncaptured_error(Box::new(|e| error!("gfx: wgpu uncaptured error: {e}")));

        let caps = surface.get_capabilities(&adapter);
        info!(
            "gfx: surface formats={:?} present_modes={:?} alpha_modes={:?}",
            caps.formats, caps.present_modes, caps.alpha_modes
        );

        let size = window.inner_size();
        let mut config = surface
            .get_default_config(&adapter, size.width.max(1), size.height.max(1))
            .expect("surface not supported by adapter");

        // A non-sRGB target so colours land on screen exactly as authored.
        if let Some(f) = caps.formats.iter().copied().find(|f| !f.is_srgb()) {
            config.format = f;
        }

        let wanted = std::env::var("RENDERD_PRESENT").ok();
        let mode = match wanted.as_deref() {
            Some("mailbox") => wgpu::PresentMode::Mailbox,
            Some("immediate") => wgpu::PresentMode::Immediate,
            Some("fifo") | None => wgpu::PresentMode::Fifo,
            Some(other) => {
                warn!("gfx: unknown RENDERD_PRESENT={other}, using fifo");
                wgpu::PresentMode::Fifo
            }
        };
        config.present_mode = if caps.present_modes.contains(&mode) {
            mode
        } else {
            warn!("gfx: present mode {mode:?} unsupported, falling back to Fifo");
            wgpu::PresentMode::Fifo
        };
        config.desired_maximum_frame_latency = 1;
        surface.configure(&device, &config);
        info!(
            "gfx: surface configured {}x{} format={:?} present_mode={:?} max_frame_latency={}",
            config.width, config.height, config.format, config.present_mode, config.desired_maximum_frame_latency
        );

        // ---- pipeline ----
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("quads"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let buffer = |label: &str, size: u64, usage: wgpu::BufferUsages| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: usage | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let uniform = buffer("globals", 16, wgpu::BufferUsages::UNIFORM);
        let overlay = buffer(
            "overlay",
            ENTRY_BYTES + OVERLAY as u64 * INSTANCE_BYTES,
            wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::STORAGE,
        );
        queue.write_buffer(&overlay, 0, bytemuck::bytes_of(&Entry::FIXED));

        let atlas_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph-atlas"),
            size: wgpu::Extent3d { width: PAGE_SIZE, height: PAGE_SIZE, depth_or_array_layers: POOL_PAGES },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_tex.create_view(&wgpu::TextureViewDescriptor {
            dimension: Some(wgpu::TextureViewDimension::D2Array),
            ..Default::default()
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let binding = |binding, visibility, ty| wgpu::BindGroupLayoutEntry { binding, visibility, ty, count: None };
        let buffer_type = |ty, has_dynamic_offset| wgpu::BindingType::Buffer { ty, has_dynamic_offset, min_binding_size: None };
        let atlas_type = wgpu::BindingType::Texture {
            sample_type: wgpu::TextureSampleType::Float { filterable: true },
            view_dimension: wgpu::TextureViewDimension::D2Array,
            multisampled: false,
        };
        let (vertex, fragment) = (wgpu::ShaderStages::VERTEX, wgpu::ShaderStages::FRAGMENT);
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("quads-layout"),
            entries: &[
                binding(0, vertex, buffer_type(wgpu::BufferBindingType::Uniform, false)),
                binding(1, fragment, atlas_type),
                binding(2, fragment, wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering)),
            ],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quads-bg"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&atlas_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let table_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("position-table-layout"),
            entries: &[binding(0, vertex, buffer_type(wgpu::BufferBindingType::Storage { read_only: true }, true))],
        });
        let overlay_table = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("overlay-position-table"),
            layout: &table_layout,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: overlay.as_entire_binding() }],
        });
        let pl_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("quads-pl"),
            bind_group_layouts: &[&bgl, &table_layout],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("quads"),
            layout: Some(&pl_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: INSTANCE_BYTES,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Unorm8x4, 2 => Uint32x2, 3 => Uint32],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some("fs"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: config.format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let mut ranges = Ranges::default();
        let pages = Pages::new(&device, table_layout, &mut ranges);
        let timer = GpuTimer::new(&device, &queue);
        if timer.is_none() {
            info!("gfx: no timestamp queries, GPU time is not measured");
        }

        info!("gfx: initialised in {:.1} ms", t0.elapsed().as_secs_f64() * 1e3);
        Gfx {
            window,
            surface,
            device,
            queue,
            config,
            pipeline,
            bind_group,
            uniform,
            pages,
            ranges,
            overlay,
            overlay_table,
            atlas_tex,
            uploaded: 0,
            timer,
        }
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        self.config.width = w.max(1);
        self.config.height = h.max(1);
        self.surface.configure(&self.device, &self.config);
        debug!("gfx: surface reconfigured to {}x{}", self.config.width, self.config.height);
    }

    pub fn logical_size(&self) -> (f32, f32) {
        let s = self.window.inner_size();
        let f = self.window.scale_factor() as f32;
        (s.width as f32 / f, s.height as f32 / f)
    }

    pub fn scale(&self) -> f32 {
        self.window.scale_factor() as f32
    }

    /// Once per frame, before composing.
    pub fn tend_pages(&mut self) {
        self.pages.tend(&mut self.ranges);
    }

    /// Upload what composing a window changed, and its position table.
    pub fn upload(&mut self, uploads: &Uploads, table: Option<Table>) {
        for write in &uploads.writes {
            let instances = &uploads.instances[write.instances.clone()];
            self.write(write.page, write.start, bytemuck::cast_slice(instances));
        }
        if let Some(t) = table {
            self.write(t.page, t.start, bytemuck::cast_slice(t.slots));
            self.write(t.page, t.start + t.boxes_at, bytemuck::cast_slice(&uploads.boxes));
        }
    }

    /// Only the place of a window on the surface has changed.
    pub fn move_window(&mut self, table: Table) {
        self.write(table.page, table.start, bytemuck::cast_slice(&table.slots[..1]));
    }

    /// `start` counts instances, which are as large as entries.
    fn write(&mut self, page: u32, start: u32, bytes: &[u8]) {
        let Some(page) = self.pages.get(page) else { return };
        if !bytes.is_empty() {
            self.queue.write_buffer(&page.buffer, start as u64 * INSTANCE_BYTES, bytes);
            self.uploaded += bytes.len() as u64;
        }
    }

    /// Put new glyphs into the atlas.
    pub fn upload_glyphs(&mut self, b: &Bitmap) {
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas_tex,
                mip_level: 0,
                origin: wgpu::Origin3d { x: b.x, y: b.y, z: b.layer as u32 },
                aspect: wgpu::TextureAspect::All,
            },
            &b.pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(b.w), rows_per_image: Some(b.h) },
            wgpu::Extent3d { width: b.w, height: b.h, depth_or_array_layers: 1 },
        );
        self.uploaded += b.pixels.len() as u64;
    }

    /// GPU microseconds of frames that have finished since the last call.
    pub fn gpu_times(&mut self, report: impl FnMut(u64)) {
        if let Some(timer) = &mut self.timer {
            timer.collect(report);
        }
    }

    /// May block until the previous frame is on its way to the screen.
    pub fn acquire(&mut self) -> Option<Frame> {
        let t0 = Instant::now();
        let surface = match self.surface.get_current_texture() {
            Ok(f) => f,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                debug!("gfx: surface lost/outdated, reconfiguring");
                self.surface.configure(&self.device, &self.config);
                self.retry_later();
                return None;
            }
            Err(wgpu::SurfaceError::Timeout) => {
                warn!("gfx: surface acquire timed out");
                self.retry_later();
                return None;
            }
            Err(e) => {
                error!("gfx: surface error: {e:?}");
                self.retry_later();
                return None;
            }
        };
        Some(Frame { surface, acquire_us: t0.elapsed().as_micros() as u64 })
    }

    /// Draw the content of each window, which together covers `area` px², and `overlay` on top.
    pub fn draw<'a>(
        &mut self,
        frame: Frame,
        content: impl Iterator<Item = (Table<'a>, &'a [Draw])>,
        area: f32,
        overlay: &[Rect; OVERLAY],
        logical: (f32, f32),
    ) -> FrameCost {
        let Frame { surface: frame, acquire_us } = frame;
        let t1 = Instant::now();

        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let texel = 1.0 / PAGE_SIZE as f32;
        let globals = [logical.0, logical.1, texel, texel];
        let on_top = overlay.map(|r| Instance::rect(&r, 0));
        self.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&globals));
        self.queue.write_buffer(&self.overlay, ENTRY_BYTES, bytemuck::cast_slice(&on_top));
        self.uploaded += (std::mem::size_of_val(&globals) + std::mem::size_of_val(&on_top)) as u64;

        let (mut draws, mut instances) = (1, OVERLAY as u32);
        let slot = self.timer.as_ref().and_then(|t| t.free_slot());
        let mut enc = self.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("frame") });
        {
            let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color { r: 0.07, g: 0.07, b: 0.09, a: 1.0 }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: self.timer.as_ref().zip(slot).map(|(t, slot)| t.writes(slot)),
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.pipeline);
            pass.set_bind_group(0, &self.bind_group, &[]);
            let mut bound = None;
            for (table, list) in content {
                let Some(page) = self.pages.get(table.page) else { continue };
                pass.set_bind_group(1, &page.tables, &[table.start * ENTRY_BYTES as u32]);
                for draw in list {
                    let Some(page) = self.pages.get(draw.page) else { continue };
                    if bound != Some(draw.page) {
                        bound = Some(draw.page);
                        pass.set_vertex_buffer(0, page.buffer.slice(..));
                    }
                    pass.draw(0..6, draw.start..draw.end);
                    draws += 1;
                    instances += draw.end - draw.start;
                }
            }
            pass.set_bind_group(1, &self.overlay_table, &[0]);
            pass.set_vertex_buffer(0, self.overlay.slice(ENTRY_BYTES..));
            pass.draw(0..6, 0..OVERLAY as u32);
        }
        if let Some((timer, slot)) = self.timer.as_ref().zip(slot) {
            timer.resolve(&mut enc, slot);
        }
        self.queue.submit(Some(enc.finish()));
        if let Some((timer, slot)) = self.timer.as_mut().zip(slot) {
            timer.read_back(slot);
        }
        let t2 = Instant::now();

        self.window.pre_present_notify();
        frame.present();
        let t3 = Instant::now();
        self.window.request_redraw();

        let overlay_area: f32 = overlay.iter().map(|r| drawn_area([r.x, r.y, r.w, r.h], r.clip, logical)).sum();
        FrameCost {
            acquire_us,
            work_us: (t2 - t1).as_micros() as u64,
            present_us: (t3 - t2).as_micros() as u64,
            uploaded: std::mem::take(&mut self.uploaded),
            draws,
            instances,
            area: (area + overlay_area) / (logical.0 * logical.1).max(1.0),
        }
    }

    /// After a failed acquire, wait a bit before asking for the next frame so a persistent
    /// failure can never turn into a busy loop (dangerous under SCHED_FIFO).
    fn retry_later(&self) {
        std::thread::sleep(Duration::from_millis(8));
        self.window.request_redraw();
    }
}
