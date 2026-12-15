//! wgpu device/surface/pipeline setup and quad drawing — the plan-02
//! spike's proven configuration, verbatim where possible:
//!
//! - PostMultiplied-first alpha negotiation (spike finding 1: the macOS
//!   Metal surface offers only `[Opaque, PostMultiplied]` here),
//! - clear alpha 0, `SrcAlpha/OneMinusSrcAlpha` blending over
//!   straight-alpha RGBA textures (spike convention),
//! - one pipeline, one textured-quad shader with a UV sub-rect uniform
//!   (256-byte-aligned uniform slots — spike finding 3),
//! - the atlas uploaded ONCE at startup; the UI layer re-uploaded only
//!   when its rasterized content changes.

use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use winit::window::Window;

/// Per-quad uniform: 48 bytes (three vec4s — no padding surprises).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(crate) struct QuadUniform {
    /// Destination rect in physical pixels, top-left origin: [x, y, w, h].
    pub dest: [f32; 4],
    /// UV sub-rect: [u0, v0, u1, v1].
    pub uv: [f32; 4],
    /// [surface_width_px, surface_height_px, _, _].
    pub misc: [f32; 4],
}

const SHADER: &str = r"
struct QuadUniform {
    dest: vec4<f32>,
    uv: vec4<f32>,
    misc: vec4<f32>,
};
@group(0) @binding(0) var<uniform> u: QuadUniform;
@group(0) @binding(1) var samp: sampler;
@group(0) @binding(2) var tex: texture_2d<f32>;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs(@builtin(vertex_index) vi: u32) -> VsOut {
    // Two triangles covering the destination rect.
    var corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(1.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    let q = corners[vi];
    let px = u.dest.x + q.x * u.dest.z;
    let py = u.dest.y + q.y * u.dest.w;
    // Physical pixels (top-left origin) → NDC (y flipped).
    let x = px / u.misc.x * 2.0 - 1.0;
    let y = 1.0 - py / u.misc.y * 2.0;
    var out: VsOut;
    out.pos = vec4(x, y, 0.0, 1.0);
    out.uv = vec2(
        u.uv.x + q.x * (u.uv.z - u.uv.x),
        u.uv.y + q.y * (u.uv.w - u.uv.y),
    );
    return out;
}

@fragment
fn fs(in: VsOut) -> @location(0) vec4<f32> {
    // ALPHA CONVENTION (spike finding 1): textures hold STRAIGHT-alpha
    // RGBA, the pipeline uses standard (SrcAlpha, OneMinusSrcAlpha)
    // blending over a transparent clear, and the negotiated composite
    // alpha mode is PostMultiplied on macOS — visually verified in the
    // plan-02 spike.
    return textureSample(tex, samp, in.uv);
}
";

/// Everything GPU for the pet window.
pub(crate) struct Gpu {
    _instance: wgpu::Instance,
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    quad_stride: u64,
    sampler: wgpu::Sampler,
    bind_group_layout: wgpu::BindGroupLayout,
    /// Sprite atlas texture (uploaded once, at init).
    pub atlas_view: wgpu::TextureView,
}

/// Upload a straight-alpha RGBA texture once.
pub(crate) fn upload_rgba_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    data: &[u8],
    width: u32,
    height: u32,
) -> wgpu::TextureView {
    let tex = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &tex,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        data,
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(width * 4),
            rows_per_image: Some(height),
        },
        wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
    );
    tex.create_view(&wgpu::TextureViewDescriptor::default())
}

/// Full GPU init: instance → adapter → device → surface (alpha-mode
/// negotiation) → pipeline + atlas texture. `atlas` is the decoded RGBA
/// spritesheet.
pub(crate) fn init_gpu(window: Arc<Window>, atlas: &image::RgbaImage) -> Result<Gpu, String> {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    // `Arc<Window>` satisfies the raw-window-handle traits → a 'static
    // surface that keeps the window alive alongside our own Arc handle.
    let size = window.inner_size();
    let surface = instance
        .create_surface(window)
        .map_err(|err| format!("create surface: {err}"))?;

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        // A desktop pet is a low-power workload; on Apple Silicon this
        // selects the integrated GPU.
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
        apply_limit_buckets: true,
    }))
    .map_err(|err| format!("request adapter: {err}"))?;
    let info = adapter.get_info();
    tracing::info!(name = %info.name, backend = ?info.backend, "GPU adapter");

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("fastpets-render"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .map_err(|err| format!("request device: {err}"))?;

    let surface_caps = surface.get_capabilities(&adapter);
    // Alpha-mode negotiation: PostMultiplied first (the macOS Metal
    // surface offers [Opaque, PostMultiplied] — spike finding 1).
    let alpha_mode = if surface_caps
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PostMultiplied)
    {
        wgpu::CompositeAlphaMode::PostMultiplied
    } else if surface_caps
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
    {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else if surface_caps
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::Inherit)
    {
        wgpu::CompositeAlphaMode::Inherit
    } else {
        surface_caps
            .alpha_modes
            .first()
            .copied()
            .unwrap_or_default()
    };
    tracing::info!(mode = ?alpha_mode, supported = ?surface_caps.alpha_modes, "surface alpha mode");

    let format = if surface_caps
        .formats
        .contains(&wgpu::TextureFormat::Bgra8Unorm)
    {
        wgpu::TextureFormat::Bgra8Unorm
    } else {
        surface_caps
            .formats
            .first()
            .copied()
            .ok_or("surface format")?
    };

    let config = wgpu::SurfaceConfiguration {
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        format,
        color_space: wgpu::SurfaceColorSpace::Auto,
        width: size.width,
        height: size.height,
        present_mode: wgpu::PresentMode::Fifo,
        desired_maximum_frame_latency: 2,
        alpha_mode,
        view_formats: Vec::new(),
    };
    surface.configure(&device, &config);

    // Atlas: uploaded ONCE here (verified by this log line appearing
    // exactly once per process).
    let atlas_view = upload_rgba_texture(
        &device,
        &queue,
        "atlas",
        atlas.as_raw(),
        atlas.width(),
        atlas.height(),
    );
    tracing::info!(
        w = atlas.width(),
        h = atlas.height(),
        "atlas texture uploaded once"
    );

    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("quad"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let bind_group_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("quad"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    });
    let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
        label: Some("quad"),
        bind_group_layouts: &[Some(&bind_group_layout)],
        immediate_size: 0,
    });
    let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("quad"),
        layout: Some(&layout),
        vertex: wgpu::VertexState {
            module: &shader,
            entry_point: None,
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: wgpu::PrimitiveState::default(),
        depth_stencil: None,
        multisample: wgpu::MultisampleState::default(),
        fragment: Some(wgpu::FragmentState {
            module: &shader,
            entry_point: None,
            compilation_options: Default::default(),
            // Straight-alpha convention: standard blending over a
            // transparent clear (see the shader comment).
            targets: &[Some(wgpu::ColorTargetState {
                format,
                blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                write_mask: wgpu::ColorWrites::ALL,
            })],
        }),
        multiview_mask: None,
        cache: None,
    });

    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("linear"),
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });

    // Uniform slots: [0]=ui layer, [1]=sprite. Each slot padded to the
    // device's min_uniform_buffer_offset_alignment (256 on Metal — a
    // 48-byte stride would fail validation; spike finding 3).
    let quad_stride: u64 = (device.limits().min_uniform_buffer_offset_alignment as u64)
        .max(std::mem::size_of::<QuadUniform>() as u64);
    let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("quads"),
        size: 2 * quad_stride,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });

    Ok(Gpu {
        _instance: instance,
        device,
        queue,
        surface,
        config,
        pipeline,
        uniform_buf,
        quad_stride,
        sampler,
        bind_group_layout,
        atlas_view,
    })
}

impl Gpu {
    /// Reconfigure the surface after a backing-store size change.
    pub fn resize(&mut self, width: u32, height: u32) {
        self.config.width = width;
        self.config.height = height;
        self.surface.configure(&self.device, &self.config);
    }

    /// A quad bind group binding uniform slot `slot` (0/1) to `view`.
    pub fn quad_bind_group(&self, slot: usize, view: &wgpu::TextureView) -> wgpu::BindGroup {
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quad"),
            layout: &self.bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniform_buf,
                        offset: slot as u64 * self.quad_stride,
                        size: std::num::NonZero::new(std::mem::size_of::<QuadUniform>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(view),
                },
            ],
        })
    }

    /// Write a quad uniform into slot 0 (ui) / 1 (sprite).
    pub fn write_quad(&self, slot: usize, quad: &QuadUniform) {
        self.queue.write_buffer(
            &self.uniform_buf,
            slot as u64 * self.quad_stride,
            bytemuck::bytes_of(quad),
        );
    }

    /// Present one frame: `quads` in back-to-front order as
    /// `(bind group, uniform slot)` pairs.
    pub fn draw(&mut self, quads: &[(wgpu::BindGroup, usize)]) -> Result<(), String> {
        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => return Err(format!("surface error: {other:?}")),
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        // Clear to fully transparent — no black box.
                        load: wgpu::LoadOp::Clear(wgpu::Color {
                            r: 0.0,
                            g: 0.0,
                            b: 0.0,
                            a: 0.0,
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            pass.set_pipeline(&self.pipeline);
            for (bind_group, _) in quads {
                pass.set_bind_group(0, bind_group, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        self.queue.submit([encoder.finish()]);
        self.queue.present(frame);
        Ok(())
    }
}
