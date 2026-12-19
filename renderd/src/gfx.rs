//! wgpu setup and a tiny instanced-rectangle renderer.
//!
//! Instance buffer layout: [0, MAX_RECTS) client rects, [MAX_RECTS, MAX_RECTS+MAX_OVERLAY)
//! renderd-local overlay rects (status light, sweep bar). Client rects are only re-uploaded
//! when a new scene generation arrives; the overlay is rewritten every frame.

use log::{debug, error, info, warn};
use proto::{Rect, MAX_RECTS};
use std::{sync::Arc, time::Duration, time::Instant};
use winit::window::Window;

pub const MAX_OVERLAY: usize = 16;
const RECT_BYTES: u64 = std::mem::size_of::<Rect>() as u64;

const SHADER: &str = r#"
struct Globals {
    res: vec2<f32>,
    pad: vec2<f32>,
}
@group(0) @binding(0) var<uniform> g: Globals;

struct VsIn {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) shape: vec2<f32>,
    @location(3) border_color: vec4<f32>,
}
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) local: vec2<f32>,
    @location(2) size: vec2<f32>,
    @location(3) shape: vec2<f32>,
    @location(4) border_color: vec4<f32>,
}

@vertex
fn vs(v: VsIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[v.vi];
    let p = v.rect.xy + c * v.rect.zw;
    var o: VsOut;
    o.pos = vec4<f32>(p.x / g.res.x * 2.0 - 1.0, 1.0 - p.y / g.res.y * 2.0, 0.0, 1.0);
    o.color = v.color;
    o.local = c;
    o.size = v.rect.zw;
    o.shape = v.shape;
    o.border_color = v.border_color;
    return o;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let half_size = v.size * 0.5;
    let radius = clamp(v.shape.x, 0.0, min(half_size.x, half_size.y));
    let p = (v.local - vec2<f32>(0.5, 0.5)) * v.size;
    let q = abs(p) - half_size + vec2<f32>(radius, radius);
    let distance = length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - radius;
    let aa = max(fwidth(distance), 0.001);
    let outer = 1.0 - smoothstep(-aa, aa, distance);
    let inner_distance = distance + v.shape.y;
    let inner = 1.0 - smoothstep(-aa, aa, inner_distance);
    let fill_weight = select(inner, 1.0, v.shape.y <= 0.0);
    let fill = v.color * fill_weight;
    let border = v.border_color * max(outer - inner, 0.0);
    return fill + border;
}
"#;

use crate::text::{Batch, GlyphInst, GlyphList, ATLAS_SIZE, MAX_GLYPHS};

const GLYPH_BYTES: u64 = std::mem::size_of::<GlyphInst>() as u64;

const GLYPH_SHADER: &str = r#"
struct Globals { res: vec2<f32>, pad: vec2<f32> }
@group(0) @binding(0) var<uniform> g: Globals;
@group(0) @binding(1) var atlas: texture_2d<f32>;
@group(0) @binding(2) var samp: sampler;

struct VsIn {
    @builtin(vertex_index) vi: u32,
    @location(0) rect: vec4<f32>,
    @location(1) uv: vec4<f32>,
    @location(2) color: vec4<f32>,
}
struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
    @location(1) color: vec4<f32>,
}

@vertex
fn vs(v: VsIn) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0), vec2<f32>(1.0, 0.0), vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0), vec2<f32>(1.0, 0.0), vec2<f32>(1.0, 1.0),
    );
    let c = corners[v.vi];
    let p = v.rect.xy + c * v.rect.zw;
    var o: VsOut;
    o.pos = vec4<f32>(p.x / g.res.x * 2.0 - 1.0, 1.0 - p.y / g.res.y * 2.0, 0.0, 1.0);
    o.uv = mix(v.uv.xy, v.uv.zw, c);
    o.color = v.color;
    return o;
}

@fragment
fn fs(v: VsOut) -> @location(0) vec4<f32> {
    let a = textureSample(atlas, samp, v.uv).r;
    return vec4<f32>(v.color.rgb, v.color.a * a);
}
"#;

pub struct FrameTiming {
    pub acquire_us: u64,
    pub work_us: u64,
    pub present_us: u64,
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

        let (device, queue) =
            pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor::default(), None))
                .expect("request_device failed");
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
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x2, 3 => Float32x4],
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
                    attributes: &wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4, 2 => Float32x4],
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
        if !rects.is_empty() {
            self.queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(rects));
        }
        let n = glyphs.quads.len().min(MAX_GLYPHS);
        if n > 0 {
            self.queue.write_buffer(&self.glyph_instances, 0, bytemuck::cast_slice(&glyphs.quads[..n]));
        }
        self.glyph_count = n as u32;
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
    }

    pub fn render(&mut self, client_count: u32, overlay: &[Rect], logical: (f32, f32)) -> Option<FrameTiming> {
        debug_assert!(overlay.len() <= MAX_OVERLAY);
        let t0 = Instant::now();
        let frame = match self.surface.get_current_texture() {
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
        let t1 = Instant::now();

        let view = frame.texture.create_view(&wgpu::TextureViewDescriptor::default());
        self.queue
            .write_buffer(&self.uniform, 0, bytemuck::bytes_of(&[logical.0, logical.1, 0.0f32, 0.0f32]));
        if !overlay.is_empty() {
            self.queue
                .write_buffer(&self.instances, MAX_RECTS as u64 * RECT_BYTES, bytemuck::cast_slice(overlay));
        }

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
                timestamp_writes: None,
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
                    r = end;
                }
                let (gs, ge) = (b.glyph_start, b.glyph_end.min(self.glyph_count));
                if ge > gs {
                    pass.set_pipeline(&self.glyph_pipeline);
                    pass.set_bind_group(0, &self.glyph_bind_group, &[]);
                    pass.set_vertex_buffer(0, self.glyph_instances.slice(..));
                    pass.draw(0..6, gs..ge);
                    pass.set_pipeline(&self.pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_vertex_buffer(0, self.instances.slice(..));
                }
            }
            if client_count > r {
                pass.draw(0..6, r..client_count);
            }
            if !overlay.is_empty() {
                let base = MAX_RECTS as u32;
                pass.draw(0..6, base..base + overlay.len() as u32);
            }
        }
        self.queue.submit(Some(enc.finish()));
        let t2 = Instant::now();

        self.window.pre_present_notify();
        frame.present();
        let t3 = Instant::now();
        self.window.request_redraw();

        Some(FrameTiming {
            acquire_us: (t1 - t0).as_micros() as u64,
            work_us: (t2 - t1).as_micros() as u64,
            present_us: (t3 - t2).as_micros() as u64,
        })
    }

    /// After a failed acquire, wait a bit before asking for the next frame so a persistent
    /// failure can never turn into a busy loop (dangerous under SCHED_FIFO).
    fn retry_later(&self) {
        std::thread::sleep(Duration::from_millis(8));
        self.window.request_redraw();
    }
}
