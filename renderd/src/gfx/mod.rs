//! wgpu setup and a tiny instanced-rectangle renderer.
//!
//! Instance buffer layout: [0, MAX_RECTS) client rects, [MAX_RECTS, MAX_RECTS+MAX_OVERLAY)
//! renderd-local overlay rects (status light, sweep bar). Client rects are only re-uploaded
//! when a new scene generation arrives; the overlay is rewritten every frame.

use log::{debug, error, info, warn};
mod rect;
mod timer;

pub use rect::{Rect, MAX_RECTS, NO_CLIP};
use rect::drawn_area;
use timer::GpuTimer;
use std::{sync::Arc, time::Duration, time::Instant};
use winit::window::Window;

pub const MAX_OVERLAY: usize = 16;
const RECT_BYTES: u64 = std::mem::size_of::<Rect>() as u64;

const SHADER: &str = include_str!("rect.wgsl");

use crate::text::{Batch, GlyphInst, GlyphList, ATLAS_SIZE, MAX_GLYPHS};

const GLYPH_BYTES: u64 = std::mem::size_of::<GlyphInst>() as u64;

const GLYPH_SHADER: &str = include_str!("glyph.wgsl");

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
    bind_group: wgpu::BindGroup,
    uniform: wgpu::Buffer,
    instances: wgpu::Buffer,
    atlas_tex: wgpu::Texture,
    glyph_pipeline: wgpu::RenderPipeline,
    glyph_bind_group: wgpu::BindGroup,
    glyph_instances: wgpu::Buffer,
    glyph_count: u32,
    batches: Vec<Batch>,
    client_area: f32, // drawn by the client's instances, logical px²
    uploaded: u64,    // bytes since the last `draw`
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
            label: Some("rects"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("globals"),
            size: 16,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("globals-layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("globals-bg"),
            layout: &bgl,
            entries: &[wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }],
        });
        let pl_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("rects-layout"),
            bind_group_layouts: &[&bgl],
            push_constant_ranges: &[],
        });
        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("rects"),
            layout: Some(&pl_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: RECT_BYTES,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x2, 3 => Float32x4, 4 => Float32x4],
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
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("instances"),
            size: (MAX_RECTS + MAX_OVERLAY) as u64 * RECT_BYTES,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // ---- glyph pipeline ----
        let atlas_tex = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("glyph-atlas"),
            size: wgpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_SIZE, depth_or_array_layers: 1 },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::R8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let atlas_view = atlas_tex.create_view(&wgpu::TextureViewDescriptor::default());
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let glyph_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("glyphs"),
            source: wgpu::ShaderSource::Wgsl(GLYPH_SHADER.into()),
        });
        let glyph_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("glyphs-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let glyph_bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("glyphs-bg"),
            layout: &glyph_bgl,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(&atlas_view) },
                wgpu::BindGroupEntry { binding: 2, resource: wgpu::BindingResource::Sampler(&sampler) },
            ],
        });
        let glyph_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("glyphs-pl"),
            bind_group_layouts: &[&glyph_bgl],
            push_constant_ranges: &[],
        });
        let glyph_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("glyphs"),
            layout: Some(&glyph_layout),
            vertex: wgpu::VertexState {
                module: &glyph_shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: GLYPH_BYTES,
                    step_mode: wgpu::VertexStepMode::Instance,
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4, 3 => Float32x4],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &glyph_shader,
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
        let glyph_instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("glyph-instances"),
            size: MAX_GLYPHS as u64 * GLYPH_BYTES,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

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
            instances,
            atlas_tex,
            glyph_pipeline,
            glyph_bind_group,
            glyph_instances,
            glyph_count: 0,
            batches: Vec::new(),
            client_area: 0.0,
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

    /// Upload the client's rects and glyph quads (only called when what is on screen changed).
    pub fn upload_client(&mut self, rects: &[Rect], glyphs: &GlyphList) {
        let quads = &glyphs.quads[..glyphs.quads.len().min(MAX_GLYPHS)];
        if !rects.is_empty() {
            self.queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(rects));
        }
        if !quads.is_empty() {
            self.queue.write_buffer(&self.glyph_instances, 0, bytemuck::cast_slice(quads));
        }
        self.uploaded += (std::mem::size_of_val(rects) + std::mem::size_of_val(quads)) as u64;
        let size = self.logical_size();
        self.client_area = rects.iter().map(|r| drawn_area([r.x, r.y, r.w, r.h], r.clip, size)).sum::<f32>()
            + quads.iter().map(|q| drawn_area(q.rect, q.clip, size)).sum::<f32>();
        self.glyph_count = quads.len() as u32;
        self.batches.clone_from(&glyphs.batches); // reuses capacity, at most MAX_TEXTS entries
    }

    /// Replace the whole glyph atlas (R8, ATLAS_SIZE^2). One bounded copy, only on a new atlas generation.
    pub fn upload_atlas(&mut self, pixels: &[u8]) {
        if pixels.len() != (ATLAS_SIZE * ATLAS_SIZE) as usize {
            return;
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &self.atlas_tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ATLAS_SIZE), rows_per_image: Some(ATLAS_SIZE) },
            wgpu::Extent3d { width: ATLAS_SIZE, height: ATLAS_SIZE, depth_or_array_layers: 1 },
        );
        self.uploaded += pixels.len() as u64;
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

    pub fn draw(&mut self, frame: Frame, client_count: u32, overlay: &[Rect], logical: (f32, f32)) -> FrameCost {
        debug_assert!(overlay.len() <= MAX_OVERLAY);
        let Frame { surface: frame, acquire_us } = frame;
        let t1 = Instant::now();

        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        let globals = [logical.0, logical.1, 0.0f32, 0.0f32];
        self.queue.write_buffer(&self.uniform, 0, bytemuck::bytes_of(&globals));
        self.uploaded += (std::mem::size_of_val(&globals) + std::mem::size_of_val(overlay)) as u64;
        if !overlay.is_empty() {
            self.queue
                .write_buffer(&self.instances, MAX_RECTS as u64 * RECT_BYTES, bytemuck::cast_slice(overlay));
        }

        let mut draws = 0u32;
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
            pass.set_vertex_buffer(0, self.instances.slice(..));
            let mut r = 0u32;
            for b in &self.batches {
                let end = b.rects_end.min(client_count);
                if end > r {
                    pass.draw(0..6, r..end);
                    draws += 1;
                    r = end;
                }
                let (gs, ge) = (b.glyph_start, b.glyph_end.min(self.glyph_count));
                if ge > gs {
                    pass.set_pipeline(&self.glyph_pipeline);
                    pass.set_bind_group(0, &self.glyph_bind_group, &[]);
                    pass.set_vertex_buffer(0, self.glyph_instances.slice(..));
                    pass.draw(0..6, gs..ge);
                    draws += 1;
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_vertex_buffer(0, self.instances.slice(..));
                }
            }
            if client_count > r {
                pass.draw(0..6, r..client_count);
                draws += 1;
            }
            if !overlay.is_empty() {
                let base = MAX_RECTS as u32;
                pass.draw(0..6, base..base + overlay.len() as u32);
                draws += 1;
            }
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
            instances: client_count + self.glyph_count + overlay.len() as u32,
            area: (self.client_area + overlay_area) / (logical.0 * logical.1).max(1.0),
        }
    }

    /// After a failed acquire, wait a bit before asking for the next frame so a persistent
    /// failure can never turn into a busy loop (dangerous under SCHED_FIFO).
    fn retry_later(&self) {
        std::thread::sleep(Duration::from_millis(8));
        self.window.request_redraw();
    }
}
