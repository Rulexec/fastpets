//! The windowing layer: winit 0.30 event loop + wgpu frame loop with the
//! plan-02 spike's timer-thread/`EventLoopProxy` pattern.
//!
//! Repaint discipline (the whole point): NO continuous rendering. The
//! timer thread sleeps until the next repaint boundary (from
//! [`crate::schedule`]) and wakes the loop with
//! [`RenderEvent::Wake`]; the only other redraw sources are window
//! events (resize/move/scale change/focus) and the 05 `Wake` callback
//! (TCP `apply` → immediate repaint, one frame of latency). After every
//! paint the next boundary is recomputed from the FRESH snapshot.
//!
//! The window: transparent, borderless, always-on-top, non-activating,
//! fixed-size; macOS accessory activation policy (no Dock icon, no menu
//! bar) — winit forces Regular for non-bundled binaries unless the
//! policy is set on the event-loop builder (spike finding 2).

use std::sync::Arc;
use std::sync::{Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use winit::application::ApplicationHandler;
use winit::dpi::{LogicalPosition, LogicalSize, Position};
use winit::event::{ElementState, MouseButton, WindowEvent};
use winit::event_loop::{ActiveEventLoop, EventLoop, EventLoopProxy};
use winit::window::{Window, WindowLevel};

use crate::caffeinate::{Caffeinate, condition};
use crate::clickchain::ClickChain;
use crate::gpu::{Gpu, QuadUniform, init_gpu};
use crate::hittest::{self, HitLayout};
use crate::logs_model::LogSource;
use crate::logs_window::LogsWindow;
use crate::placement::{
    MonitorRect, anchor_from_window_rect, choose_monitor, clamp_into_monitor, default_anchor,
    window_rect_from_anchor,
};
use crate::platform;
use crate::schedule::next_repaint_ms;
use crate::status_item::StatusMenu;
use crate::text::{CosmicMeasurer, TextEngine};
use crate::ui::rasterize_ui;
use crate::view::{
    BUBBLE_FONT_PX, Color32, Measurers, PILL_FONT_PX, PetLayout, PillClass, ViewOpts, pet_layout,
    window_size as logical_window_size,
};
use crate::{RenderEvent, WindowOpts, WindowOutcome};

/// Debounce window for anchor persistence after window moves (ms).
const PERSIST_DEBOUNCE_MS: u64 = 500;

/// Cursor-probe cadence for the plan-08 click-through watchdog (ms) —
/// OpenPets' number, kept from its Space-switch/display-sleep lessons.
/// Only armed when click-through is enabled.
const PROBE_INTERVAL_MS: u64 = 750;

/// Whether per-paint logging is on (`FASTPETS_PAINT_LOG=1`; keeps the
/// default output quiet while giving plan-06 verification its frame
/// counter).
pub fn paint_log_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("FASTPETS_PAINT_LOG")
            .map(|value| value == "1")
            .unwrap_or(false)
    })
}

/// Milliseconds since the Unix epoch (the render crate's clock —
/// `fastpets-state` stays time-free).
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| elapsed.as_millis() as u64)
        .unwrap_or(0)
}

// ---------------------------------------------------------------------------
// Timer thread: repaint boundaries, debounced persists, 1 Hz stats
// ---------------------------------------------------------------------------

struct TimerState {
    next_wake: Option<Instant>,
    next_stats: Instant,
    next_probe: Option<Instant>,
    seconds: u64,
    pending_persist: Option<((f32, f32), Instant)>,
    stop: bool,
}

struct TimerShared {
    state: Mutex<TimerState>,
    cv: Condvar,
}

impl TimerShared {
    /// `probe`: arm the 750 ms cursor probe (plan 08, click-through
    /// mode only — otherwise the timer keeps its pre-plan-08 wakeups).
    fn fresh(probe: bool) -> Self {
        Self {
            state: Mutex::new(TimerState {
                next_wake: None,
                next_stats: Instant::now() + Duration::from_secs(1),
                next_probe: probe
                    .then(|| Instant::now() + Duration::from_millis(PROBE_INTERVAL_MS)),
                seconds: 0,
                pending_persist: None,
                stop: false,
            }),
            cv: Condvar::new(),
        }
    }

    fn set_next_wake(&self, deadline: Instant) {
        let mut state = self.state.lock().expect("timer mutex");
        state.next_wake = Some(deadline);
        self.cv.notify_one();
    }

    fn schedule_persist(&self, anchor: (f32, f32)) {
        let mut state = self.state.lock().expect("timer mutex");
        let due = Instant::now() + Duration::from_millis(PERSIST_DEBOUNCE_MS);
        state.pending_persist = Some((anchor, due));
        self.cv.notify_one();
    }

    fn stop(&self) {
        let mut state = self.state.lock().expect("timer mutex");
        state.stop = true;
        self.cv.notify_one();
    }
}

/// Sleeps until the next repaint boundary / persist deadline / stats
/// second, waking the event loop through the proxy. `Stats` ticks never
/// redraw — they only give the paint log its per-second counter.
fn spawn_timer(proxy: EventLoopProxy<RenderEvent>, shared: Arc<TimerShared>) -> JoinHandle<()> {
    std::thread::Builder::new()
        .name("fastpets-timer".to_owned())
        .spawn(move || {
            let mut state = shared.state.lock().expect("timer mutex");
            loop {
                if state.stop {
                    return;
                }
                let now = Instant::now();
                if now >= state.next_stats {
                    state.seconds += 1;
                    state.next_stats = now + Duration::from_secs(1);
                    let _ = proxy.send_event(RenderEvent::Stats(state.seconds));
                }
                if let Some(next_probe) = state.next_probe
                    && now >= next_probe
                {
                    state.next_probe = Some(now + Duration::from_millis(PROBE_INTERVAL_MS));
                    let _ = proxy.send_event(RenderEvent::ProbeCursor);
                }
                if let Some((anchor, due)) = state.pending_persist
                    && now >= due
                {
                    state.pending_persist = None;
                    let _ = proxy.send_event(RenderEvent::Persist(anchor.0, anchor.1));
                }
                if let Some(deadline) = state.next_wake
                    && now >= deadline
                {
                    state.next_wake = None;
                    let _ = proxy.send_event(RenderEvent::Wake);
                }

                let wait_until = [
                    Some(state.next_stats),
                    state.next_probe,
                    state.pending_persist.map(|(_, due)| due),
                    state.next_wake,
                ]
                .into_iter()
                .flatten()
                .min();
                let timeout = wait_until.map_or(Duration::from_secs(3600), |until| {
                    until
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(1))
                });
                let (guard, _) = shared.cv.wait_timeout(state, timeout).expect("timer mutex");
                state = guard;
            }
        })
        .expect("spawn fastpets-timer")
}

// ---------------------------------------------------------------------------
// UI layer cache: re-rasterize only when the layout inputs change
// ---------------------------------------------------------------------------

#[derive(Clone, PartialEq, Debug)]
struct UiKey {
    /// Label, class, and the unread-log dot color (plan 12): a new dot
    /// re-rasterizes the UI layer once; more logs of the same kind do
    /// not change the key.
    pill: Option<(String, PillClass, Option<Color32>)>,
    bubble: Option<String>,
    scale_factor: f32,
    w: u32,
    h: u32,
}

impl UiKey {
    fn of(layout: &PetLayout, scale_factor: f32, w: u32, h: u32) -> Self {
        Self {
            pill: layout
                .pill
                .as_ref()
                .map(|pill| (pill.label.clone(), pill.class, pill.dot)),
            bubble: layout.bubble.as_ref().map(|bubble| bubble.lines.join("\n")),
            scale_factor,
            w,
            h,
        }
    }

    /// A fully empty UI (idle, no bubble): skip the quad entirely.
    fn is_empty(&self) -> bool {
        self.pill.is_none() && self.bubble.is_none()
    }
}

struct UiCache {
    key: UiKey,
    bind: wgpu::BindGroup,
    empty: bool,
}

// ---------------------------------------------------------------------------
// The application
// ---------------------------------------------------------------------------

struct App {
    opts: WindowOpts,
    handle: Arc<fastpets_state::PetHandle>,
    timer: Arc<TimerShared>,
    engine: TextEngine,
    window: Option<Arc<Window>>,
    gpu: Option<Gpu>,
    ui_cache: Option<UiCache>,
    sprite_bind: Option<wgpu::BindGroup>,
    /// The window's AppKit frame, shared with the global mouse monitor
    /// (plan 08; main-thread written, monitor-read).
    frame_cache: platform::FrameCache,
    /// The ink-relevant projection of the CURRENT layout, rebuilt once
    /// per repaint (plan 08) — what hit testing reads on cursor events.
    last_hit: Option<HitLayout>,
    /// The last known cursor, window-local logical (plan 08). Supplied
    /// by winit `CursorMoved` while interactive, the global monitor
    /// while click-through, and the 750 ms probe as watchdog.
    last_cursor: Option<(f32, f32)>,
    /// Mirrors `NSWindow.ignoresMouseEvents == false` (plan 08). Starts
    /// interactive; the first repaint evaluates the real state.
    interactive: bool,
    /// Primary button held (plan 08): a drag in progress must survive
    /// the cursor crossing transparent pixels.
    pressed: bool,
    paints: u64,
    started_at: Instant,
    closed: bool,
    /// Plan 09: the status-menu visibility toggle. While hidden the
    /// loop paints NOTHING and never arms the repaint timer (the only
    /// remaining wakes are the 1 Hz stats tick); the state machine
    /// keeps advancing over TCP and `status`/`shown` report the truth.
    hidden: bool,
    /// The status-bar menu (plan 09): real on macOS, no-op elsewhere.
    status_menu: StatusMenu,
    /// Plan 10: the caffeinate supervisor. One `caffeinate -ids` child
    /// while work is in progress (sessions mode: any running session;
    /// legacy: a work-like persistent reaction), 60 s grace, immediate
    /// stop on the toggle. Never paints, never adds a wake source — it
    /// only reads `Wake`/`Stats` events that exist (so it works while
    /// hidden too).
    caffeinate: Caffeinate,
    /// Plan 11: the double-click chain. Fed on press/release/move with
    /// the ink gate first (the same gate as dragging); a completed
    /// double click fires the `on_double_click` callback. Never
    /// repaints.
    clicks: ClickChain,
    /// The sprite bottom-center in logical points (persisted on move).
    last_anchor: (f32, f32),
    /// The event-loop proxy (plan 12): the logs window is created
    /// lazily at the first **Open logs**, which needs a proxy for its
    /// callbacks.
    proxy: EventLoopProxy<RenderEvent>,
    /// The service log store (plan 12): the `Wake` handler asks it
    /// whether a change is pending for a visible logs window.
    logs_source: Arc<dyn LogSource>,
    /// The logs window (plan 12), created at the first **Open logs**.
    /// AppKit-owned: it adds no wgpu work and no winit window.
    logs_window: Option<LogsWindow>,
}

impl App {
    fn view_opts(&self) -> ViewOpts {
        let (window_w, window_h) = logical_window_size(self.opts.scale);
        ViewOpts {
            scale: self.opts.scale,
            flip_x: self.opts.flip_x,
            window_w,
            window_h,
            reduced_motion: self.opts.reduced_motion,
            // Plan 12: one lock-free read per paint.
            unread_logs: (self.opts.unread_logs)(),
        }
    }

    /// The anchor for the window's current on-screen position.
    fn anchor_from_window(&self, window: &Window) -> Option<(f32, f32)> {
        let scale = window.scale_factor();
        let (w, h) = logical_window_size(self.opts.scale);
        let position = window.outer_position().ok()?;
        let logical: LogicalPosition<f64> = position.to_logical(scale);
        Some((
            (logical.x + f64::from(w) / 2.0) as f32,
            (logical.y + f64::from(h)) as f32,
        ))
    }

    // -----------------------------------------------------------------
    // Plan 08: opaque-pixel dragging / click-through
    // -----------------------------------------------------------------

    /// Whether per-pixel click-through is active at all: macOS (the
    /// platform glue) AND config. Off → exactly the pre-plan-08
    /// behavior: whole-rect drag, whole-rect blocking, no monitor.
    fn click_through_active(&self) -> bool {
        cfg!(target_os = "macos") && self.opts.click_through
    }

    /// Whether the current cursor is over grabbable ink. Fails OPEN
    /// (`true`) when the hit test cannot answer (no layout yet, no
    /// cursor sample): a press must never be dropped by ignorance.
    fn cursor_is_ink(&self) -> bool {
        match (self.last_hit, self.last_cursor) {
            (Some(hit), Some((x, y))) => hittest::point_is_ink(&self.opts.atlas, &hit, x, y),
            _ => true,
        }
    }

    /// Recompute interactive-vs-click-through from the CURRENT layout
    /// and cursor, applying the flip only on state transitions. Called
    /// from every cursor source (monitor, winit moves, probe), after
    /// every repaint (animation may move ink under a stationary
    /// cursor), and on press/release. Never redraws.
    fn evaluate_click_through(&mut self) {
        if !self.click_through_active() {
            return;
        }
        let want_interactive = if self.pressed {
            true
        } else {
            match (self.last_hit, self.last_cursor) {
                (Some(hit), Some((x, y))) => hittest::point_is_ink(&self.opts.atlas, &hit, x, y),
                // No layout yet (pre-first-render) or no cursor sample
                // ever: stay click-through — the global monitor or the
                // 750 ms probe supplies the cursor on the first move.
                _ => false,
            }
        };
        self.apply_interactive(want_interactive);
    }

    /// Apply the desired interactivity, calling AppKit only on
    /// transitions (never per mouse move).
    fn apply_interactive(&mut self, want: bool) {
        if want == self.interactive {
            return;
        }
        let Some(window) = &self.window else { return };
        platform::set_ignores_mouse_events(window, !want);
        self.interactive = want;
        tracing::debug!(interactive = want, "click-through state");
    }

    /// Plan 10: the caffeinate condition from the CURRENT state — the
    /// lock-free snapshot for `sessions_mode`/`running_sessions`, the
    /// persistent reaction for legacy mode. Two reads can straddle an
    /// apply; the next `Wake` or tick heals it. Never repaints.
    fn caffeinate_condition(&self) -> bool {
        let snapshot = self.handle.load_snapshot();
        condition(
            snapshot.sessions_mode,
            snapshot.running_sessions,
            self.handle.persistent_reaction(),
        )
    }

    /// Feed the supervisor the current condition (plan 10). Called on
    /// every `Wake` (TCP applies, also while hidden, also no-ops) and
    /// after every `Stats` tick.
    fn eval_caffeinate(&mut self) {
        let cond = self.caffeinate_condition();
        self.caffeinate.on_condition(cond);
    }

    /// Plan 09: the status-menu show/hide toggle — the single writer
    /// for ALL visibility side effects: window order, click-through
    /// reset, state sync (`status`/`shown` turn truthful), and the
    /// menu label. Idempotent; `true` requests exactly one paint,
    /// `false` parks the repaint schedule (see [`Self::render`]).
    fn set_visible(&mut self, want: bool) {
        if want != self.hidden {
            return; // No-op: already in the requested state.
        }
        self.hidden = !want;
        // State first: server threads read `visible` from snapshots.
        self.handle.set_visible(now_ms(), want);
        if let Some(window) = &self.window {
            window.set_visible(want);
            if want {
                // Re-show: refresh the monitor's frame cache (the
                // pre-hide frame may be stale) and paint once — render
                // re-arms the schedule and rebuilds the hit layout.
                platform::refresh_frame(window, &self.frame_cache);
                window.request_redraw();
            } else if self.click_through_active() {
                // Hidden: force click-through and drop the cursor so a
                // re-shown window starts passive; the monitor/probe
                // re-arms interactivity once the cursor is known again.
                platform::set_ignores_mouse_events(window, true);
                self.interactive = false;
                self.last_cursor = None;
                self.pressed = false;
            }
        }
        self.status_menu.update(want);
        tracing::info!(
            "{}",
            if want {
                "pet shown (menu)"
            } else {
                "pet hidden (menu)"
            }
        );
    }

    /// One repaint: snapshot → layout → (maybe re-raster UI) → draw →
    /// schedule the next wake.
    fn render(&mut self) {
        // Plan 09: hidden → no paint, and crucially no `set_next_wake`
        // — the timer stays unarmed, so an invisible pet costs zero
        // repaint wakes. The next `SetVisible(true)` paints the
        // then-current state and re-arms the schedule.
        if self.hidden {
            return;
        }
        let Some(window) = self.window.clone() else {
            return;
        };

        // --- immutable phase: snapshot + layout ---
        let view_opts = self.view_opts();
        let pill_measurer = CosmicMeasurer::new(&self.engine, PILL_FONT_PX);
        let bubble_measurer = CosmicMeasurer::new(&self.engine, BUBBLE_FONT_PX);
        let measurers = Measurers {
            pill: &pill_measurer,
            bubble: &bubble_measurer,
        };
        let now = now_ms();
        // Plan 07: advance_and_snapshot also returns transition events;
        // the render loop does not log them (the bin's ticker does).
        let (snapshot, _) = self.handle.advance_and_snapshot(now);
        let deadline = self.handle.next_deadline_ms(now);
        let layout = pet_layout(
            &snapshot,
            now,
            &view_opts,
            self.opts.layout,
            &self.opts.ink_metrics,
            &measurers,
        );
        // Plan 08: the fresh layout feeds the hit test, and a repaint is
        // a re-evaluation trigger — animation (or a pet.say bubble) can
        // move ink under a stationary cursor.
        self.last_hit = Some(HitLayout::of(&layout));
        self.evaluate_click_through();
        let physical = window.inner_size();
        let scale_factor = window.scale_factor() as f32;

        // Next repaint comes from the CURRENT snapshot; armed even if the
        // draw below fails (a stuck schedule would freeze the pet).
        let next = next_repaint_ms(now, &snapshot, deadline, self.opts.reduced_motion);

        // --- mutable gpu phase ---
        let Some(gpu) = self.gpu.as_mut() else { return };
        if physical.width != gpu.config.width || physical.height != gpu.config.height {
            gpu.resize(physical.width, physical.height);
            tracing::info!(w = physical.width, h = physical.height, "surface resized");
        }
        let (surface_w, surface_h) = (gpu.config.width as f32, gpu.config.height as f32);

        // UI layer: re-rasterize + re-upload ONLY on key changes.
        let key = UiKey::of(&layout, scale_factor, physical.width, physical.height);
        let cache_valid = self.ui_cache.as_ref().is_some_and(|cache| cache.key == key);
        let ui_empty = if cache_valid {
            self.ui_cache
                .as_ref()
                .map(|cache| cache.empty)
                .unwrap_or(true)
        } else {
            let raster = rasterize_ui(
                &self.engine,
                &layout,
                physical.width,
                physical.height,
                scale_factor,
            );
            let view = crate::gpu::upload_rgba_texture(
                &gpu.device,
                &gpu.queue,
                "ui",
                &raster.rgba,
                raster.w,
                raster.h,
            );
            let bind = gpu.quad_bind_group(0, &view);
            tracing::debug!(
                pill = ?key.pill.as_ref().map(|(label, class, dot)| (label.as_str(), *class, *dot)),
                bubble = ?key.bubble.as_deref(),
                kb = raster.rgba.len() / 1024,
                "UI layer rasterized"
            );
            let empty = key.is_empty() && !crate::ui::debug_sprite_rect();
            self.ui_cache = Some(UiCache { key, bind, empty });
            empty
        };

        // Draw: bubble+pill (ui layer) back-to-front under the sprite.
        if !ui_empty {
            gpu.write_quad(
                0,
                &QuadUniform {
                    dest: [0.0, 0.0, surface_w, surface_h],
                    uv: [0.0, 0.0, 1.0, 1.0],
                    misc: [surface_w, surface_h, 0.0, 0.0],
                },
            );
        }
        let sprite_rect = layout.sprite.rect;
        gpu.write_quad(
            1,
            &QuadUniform {
                dest: [
                    sprite_rect.x * scale_factor,
                    sprite_rect.y * scale_factor,
                    sprite_rect.w * scale_factor,
                    sprite_rect.h * scale_factor,
                ],
                uv: [
                    layout.sprite.uv.u0,
                    layout.sprite.uv.v0,
                    layout.sprite.uv.u1,
                    layout.sprite.uv.v1,
                ],
                misc: [surface_w, surface_h, 0.0, 0.0],
            },
        );
        let sprite_bind = self.sprite_bind.clone().expect("sprite bind group exists");
        let mut quads: Vec<(wgpu::BindGroup, usize)> = Vec::with_capacity(2);
        if !ui_empty && let Some(cache) = &self.ui_cache {
            quads.push((cache.bind.clone(), 0));
        }
        quads.push((sprite_bind, 1));
        if let Err(err) = gpu.draw(&quads) {
            // Surface hiccup (minimized, display asleep): warn, but the
            // schedule above keeps the pet alive.
            tracing::warn!("{err}");
            self.timer
                .set_next_wake(Instant::now() + Duration::from_millis(u64::from(next)));
            return;
        }

        self.timer
            .set_next_wake(Instant::now() + Duration::from_millis(u64::from(next)));
        self.paints += 1;
        if paint_log_enabled() {
            tracing::debug!(
                n = self.paints,
                t = now,
                state = %snapshot.sprite_state,
                col = layout.sprite.cell_col,
                pill = snapshot.pill_label.unwrap_or("-"),
                bubble = u8::from(layout.bubble.is_some()),
                next_ms = next,
                "PAINT"
            );
        }
    }
}

impl ApplicationHandler<RenderEvent> for App {
    fn resumed(&mut self, event_loop: &ActiveEventLoop) {
        if self.window.is_some() {
            return;
        }
        // The non-deprecated place to create windows in winit 0.30.
        let (logical_w, logical_h) = logical_window_size(self.opts.scale);

        // Anchor: saved (clamped into a monitor) or the default.
        let monitors: Vec<MonitorRect> = event_loop
            .available_monitors()
            .map(|monitor| {
                let scale = monitor.scale_factor();
                let position: LogicalPosition<f64> = monitor.position().to_logical(scale);
                let size: LogicalSize<f64> = monitor.size().to_logical(scale);
                MonitorRect {
                    x: position.x as f32,
                    y: position.y as f32,
                    w: size.width as f32,
                    h: size.height as f32,
                }
            })
            .collect();
        let primary = monitors.first().copied().unwrap_or(MonitorRect {
            x: 0.0,
            y: 0.0,
            w: 1512.0,
            h: 982.0,
        });
        let anchor = self.opts.anchor.unwrap_or_else(|| default_anchor(primary));
        let mut rect = window_rect_from_anchor(anchor, logical_w, logical_h);
        if let Some(monitor) = choose_monitor(anchor, &monitors) {
            rect = clamp_into_monitor(rect, *monitor);
        }
        tracing::info!(
            anchor = ?anchor,
            window = ?(rect.x, rect.y, logical_w, logical_h),
            monitors = monitors.len(),
            "window placement"
        );
        self.last_anchor = anchor_from_window_rect(rect);

        let window = Arc::new(
            event_loop
                .create_window(
                    Window::default_attributes()
                        .with_title("fastpets")
                        .with_inner_size(LogicalSize::new(logical_w, logical_h))
                        .with_position(Position::Logical(LogicalPosition::new(
                            f64::from(rect.x),
                            f64::from(rect.y),
                        )))
                        .with_transparent(true)
                        .with_decorations(false)
                        .with_window_level(WindowLevel::AlwaysOnTop)
                        // Do not focus/activate on show — the window never
                        // takes keyboard focus.
                        .with_active(false)
                        .with_resizable(false),
                )
                .expect("create window"),
        );
        let size = window.inner_size();
        tracing::info!(
            inner = ?(size.width, size.height),
            scale = window.scale_factor(),
            "window created (transparent, no decorations, always-on-top, inactive)"
        );

        let gpu = init_gpu(Arc::clone(&window), &self.opts.atlas).expect("wgpu initialization");
        let sprite_bind = gpu.quad_bind_group(1, &gpu.atlas_view);
        self.sprite_bind = Some(sprite_bind);
        self.gpu = Some(gpu);
        self.window = Some(window);

        // Plan 08: seed the monitor's frame cache (the AppKit frame of
        // the just-created window).
        if let Some(window) = &self.window {
            platform::refresh_frame(window, &self.frame_cache);
        }

        // First paint immediately; render() arms the timer.
        self.window.as_ref().expect("just set").request_redraw();
    }

    fn window_event(
        &mut self,
        event_loop: &ActiveEventLoop,
        _window_id: winit::window::WindowId,
        event: WindowEvent,
    ) {
        match event {
            WindowEvent::RedrawRequested => self.render(),
            // The only redraw-triggering window events (plan 06): moves
            // during drag refresh the anchor + debounce a persist; size
            // and scale changes re-raster via the UI cache key.
            WindowEvent::Moved(position) => {
                let Some(window) = &self.window else { return };
                let scale = window.scale_factor();
                let (w, h) = logical_window_size(self.opts.scale);
                let logical: LogicalPosition<f64> = position.to_logical(scale);
                self.last_anchor = (
                    (logical.x + f64::from(w) / 2.0) as f32,
                    (logical.y + f64::from(h)) as f32,
                );
                // Plan 11: while pressed, the movement feeds the click
                // chain's drag verdict (beyond the slop the press stops
                // being a click). Never a redraw source of its own.
                if self.pressed {
                    self.clicks.moved(self.last_anchor);
                }
                self.timer.schedule_persist(self.last_anchor);
                // Plan 08: keep the monitor's frame cache in sync.
                platform::refresh_frame(window, &self.frame_cache);
                window.request_redraw();
            }
            WindowEvent::Resized(_) | WindowEvent::ScaleFactorChanged { .. } => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            WindowEvent::Focused(_) => {
                if let Some(window) = &self.window {
                    window.request_redraw();
                }
            }
            // Drag + double click (plans 08/11): a primary press starts
            // a native drag only over ink — the sprite's opaque pixels
            // or a panel rect — and the same ink gate feeds the click
            // chain (a press outside the gate resets it). Outside
            // click-through mode (config off / non-macOS) the whole
            // window rect drags and counts, exactly as before plan 08.
            WindowEvent::MouseInput {
                state,
                button: MouseButton::Left,
                ..
            } => match state {
                ElementState::Pressed => {
                    self.pressed = true;
                    let over_ink = !self.click_through_active() || self.cursor_is_ink();
                    if over_ink {
                        // Plan 11: the completed double click fires the
                        // callback (the bin records the event). No
                        // redraw — input events never repaint.
                        if self.clicks.press(now_ms()) {
                            (self.opts.on_double_click)();
                        }
                        if let Some(window) = &self.window
                            && let Err(err) = window.drag_window()
                        {
                            tracing::warn!("drag_window: {err}");
                        }
                    } else {
                        // A press on a transparent region passes
                        // through: the chain must not remember it.
                        self.clicks.reset();
                    }
                }
                ElementState::Released => {
                    self.pressed = false;
                    self.clicks.release(now_ms());
                    self.evaluate_click_through();
                }
            },
            // Cursor moves while the window is interactive (plan 08):
            // feed the hit test — never a redraw (the plan-06 invariant
            // that input events must not repaint).
            WindowEvent::CursorMoved { position, .. } => {
                if let Some(window) = &self.window {
                    let scale = window.scale_factor();
                    let logical: LogicalPosition<f64> = position.to_logical(scale);
                    self.last_cursor = Some((logical.x as f32, logical.y as f32));
                    self.evaluate_click_through();
                }
            }
            // Cursor left while interactive (plan 08): the monitor
            // pre-filters outside events, so this is the signal that
            // the cursor is gone — drop the stale sample and fall back
            // to click-through (unless mid-drag), keeping the empty
            // window rect pass-through while the cursor is elsewhere.
            WindowEvent::CursorLeft { .. } => {
                self.last_cursor = None;
                self.evaluate_click_through();
            }
            WindowEvent::CloseRequested => {
                self.closed = true;
                // Final anchor from the live window position.
                if let Some(window) = &self.window
                    && let Some(anchor) = self.anchor_from_window(window)
                {
                    self.last_anchor = anchor;
                }
                (self.opts.on_anchor)(self.last_anchor.0, self.last_anchor.1);
                event_loop.exit();
            }
            _ => {}
        }
    }

    fn user_event(&mut self, event_loop: &ActiveEventLoop, event: RenderEvent) {
        match event {
            RenderEvent::Wake => {
                // Plan 10: every TCP apply re-evaluates the caffeinate
                // condition — also while hidden, also for no-op applies
                // (this is the prompt path for condition changes).
                // Never repaints by itself.
                self.eval_caffeinate();
                // Plan 12: a service log change refreshes a VISIBLE logs
                // window once per burst (sidebar dots + the selected
                // service's pane). A hidden window does nothing here; the
                // next `Open logs` reads the full state.
                if self.logs_source.take_changed()
                    && let Some(logs_window) = &self.logs_window
                    && logs_window.is_visible()
                {
                    logs_window.on_change();
                }
                // The ONLY animation-driven redraw request. Hidden
                // (plan 09): no redraw — the state machine still
                // advances (`apply` → snapshot); the next
                // `SetVisible(true)` paints the fresh state.
                if !self.closed
                    && !self.hidden
                    && let Some(window) = &self.window
                {
                    window.request_redraw();
                }
            }
            RenderEvent::Persist(x, y) => {
                (self.opts.on_anchor)(x, y);
            }
            RenderEvent::Stats(seconds) => {
                // Plan 10: the 1 Hz tick drives the grace deadline, the
                // child reap/respawn, and a condition re-evaluation.
                // (The grace stop lands in (60, 61] s — good enough for
                // a grace period.)
                self.caffeinate.on_tick();
                self.eval_caffeinate();
                if paint_log_enabled() {
                    let uptime = self.started_at.elapsed().as_secs_f64();
                    tracing::debug!(
                        t = seconds,
                        paints = self.paints,
                        fps = self.paints as f64 / uptime.max(f64::EPSILON),
                        "STATS"
                    );
                }
            }
            // The global monitor's cursor (plan 08): the only cursor
            // source while the window is click-through. Never redraws;
            // while hidden there is nothing to hit-test (plan 09).
            RenderEvent::CursorMoved(x, y) => {
                if !self.hidden {
                    self.last_cursor = Some((x, y));
                    self.evaluate_click_through();
                }
            }
            // 750 ms watchdog probe (plan 08): a cursor source that
            // survives whatever the monitor misses. Never redraws;
            // skipped while hidden (plan 09 — saves the probe's ~1.3
            // wakes/s in the hidden floor).
            RenderEvent::ProbeCursor => {
                if !self.hidden
                    && let Some(window) = &self.window
                    && let Some((x, y)) = platform::probe_cursor(window)
                {
                    self.last_cursor = Some((x, y));
                    self.evaluate_click_through();
                }
            }
            // Plan 09: the status-menu toggle (see [`Self::set_visible`]).
            RenderEvent::SetVisible(want) => self.set_visible(want),
            // Plan 10: the caffeinate checkbox — the supervisor reacts
            // (immediate stop on off; immediate start on on when the
            // condition holds), then the menu sync, then the persist
            // callback. Single writer for the check mark; never
            // repaints.
            RenderEvent::SetCaffeinate(on) => {
                self.caffeinate.set_enabled(on);
                self.status_menu.update_caffeinate(on);
                (self.opts.on_caffeinate)(on);
                tracing::info!(
                    "{}",
                    if on {
                        "caffeinate while working enabled (menu)"
                    } else {
                        "caffeinate while working disabled (menu)"
                    }
                );
            }
            // Plan 09: the status-menu quit — CloseRequested's exact
            // body; while hidden `anchor_from_window` may not answer,
            // so the last `Moved` anchor persists instead (same
            // fallback CloseRequested already has).
            RenderEvent::Quit => {
                self.closed = true;
                if let Some(window) = &self.window
                    && let Some(anchor) = self.anchor_from_window(window)
                {
                    self.last_anchor = anchor;
                }
                (self.opts.on_anchor)(self.last_anchor.0, self.last_anchor.1);
                event_loop.exit();
            }
            // Plan 12: **Open logs** — create the window at the first
            // call, then show it (reads the full state, marks the
            // selected service read while visible). Never repaints the
            // pet by itself: the store wake does that if a dot changes.
            RenderEvent::OpenLogs => {
                let logs_window = self.logs_window.get_or_insert_with(|| {
                    LogsWindow::new(self.proxy.clone(), Arc::clone(&self.logs_source))
                });
                logs_window.show();
            }
            // Plan 12: a sidebar row was clicked → show that service.
            RenderEvent::LogsSelection => {
                if let Some(logs_window) = &self.logs_window {
                    logs_window.selection_changed();
                }
            }
            // Plan 12: the Clear button → delete the selected service's
            // logs (the store wake repaints the pet pill if a dot goes).
            RenderEvent::LogsClear => {
                if let Some(logs_window) = &self.logs_window {
                    logs_window.clear_selected();
                }
            }
        }
    }
}

/// Run the window until close. See [`crate::run_window`].
pub(crate) fn run(opts: WindowOpts, handle: Arc<fastpets_state::PetHandle>) -> WindowOutcome {
    // macOS: accessory policy FIRST, before any NSApplication/event-loop
    // work (belt-and-braces ahead of the builder option below — spike
    // finding 2).
    #[cfg(target_os = "macos")]
    {
        use objc2::MainThreadMarker;
        use objc2_app_kit::{NSApplication, NSApplicationActivationPolicy};
        let mtm = MainThreadMarker::new().expect("run_window must run on the main thread");
        let app = NSApplication::sharedApplication(mtm);
        let ok = app.setActivationPolicy(NSApplicationActivationPolicy::Accessory);
        tracing::debug!("macOS activation policy Accessory set={ok}");
    }

    let mut builder = EventLoop::<RenderEvent>::with_user_event();
    // winit forces Regular for non-bundled binaries unless a policy is
    // explicitly configured here (spike finding 2).
    #[cfg(target_os = "macos")]
    {
        use winit::platform::macos::{ActivationPolicy, EventLoopBuilderExtMacOS};
        builder.with_activation_policy(ActivationPolicy::Accessory);
    }
    let event_loop = builder
        .build()
        .expect("fastpets-render: event loop construction");

    let proxy = event_loop.create_proxy();
    // The bin pre-bound this slot into the PetHandle's wake callback.
    opts.wake_slot.install(proxy.clone());
    // Plan 12: the second slot — the service log store's change callback.
    opts.logs_wake.install(proxy.clone());

    // Plan 09: the status-bar menu (macOS; no-op shim elsewhere).
    // Created on the main thread AFTER the event loop — NSApplication
    // exists, and menu actions reach the loop through the proxy. Held
    // by the App: the Retaineds keep the item + action target alive.
    let status_menu = StatusMenu::new(proxy.clone(), &opts.pet_label, opts.caffeinate_enabled);

    // Plan 08: click-through mode installs the global mouse monitor
    // (the cursor's only channel while the window ignores events) and
    // arms the 750 ms probe. Config off → neither exists, and the idle
    // floor stays exactly pre-plan-08.
    let frame_cache = platform::frame_cache();
    if opts.click_through {
        platform::install_cursor_monitor(proxy.clone(), Arc::clone(&frame_cache));
    }

    let timer = Arc::new(TimerShared::fresh(opts.click_through));
    let timer_thread = spawn_timer(proxy.clone(), Arc::clone(&timer));

    // Captured before `opts` moves into the App.
    let caffeinate_enabled = opts.caffeinate_enabled;
    let logs_source = Arc::clone(&opts.logs);
    let mut app = App {
        opts,
        handle,
        timer,
        engine: TextEngine::new(),
        window: None,
        gpu: None,
        ui_cache: None,
        sprite_bind: None,
        frame_cache,
        last_hit: None,
        last_cursor: None,
        interactive: true,
        pressed: false,
        paints: 0,
        started_at: Instant::now(),
        closed: false,
        hidden: false,
        status_menu,
        caffeinate: Caffeinate::new(caffeinate_enabled),
        clicks: ClickChain::new(),
        last_anchor: (0.0, 0.0),
        proxy,
        logs_source,
        logs_window: None,
    };
    // Plan 10: one evaluation at startup, right after App construction
    // (e.g. a report that raced window startup). `last_condition`
    // starts false, so a true condition here is a rising edge.
    app.eval_caffeinate();
    let _ = event_loop.run_app(&mut app);
    // Plan 10: stop + reap the caffeinate child after the loop exits —
    // one code path covers menu quit and window close.
    app.caffeinate.shutdown();
    app.timer.stop();
    let _ = timer_thread.join();

    WindowOutcome {
        anchor: app.last_anchor,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::UnreadKind;
    use crate::view::{PillDraw, SpriteDraw, dot_color};

    fn rect(x: f32, y: f32, w: f32, h: f32) -> crate::view::Rect {
        crate::view::Rect { x, y, w, h }
    }

    fn layout(pill: Option<PillDraw>) -> PetLayout {
        PetLayout {
            sprite: SpriteDraw {
                rect: rect(10.0, 20.0, 192.0, 208.0),
                cell_row: 0,
                cell_col: 0,
                uv: crate::view::UvRect::default(),
                flip_x: false,
            },
            pill,
            bubble: None,
        }
    }

    fn pill(dot: Option<Color32>) -> Option<PillDraw> {
        Some(PillDraw {
            rect: rect(4.0, 4.0, 80.0, 28.0),
            label: "Working".to_owned(),
            class: PillClass::Busy,
            dot,
        })
    }

    /// The UI-layer cache key follows the DOT, not the log traffic: the
    /// first dot re-rasterizes once, a same-kind dot does not, and only
    /// a different kind (or no dot) rasterizes again.
    #[test]
    fn ui_key_changes_only_when_the_dot_changes() {
        let none = UiKey::of(&layout(pill(None)), 2.0, 320, 296);
        let warn = UiKey::of(
            &layout(pill(Some(dot_color(UnreadKind::Warn)))),
            2.0,
            320,
            296,
        );
        let warn_again = UiKey::of(
            &layout(pill(Some(dot_color(UnreadKind::Warn)))),
            2.0,
            320,
            296,
        );
        let error = UiKey::of(
            &layout(pill(Some(dot_color(UnreadKind::Error)))),
            2.0,
            320,
            296,
        );

        assert_ne!(none, warn, "the first dot rasterizes the UI layer once");
        assert_eq!(warn, warn_again, "a same-kind dot keeps the layer");
        assert_ne!(warn, error, "the worse kind is a new dot");
        assert_eq!(
            UiKey::of(&layout(pill(None)), 2.0, 320, 296),
            none,
            "the dot gone"
        );
        // No pill at all is its own key.
        assert_ne!(UiKey::of(&layout(None), 2.0, 320, 296), none);
    }
}
