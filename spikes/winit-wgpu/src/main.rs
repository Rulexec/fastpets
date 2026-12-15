//! fastpets plan-02 spike B — rendering-stack candidate: **winit 0.30 + wgpu + cosmic-text**.
//!
//! What this spike proves (see `plans/02-render-stack-spike-plan.md`):
//! - transparent, borderless, always-on-top, non-activating (accessory) window on macOS
//! - wgpu swapchain alpha-mode negotiation (PreMultiplied → PostMultiplied → Inherit)
//! - repaints ONLY on wake events from a timer thread (sprite frame cadence)
//! - minimal-but-honest cosmic-text integration: fontdb + layout + rasterize +
//!   upload, so plan 06 can budget the real text cost
//!
//! Measurement log goes to stderr, one line per event:
//! `SPIKE start`, `POLICY`, `GPU adapter`, `ALPHA`, `SURFACE`, `TEX uploaded`,
//! `TEXT`, `READY`, `PAINT <seq> ...`, `STATS t=<s> paints=<n>`, `SUMMARY ...`.
//!
//! Env vars (read once at startup): SPIKE_PAUSE, SPIKE_NOPILL, SPIKE_SECONDS.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use bytemuck::{Pod, Zeroable};
use winit::application::ApplicationHandler;
use winit::dpi::LogicalSize;
use winit::event::WindowEvent;
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowLevel};

#[cfg(target_os = "macos")]
use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};

// ---- openpets V2 atlas layout: 1536x2288, 8 cols x 11 rows of 192x208 cells ----
const ATLAS_W: u32 = 1536;
const ATLAS_H: u32 = 2288;
const CELL_W: f32 = 192.0;
const CELL_H: f32 = 208.0;
/// `running` sprite state: row 7, 6 frames, 820 ms loop (openpets state table).
const RUN_ROW: u32 = 7;
const RUN_FRAMES: u32 = 6;
const RUN_TOTAL_MS: f64 = 820.0;
/// 820/6 ≈ 136.67 ms per frame → ~7.3 fps.
const FRAME_MS: f64 = RUN_TOTAL_MS / RUN_FRAMES as f64;

const WINDOW_W: f32 = 400.0;
const WINDOW_H: f32 = 420.0;
const STACK: &str = "winit-wgpu";

struct EnvOpts {
    pause: bool,
    nopill: bool,
    seconds: Option<u64>,
}

fn read_env(stack: &str) -> EnvOpts {
    let flag = |name: &str| std::env::var(name).map(|v| v == "1").unwrap_or(false);
    let opts = EnvOpts {
        pause: flag("SPIKE_PAUSE"),
        nopill: flag("SPIKE_NOPILL"),
        seconds: std::env::var("SPIKE_SECONDS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok()),
    };
    eprintln!(
        "SPIKE {stack} env pause={} nopill={} seconds={}",
        opts.pause as u8,
        opts.nopill as u8,
        opts.seconds.map(|s| s.to_string()).unwrap_or("none".into())
    );
    opts
}

/// macOS: make this an accessory app (no Dock icon, no menu bar, does not
/// activate on show). MUST run on the main thread before the event loop is
/// created — winit only sets an activation policy when explicitly configured,
/// so a policy set here survives `EventLoop` creation.
#[cfg(target_os = "macos")]
fn macos_set_accessory_policy() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    // `sharedApplication(mtm)` is safe: the MainThreadMarker is the proof we
    // are on the main thread; the call is idempotent.
    let app = NSApplication::sharedApplication(mtm);
    let ok = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    eprintln!("POLICY accessory set={ok}");
}

#[cfg(target_os = "macos")]
fn screen_scale_factor() -> f64 {
    use objc2::MainThreadMarker;
    use objc2_app_kit::NSScreen;

    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    match NSScreen::mainScreen(mtm) {
        Some(screen) => f64::from(screen.backingScaleFactor()),
        None => 1.0,
    }
}

#[cfg(not(target_os = "macos"))]
fn screen_scale_factor() -> f64 {
    1.0
}

/// Timer-thread wake events. `Frame` = next sprite frame boundary is due;
/// `Exit` = SPIKE_SECONDS deadline reached.
#[derive(Debug)]
enum Wake {
    Frame,
    Exit,
}

/// Per-quad uniform: 48 bytes (three vec4s → no padding surprises).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct QuadUniform {
    /// destination rect in physical pixels, top-left origin: [x, y, w, h]
    dest: [f32; 4],
    /// UV sub-rect: [u0, v0, u1, v1]
    uv: [f32; 4],
    /// [surface_width_px, surface_height_px, _, _]
    misc: [f32; 4],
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
    // two triangles covering the destination rect
    var corners = array<vec2<f32>, 6>(
        vec2(0.0, 0.0), vec2(1.0, 0.0), vec2(0.0, 1.0),
        vec2(1.0, 0.0), vec2(1.0, 1.0), vec2(0.0, 1.0),
    );
    let q = corners[vi];
    let px = u.dest.x + q.x * u.dest.z;
    let py = u.dest.y + q.y * u.dest.w;
    // physical pixels (top-left origin) → NDC (y flipped)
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
    // ALPHA CONVENTION (spike finding): the atlas/text textures hold
    // STRAIGHT-alpha RGBA and the pipeline uses standard blending
    // (SrcAlpha, OneMinusSrcAlpha), per the spike plan.
    // If the negotiated composite alpha mode is PreMultiplied, the OS
    // compositor interprets the swapchain as premultiplied, which can
    // brighten semi-transparent sprite edges. Plan 06 will premultiply
    // here (rgb * a) and switch to blend One/OneMinusSrcAlpha if needed.
    return textureSample(tex, samp, in.uv);
}
";

// ---------------------------------------------------------------------------
// cosmic-text: fontdb + layout + rasterize ONE line at startup → RGBA scratch
// ---------------------------------------------------------------------------

struct PillScratch {
    rgba: Vec<u8>, // straight-alpha RGBA, top-left origin
    width: u32,
    height: u32,
    glyphs: usize,
}

/// Layout "Working" in the system sans font and rasterize it (plus a rounded
/// pill background) into a scratch RGBA surface, once at startup. This is the
/// full cosmic-text plumbing plan 06 would pay for: fontdb load + shaping +
/// rasterization + texture upload.
fn rasterize_pill(text: &str, scale: f32) -> PillScratch {
    use cosmic_text::{
        Attrs, Buffer, Family, FontSystem, Metrics, Shaping, SwashCache, SwashContent,
    };

    let mut font_system = FontSystem::new(); // loads the system fontdb
    let mut swash_cache = SwashCache::new();
    // Metrics scaled to the display factor so the pill is crisp on retina.
    let metrics = Metrics::new(15.0, 20.0).scale(scale);
    let mut buffer = Buffer::new(&mut font_system, metrics);
    buffer.set_size(Some(400.0), Some(40.0));
    buffer.set_text(
        text,
        &Attrs::new().family(Family::SansSerif),
        Shaping::Advanced,
        None,
    );
    buffer.shape_until_scroll(&mut font_system, false);

    // Collect physical glyphs (display scale factor folded in).
    let mut glyphs = Vec::new();
    for run in buffer.layout_runs() {
        for glyph in run.glyphs {
            glyphs.push(glyph.physical((0.0, run.line_y), scale));
        }
    }

    // Bounding box over glyph placements.
    let mut min_x = i32::MAX;
    let mut min_y = i32::MAX;
    let mut max_x = i32::MIN;
    let mut max_y = i32::MIN;
    for g in &glyphs {
        let image = swash_cache
            .get_image(&mut font_system, g.cache_key)
            .as_ref()
            .expect("glyph rasterized");
        let p = &image.placement;
        min_x = min_x.min(g.x + p.left as i32);
        min_y = min_y.min(g.y - p.top as i32);
        max_x = max_x.max(g.x + p.left as i32 + p.width as i32);
        max_y = max_y.max(g.y - p.top as i32 + p.height as i32);
    }

    // Pill = text bbox + padding; the rounded-rect background is drawn into
    // the same scratch (zero extra GPU work).
    let pad = (12.0 * scale).round() as i32;
    let width = (max_x - min_x + 2 * pad).max(1) as u32;
    let height = (max_y - min_y + 2 * pad).max(1) as u32;
    let mut rgba = vec![0u8; (width * height * 4) as usize];

    // Rounded-rect fill (straight alpha): dark translucent pill.
    let radius = height as f32 / 2.0;
    let hw = width as f32 / 2.0;
    let hh = height as f32 / 2.0;
    for y in 0..height {
        for x in 0..width {
            let dx = ((x as f32 + 0.5 - hw).abs().max(0.0)) - (hw - radius);
            let dy = ((y as f32 + 0.5 - hh).abs().max(0.0)) - (hh - radius);
            if dx * dx + dy * dy <= radius * radius {
                let i = ((y * width + x) * 4) as usize;
                rgba[i] = 22;
                rgba[i + 1] = 22;
                rgba[i + 2] = 26;
                rgba[i + 3] = 210;
            }
        }
    }

    // Blit glyphs (white, straight alpha, source-over) on top.
    let n_glyphs = glyphs.len();
    for g in &glyphs {
        let image = swash_cache
            .get_image(&mut font_system, g.cache_key)
            .as_ref()
            .expect("glyph rasterized");
        let p = &image.placement;
        for off_y in 0..p.height as i32 {
            for off_x in 0..p.width as i32 {
                let gx = g.x + p.left as i32 + off_x;
                let gy = g.y - p.top as i32 + off_y;
                let sx = (gx - min_x + pad) as u32;
                let sy = (gy - min_y + pad) as u32;
                if sx >= width || sy >= height {
                    continue;
                }
                let src_i = (off_y as u32 * p.width + off_x as u32) as usize;
                let (r, g_, b, a) = match image.content {
                    // alpha mask → white glyph
                    SwashContent::Mask => (255u8, 255u8, 255u8, image.data[src_i]),
                    // color glyph (emoji): swash gives premultiplied RGBA —
                    // unpremultiply so the texture stays straight-alpha.
                    SwashContent::Color => {
                        let i4 = src_i * 4;
                        let (pr, pg, pb, pa) = (
                            image.data[i4],
                            image.data[i4 + 1],
                            image.data[i4 + 2],
                            image.data[i4 + 3],
                        );
                        if pa == 0 {
                            (0, 0, 0, 0)
                        } else {
                            (
                                (pr as u16 * 255 / pa as u16) as u8,
                                (pg as u16 * 255 / pa as u16) as u8,
                                (pb as u16 * 255 / pa as u16) as u8,
                                pa,
                            )
                        }
                    }
                    _ => continue,
                };
                if a == 0 {
                    continue;
                }
                // source-over with straight alpha
                let di = ((sy * width + sx) * 4) as usize;
                let sa = a as u32;
                let da = rgba[di + 3] as u32;
                let out_a = sa + da * (255 - sa) / 255;
                if out_a == 0 {
                    continue;
                }
                for (c, s) in [(di, r), (di + 1, g_), (di + 2, b)] {
                    let v = (s as u32 * sa + rgba[c] as u32 * da * (255 - sa) / 255) / out_a;
                    rgba[c] = v.min(255) as u8;
                }
                rgba[di + 3] = out_a.min(255) as u8;
            }
        }
    }

    PillScratch {
        rgba,
        width,
        height,
        glyphs: n_glyphs,
    }
}

// ---------------------------------------------------------------------------
// wgpu state
// ---------------------------------------------------------------------------

struct Gpu {
    _instance: wgpu::Instance,
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>, // owns an Arc<Window> handle
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    uniform_buf: wgpu::Buffer,
    quad_stride: u64,
    bind_sprite: wgpu::BindGroup,
    bind_pill: wgpu::BindGroup,
    pill_w: u32,
    pill_h: u32,
}

fn upload_rgba_texture(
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

fn init_gpu(window: Arc<Window>) -> Gpu {
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    // `Arc<Window>` satisfies the raw-window-handle traits (rwh 0.6 blanket
    // impls) → a 'static surface that keeps the window alive alongside our
    // own Arc handle.
    let size = window.inner_size(); // initial physical size of the swapchain
    let surface = instance
        .create_surface(window)
        .expect("create surface");

    let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
        // A desktop pet is the definition of a low-power workload; on Apple
        // Silicon this selects the integrated GPU.
        power_preference: wgpu::PowerPreference::LowPower,
        compatible_surface: Some(&surface),
        force_fallback_adapter: false,
        apply_limit_buckets: true,
    }))
    .expect("request adapter");
    let info = adapter.get_info();
    eprintln!("GPU adapter {:?} backend={:?}", info.name, info.backend);

    let (device, queue) = pollster::block_on(adapter.request_device(&wgpu::DeviceDescriptor {
        label: Some("spike"),
        required_features: wgpu::Features::empty(),
        required_limits: wgpu::Limits::default(),
        experimental_features: wgpu::ExperimentalFeatures::default(),
        memory_hints: wgpu::MemoryHints::Performance,
        trace: wgpu::Trace::Off,
    }))
    .expect("request device");

    let surface_caps = surface.get_capabilities(&adapter);
    // --- alpha-mode negotiation (spike finding: which mode macOS grants) ---
    let alpha_mode = if surface_caps
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
    {
        wgpu::CompositeAlphaMode::PreMultiplied
    } else if surface_caps
        .alpha_modes
        .contains(&wgpu::CompositeAlphaMode::PostMultiplied)
    {
        wgpu::CompositeAlphaMode::PostMultiplied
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
    eprintln!(
        "ALPHA mode={alpha_mode:?} supported={:?}",
        surface_caps.alpha_modes
    );

    let format = if surface_caps.formats.contains(&wgpu::TextureFormat::Bgra8Unorm) {
        wgpu::TextureFormat::Bgra8Unorm
    } else {
        surface_caps.formats.first().copied().expect("surface format")
    };
    eprintln!("SURFACE format={format:?} present=Fifo");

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

    // --- atlas texture (decoded and uploaded ONCE) ---
    let atlas_bytes = include_bytes!("../assets/default-pet-spritesheet.webp");
    let img = image::load_from_memory(atlas_bytes)
        .expect("decode atlas")
        .to_rgba8();
    assert_eq!((img.width(), img.height()), (ATLAS_W, ATLAS_H), "atlas size");
    let atlas_view = upload_rgba_texture(
        &device,
        &queue,
        "atlas",
        img.as_raw(),
        ATLAS_W,
        ATLAS_H,
    );
    eprintln!("TEX uploaded {ATLAS_W}x{ATLAS_H} once=1");

    // --- pill text texture (rasterized once, uploaded once) ---
    let pill = rasterize_pill("Working", screen_scale_factor() as f32);
    eprintln!(
        "TEXT glyphs={} atlas_kb={}",
        pill.glyphs,
        pill.width * pill.height * 4 / 1024
    );
    let pill_view = upload_rgba_texture(
        &device,
        &queue,
        "pill",
        &pill.rgba,
        pill.width,
        pill.height,
    );

    // --- pipeline ---
    let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("quad"),
        source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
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
        bind_group_layouts: &[Some(&bgl)],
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
            // STRAIGHT-alpha convention: standard blending over a transparent
            // clear. See the shader comment for the premultiplied follow-up.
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

    // Uniform slots: [0]=sprite, [1]=pill. Each slot is padded to the
    // device's min_uniform_buffer_offset_alignment (256 on Metal) — a 48-byte
    // stride would violate the limit (wgpu validation error, macOS/Metal).
    let quad_stride: u64 = (device.limits().min_uniform_buffer_offset_alignment as u64)
        .max(std::mem::size_of::<QuadUniform>() as u64);
    let uniform_buf = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("quads"),
        size: 2 * quad_stride,
        usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mk_bind = |offset: u64, view: &wgpu::TextureView| {
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("quad"),
            layout: &bgl,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &uniform_buf,
                        offset,
                        size: std::num::NonZero::new(std::mem::size_of::<QuadUniform>() as u64),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 2,
                    resource: wgpu::BindingResource::TextureView(view),
                },
            ],
        })
    };
    let bind_sprite = mk_bind(0, &atlas_view);
    let bind_pill = mk_bind(quad_stride, &pill_view);

    Gpu {
        _instance: instance,
        device,
        queue,
        surface,
        config,
        pipeline,
        uniform_buf,
        quad_stride,
        bind_sprite,
        bind_pill,
        pill_w: pill.width,
        pill_h: pill.height,
    }
}

struct App {
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    opts: EnvOpts,
    proxy: EventLoopProxy<Wake>,
    start: Instant,
    paints: Arc<AtomicU64>,
    ready: Arc<AtomicBool>,
    timer_started: bool,
}

impl App {
    fn summary(&self) {
        let uptime = self.start.elapsed();
        let paints = self.paints.load(Ordering::SeqCst);
        eprintln!(
            "SUMMARY paints={paints} uptime_ms={} fps_eff={:.2}",
            uptime.as_millis(),
            paints as f64 / uptime.as_secs_f64().max(f64::EPSILON),
        );
    }

    fn render(&mut self) {
        let Some(window) = &self.window else { return };
        let Some(gpu) = &mut self.gpu else { return };

        // Resize handling: window is not resizable in this spike, but the OS
        // can still change the backing store (display change, first layout).
        let size = window.inner_size();
        if size.width != gpu.config.width || size.height != gpu.config.height {
            gpu.config.width = size.width;
            gpu.config.height = size.height;
            gpu.surface.configure(&gpu.device, &gpu.config);
            eprintln!("RESIZE {}x{}", size.width, size.height);
        }

        let elapsed_ms = self.start.elapsed().as_secs_f64() * 1000.0;
        let col: u32 = if self.opts.pause {
            0
        } else {
            ((elapsed_ms % RUN_TOTAL_MS) / FRAME_MS).floor() as u32
        };

        let (sw, sh) = (gpu.config.width as f32, gpu.config.height as f32);
        let scale = window.scale_factor() as f32;

        // Sprite: 192x208 LOGICAL (scale 1.0), bottom-center → physical px.
        let sprite = QuadUniform {
            dest: [
                (WINDOW_W - CELL_W) / 2.0 * scale,
                (WINDOW_H - CELL_H) * scale,
                CELL_W * scale,
                CELL_H * scale,
            ],
            uv: [
                col as f32 * CELL_W / ATLAS_W as f32,
                RUN_ROW as f32 * CELL_H / ATLAS_H as f32,
                (col + 1) as f32 * CELL_W / ATLAS_W as f32,
                (RUN_ROW + 1) as f32 * CELL_H / ATLAS_H as f32,
            ],
            misc: [sw, sh, 0.0, 0.0],
        };

        // Pill: physical-size texture, centered above the sprite.
        let pill = QuadUniform {
            dest: [
                (WINDOW_W * scale - gpu.pill_w as f32) / 2.0,
                (WINDOW_H - CELL_H) * scale - gpu.pill_h as f32 - 12.0 * scale,
                gpu.pill_w as f32,
                gpu.pill_h as f32,
            ],
            uv: [0.0, 0.0, 1.0, 1.0],
            misc: [sw, sh, 0.0, 0.0],
        };

        gpu.queue
            .write_buffer(&gpu.uniform_buf, 0, bytemuck::bytes_of(&sprite));
        gpu.queue.write_buffer(
            &gpu.uniform_buf,
            gpu.quad_stride,
            bytemuck::bytes_of(&pill),
        );

        let frame = match gpu.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t) => t,
            wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            other => {
                // Skipped present — do NOT count as a paint.
                eprintln!("PAINT skipped surface_error={other:?}");
                return;
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut encoder = gpu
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
            pass.set_pipeline(&gpu.pipeline);
            pass.set_bind_group(0, &gpu.bind_sprite, &[]);
            pass.draw(0..6, 0..1);
            if !self.opts.nopill {
                pass.set_bind_group(0, &gpu.bind_pill, &[]);
                pass.draw(0..6, 0..1);
            }
        }
        gpu.queue.submit([encoder.finish()]);
        gpu.queue.present(frame);

        self.paints.fetch_add(1, Ordering::SeqCst);
        eprintln!(
            "PAINT {} t={:.1} col={} pill={}",
            self.paints.load(Ordering::SeqCst),
            elapsed_ms,
            col,
            !self.opts.nopill as u8
        );
        if !self.ready.swap(true, Ordering::SeqCst) {
            eprintln!("READY");
        }
    }
}

impl ApplicationHandler<Wake> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // The non-deprecated place to create windows in winit 0.30.13.
        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("fastpets-spike-winit-wgpu")
                        .with_inner_size(LogicalSize::new(WINDOW_W, WINDOW_H))
                        // Park bottom-left-ish (screen is 1512x982 logical),
                        // clear of the Dock, away from the resting mouse
                        // cursor (pets sit near an edge; keeps idle
                        // measurements clean).
                        .with_position(winit::dpi::Position::Logical(
                            winit::dpi::LogicalPosition::new(
                                16.0 + std::env::var("SPIKE_X")
                                    .ok()
                                    .and_then(|v| v.parse::<f64>().ok())
                                    .unwrap_or(0.0),
                                982.0 - f64::from(WINDOW_H) - 160.0,
                            ),
                        ))
                        .with_transparent(true)
                        .with_decorations(false)
                        .with_window_level(WindowLevel::AlwaysOnTop)
                        .with_active(false) // do not focus/activate on show
                        .with_resizable(false),
                )
                .expect("window"),
        );
        let size = window.inner_size();
        eprintln!(
            "WINDOW level=AlwaysOnTop transparent=true active=false inner={}x{} scale={}",
            size.width, size.height, window.scale_factor()
        );

        let gpu = init_gpu(Arc::clone(&window));

        if !self.timer_started {
            self.timer_started = true;
            let proxy = self.proxy.clone();
            let paused = self.opts.pause;
            let deadline = self.opts.seconds.map(Duration::from_secs);
            let paints = Arc::clone(&self.paints);
            let start = self.start;
            std::thread::Builder::new()
                .name("spike-timer".into())
                .spawn(move || timer_thread(proxy, start, paused, deadline, paints))
                .expect("timer thread");
        }

        self.window = Some(window);
        self.gpu = Some(gpu);
    }

    fn window_event(
        &mut self,
        _event_loop: &ActiveEventLoop,
        _window_id: winit::window::WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::RedrawRequested => {
                self.render();
            }
            WindowEvent::Resized(_) => {
                // reconfigure lazily at the next redraw
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::CloseRequested => {
                self.summary();
                std::process::exit(0);
            }
            _ => {}
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: Wake) {
        match event {
            Wake::Frame => {
                // The ONLY animation-driven redraw request in the app.
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            Wake::Exit => {
                self.summary();
                event_loop.exit();
            }
        }
    }
}

/// Computes the next sprite-frame boundary / stats second / exit deadline on a
/// dedicated thread and wakes the event loop through the proxy (`send_event`
/// is thread-safe by design — that is what `EventLoopProxy` is for). The event
/// loop stays in `ControlFlow::Wait`; wakes happen only at sprite cadence
/// (~7.3/s), 1 Hz for stats, and once at the SPIKE_SECONDS deadline.
/// Frame boundaries are computed from the shared start instant, so the cadence
/// does not drift.
fn timer_thread(
    proxy: EventLoopProxy<Wake>,
    start: Instant,
    paused: bool,
    deadline: Option<Duration>,
    paints: Arc<AtomicU64>,
) {
    let mut next_frame: u64 = 1;
    let mut next_stat: u64 = 1;
    loop {
        let now = start.elapsed();

        if now.as_secs() >= next_stat {
            eprintln!(
                "STATS t={} paints={}",
                next_stat,
                paints.load(Ordering::SeqCst)
            );
            next_stat += 1;
        }

        if !paused {
            let t_frame = Duration::from_secs_f64(next_frame as f64 * FRAME_MS / 1000.0);
            if now >= t_frame {
                let _ = proxy.send_event(Wake::Frame);
                next_frame += 1;
            }
        }

        if let Some(d) = deadline {
            if now >= d {
                let _ = proxy.send_event(Wake::Exit);
                return;
            }
        }

        // Sleep until the next interesting instant.
        let mut next = deadline.unwrap_or(Duration::MAX);
        if !paused {
            next = next.min(Duration::from_secs_f64(next_frame as f64 * FRAME_MS / 1000.0));
        }
        next = next.min(Duration::from_secs(next_stat));
        let sleep = next.saturating_sub(start.elapsed()).max(Duration::from_millis(1));
        std::thread::sleep(sleep);
    }
}

fn main() {
    // Accessory policy FIRST, before any NSApplication/event-loop work.
    #[cfg(target_os = "macos")]
    macos_set_accessory_policy();

    eprintln!(
        "SPIKE {STACK} start stack={STACK} size={}x{} scale-factor={}",
        WINDOW_W as u32,
        WINDOW_H as u32,
        screen_scale_factor()
    );
    let opts = read_env(STACK);

    let event_loop = EventLoop::<Wake>::with_user_event()
        // **SPIKE FINDING (macOS accessory policy):** winit 0.30 forces
        // `setActivationPolicy(Regular)` in applicationDidFinishLaunching for
        // non-bundled binaries unless a policy is explicitly configured here
        // — a policy set early in main() is overridden. This builder call is
        // the supported way; the early objc2 call in main() stays as a
        // pre-launch belt-and-braces (e.g. it already applies during
        // window/GPU setup).
        .with_activation_policy(ActivationPolicy::Accessory)
        .build()
        .expect("event loop");
    let proxy = event_loop.create_proxy();

    let mut app = App {
        window: None,
        gpu: None,
        opts,
        proxy,
        start: Instant::now(),
        paints: Arc::new(AtomicU64::new(0)),
        ready: Arc::new(AtomicBool::new(false)),
        timer_started: false,
    };

    event_loop.run_app(&mut app).expect("event loop run");
    // Clean exit (Wake::Exit) lands here; the process exits with code 0.
}
