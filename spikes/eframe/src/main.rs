//! fastpets plan-02 spike A — rendering-stack candidate: **eframe/egui** (default renderer).
//!
//! NOTE (spike finding): since eframe 0.35 the DEFAULT renderer is **wgpu**
//! (`glow` is opt-in behind a feature flag) — so this spike runs
//! eframe+egui-wgpu out of the box; transparency works with it (window
//! composited over the desktop, clear alpha 0).
//!
//! What this spike proves (see `plans/02-render-stack-spike-plan.md`):
//! - transparent, borderless, always-on-top, non-activating (accessory) window on macOS
//! - on-demand repaints ONLY (`request_repaint_after` at the sprite frame cadence)
//! - atlas UV sub-rect drawing via `Painter::image` (the one egui API risk)
//! - "Working" status pill above the sprite (free with egui)
//!
//! Measurement log goes to stderr, one line per event:
//! `SPIKE start`, `POLICY`, `TEX uploaded`, `READY`, `PAINT <seq> ...`,
//! `STATS t=<s> paints=<n>`, `SUMMARY paints=<n> uptime_ms=<ms> fps_eff=<f>`.
//!
//! Env vars (read once at startup): SPIKE_PAUSE, SPIKE_NOPILL, SPIKE_SECONDS.

use std::time::{Duration, Instant};

use eframe::egui::{self, Align2, Color32, Id, Pos2, Rect, Vec2};

// ---- openpets V2 atlas layout: 1536x2288, 8 cols x 11 rows of 192x208 cells ----
const ATLAS_W: f32 = 1536.0;
const ATLAS_H: f32 = 2288.0;
const CELL_W: f32 = 192.0;
const CELL_H: f32 = 208.0;
/// `running` sprite state: row 7, 6 frames, 820 ms loop (openpets state table).
const RUN_ROW: u32 = 7;
const RUN_FRAMES: u32 = 6;
const RUN_TOTAL_MS: f64 = 820.0;
/// 820/6 ≈ 136.67 ms per frame → ~7.3 fps.
const FRAME_MS: f64 = RUN_TOTAL_MS / RUN_FRAMES as f64;

/// **SPIKE FINDING (egui repaint semantics):** egui unconditionally shaves
/// `input.predicted_dt` (a constant `1/60 s` on eframe — nothing updates it)
/// off every `ctx.request_repaint_after(d)` to "wake up in time for vsync".
/// For a ~137 ms sprite cadence that meant: wake 16.7 ms early → see a
/// ~16.7 ms remainder → effective delay 0 → vsync-chained repaints until the
/// real boundary (~5× the expected paint rate, measured 35 fps_eff). Adding
/// the constant back restores exact-boundary wakes (measured ≈ 7.3/s).
const EGUI_PREDICTED_DT_S: f64 = 1.0 / 60.0;

const WINDOW_W: f32 = 400.0;
const WINDOW_H: f32 = 420.0;
const STACK: &str = "eframe";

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
/// activate on show). MUST run on the main thread before any window / event
/// loop is created — winit's event loop only sets an activation policy if
/// explicitly configured, so a policy set here survives eframe startup.
#[cfg(target_os = "macos")]
fn macos_set_accessory_policy() {
    use objc2::MainThreadMarker;
    use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};

    let mtm = MainThreadMarker::new().expect("must run on the main thread");
    // `sharedApplication(mtm)` is safe: the MainThreadMarker is the proof we
    // are on the main thread; the call is idempotent (winit gets the same
    // shared instance later).
    let app = NSApplication::sharedApplication(mtm);
    let ok = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
    eprintln!("POLICY accessory set={ok}");
}

/// Retina backing scale factor of the main display (logged at startup so the
/// start line does not depend on the window existing yet).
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

fn main() -> eframe::Result<()> {
    // Accessory policy FIRST, before any NSApplication/event-loop work.
    #[cfg(target_os = "macos")]
    macos_set_accessory_policy();

    eprintln!(
        "SPIKE {STACK} start stack={STACK} size={}x{} scale-factor={}",
        WINDOW_W as u32, WINDOW_H as u32, screen_scale_factor()
    );
    let opts = read_env(STACK);

    let viewport = egui::ViewportBuilder::default()
        .with_inner_size([WINDOW_W, WINDOW_H])
        // Park the window bottom-left-ish (screen is 1512x982 logical), clear
        // of the Dock: pets sit near a screen edge, and it keeps the resting
        // mouse cursor OFF the window so paused-mode paint counts are not
        // polluted by egui's repaint-on-hover-input behavior.
        .with_position([
            16.0 + std::env::var("SPIKE_X").ok().and_then(|v| v.parse::<f32>().ok()).unwrap_or(0.0),
            982.0 - WINDOW_H - 160.0,
        ])
        .with_transparent(true)
        .with_decorations(false)
        .with_window_level(egui::WindowLevel::AlwaysOnTop)
        .with_active(false) // do not focus/activate on show
        .with_resizable(false);

    let native_options = eframe::NativeOptions {
        viewport,
        ..Default::default()
    };

    eframe::run_native(
        "fastpets-spike-eframe",
        native_options,
        Box::new(|cc| {
            // Transparency path evidence: eframe ≥0.35 defaults to the WGPU
            // renderer (glow became opt-in). So this spike runs
            // eframe+egui-wgpu out of the box. Transparent window + clear
            // alpha 0 works on the default — nothing needed switching.
            let wgpu_renderer = cc.wgpu_render_state.is_some();
            eprintln!("RENDERER eframe-wgpu={wgpu_renderer} glow={} transparent=true", !wgpu_renderer);

            // Decode the atlas once, upload as an egui texture ONCE.
            let atlas_bytes = include_bytes!("../assets/default-pet-spritesheet.webp");
            let img = image::load_from_memory(atlas_bytes)?.to_rgba8();
            assert_eq!((img.width(), img.height()), (1536, 2288), "unexpected atlas size");
            let size = [img.width() as usize, img.height() as usize];
            // NOTE: egui API gotcha — `from_rgba_unmultiplied` takes the
            // straight-alpha RGBA bytes from `image` and premultiplies
            // internally; no manual conversion needed.
            let color_image = egui::ColorImage::from_rgba_unmultiplied(size, img.as_raw());
            let tex = cc
                .egui_ctx
                .load_texture("atlas", color_image, egui::TextureOptions::LINEAR);
            eprintln!("TEX uploaded {}x{} once=1", size[0], size[1]);

            Ok(Box::new(App {
                tex,
                opts,
                start: Instant::now(),
                paints: 0,
                next_stats: 1,
                ready: false,
                policy_fixed: false,
            }))
        }),
    )
}

struct App {
    tex: egui::TextureHandle,
    opts: EnvOpts,
    start: Instant,
    paints: u64,
    next_stats: u64,
    ready: bool,
    policy_fixed: bool,
}

impl App {
    fn summary(&self) -> ! {
        let uptime = self.start.elapsed();
        eprintln!(
            "SUMMARY paints={} uptime_ms={} fps_eff={:.2}",
            self.paints,
            uptime.as_millis(),
            self.paints as f64 / uptime.as_secs_f64().max(f64::EPSILON),
        );
        std::process::exit(0);
    }
}

impl eframe::App for App {
    /// Fully transparent clear: the sprite composites over the desktop.
    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        [0.0, 0.0, 0.0, 0.0]
    }

    fn ui(&mut self, ui: &mut egui::Ui, _frame: &mut eframe::Frame) {
        // **SPIKE FINDING (macOS accessory policy on the eframe path):**
        // winit (created internally by eframe) forces
        // `setActivationPolicy(Regular)` in applicationDidFinishLaunching for
        // non-bundled binaries, overriding the early call in main(). This
        // pass runs AFTER that, so re-set Accessory once — it sticks for the
        // rest of the process. Cost: the app is briefly Regular between
        // launch and the first frame (~100 ms); plan 06 must avoid that
        // (bundled app + LSUIElement, or a patched winit builder).
        #[cfg(target_os = "macos")]
        if !self.policy_fixed {
            self.policy_fixed = true;
            macos_set_accessory_policy(); // logs POLICY accessory set=<bool>
        }

        let ctx = ui.ctx().clone();
        let elapsed = self.start.elapsed();
        let elapsed_ms = elapsed.as_secs_f64() * 1000.0;

        // STATS from the paint path (no extra threads), once per second.
        while elapsed.as_secs() >= self.next_stats {
            eprintln!("STATS t={} paints={}", self.next_stats, self.paints);
            self.next_stats += 1;
        }

        // Clean self-exit (checked here because nothing else may wake us).
        if let Some(secs) = self.opts.seconds {
            if elapsed >= Duration::from_secs(secs) {
                self.summary();
            }
        }

        // Current sprite cell: paused → always frame 0.
        let col: u32 = if self.opts.pause {
            0
        } else {
            ((elapsed_ms % RUN_TOTAL_MS) / FRAME_MS).floor() as u32
        };

        // Sprite: 192x208 at scale 1.0, bottom-center of the window.
        let screen = ctx.viewport_rect();
        let sprite = Rect::from_min_size(
            Pos2::new(screen.center().x - CELL_W / 2.0, screen.bottom() - CELL_H),
            Vec2::new(CELL_W, CELL_H),
        );
        // UV sub-rect for the current cell (row 7, column `col`).
        // egui UV semantics: (0,0) = top-left of the texture, v grows downward
        // — same orientation as the decoded RGBA rows, so no v-flip needed.
        let uv = Rect::from_min_max(
            Pos2::new(
                col as f32 * CELL_W / ATLAS_W,
                RUN_ROW as f32 * CELL_H / ATLAS_H,
            ),
            Pos2::new(
                (col + 1) as f32 * CELL_W / ATLAS_W,
                (RUN_ROW + 1) as f32 * CELL_H / ATLAS_H,
            ),
        );
        ui.painter().image(self.tex.id(), sprite, uv, Color32::WHITE);

        // "Working" pill above the sprite.
        if !self.opts.nopill {
            // `fade_in(false)`: egui Areas fade in over ~250 ms by default,
            // calling plain `request_repaint()` every vsync until done —
            // a hidden repaint source this spike must not have.
            egui::Area::new(Id::new("pill"))
                .fade_in(false)
                .anchor(Align2::CENTER_TOP, Vec2::new(0.0, screen.height() - CELL_H - 52.0))
                .order(egui::Order::Foreground)
                .show(&ctx, |ui| {
                    egui::Frame::group(ui.style())
                        .inner_margin(egui::Margin::symmetric(10, 3))
                        .corner_radius(16.0)
                        .fill(Color32::from_black_alpha(200))
                        .show(ui, |ui| {
                            ui.strong("Working");
                        });
                });
        }

        // ---- Scheduling: the ONLY repaint requests in this app ----
        // The extra EGUI_PREDICTED_DT_S compensates egui's internal
        // `delay.saturating_sub(predicted_dt)` — see the const's doc comment.
        let request_after = |d: Duration| {
            ctx.request_repaint_after(d + Duration::from_secs_f64(EGUI_PREDICTED_DT_S));
        };

        if self.opts.pause {
            // True idle floor: no animation repaints at all. The single
            // far-future repaint below exists only so the SPIKE_SECONDS exit
            // check can run (a 60 s perf capture sees at most one extra
            // present, at the very end of the window).
            if let Some(secs) = self.opts.seconds {
                let remaining = Duration::from_secs(secs).saturating_sub(elapsed);
                if !remaining.is_zero() {
                    request_after(remaining);
                }
            }
        } else {
            // ms until the next 820/6 frame boundary (saturating, min 1 ms).
            let rem_ms = FRAME_MS - (elapsed_ms % FRAME_MS);
            request_after(Duration::from_secs_f64((rem_ms / 1000.0).max(0.001)));
        }

        // This pass will be presented right after `ui` returns.
        self.paints += 1;
        eprintln!(
            "PAINT {} t={:.1} col={} pill={}",
            self.paints,
            elapsed_ms,
            col,
            !self.opts.nopill as u8
        );
        if !self.ready {
            self.ready = true;
            eprintln!("READY");
        }
    }
}
