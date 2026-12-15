//! fastpets-render: the visible half (plan 06) — one transparent,
//! always-on-top, borderless, non-activating window on winit 0.30 + wgpu,
//! containing the animated sprite (bottom), the state pill, and the
//! say-bubble (top), driven by the plan-05 snapshot at sprite cadence.
//!
//! Layout of this crate:
//!
//! - [`view`]: the pure [`view::pet_layout`] module (sprite cell/UV,
//!   pill, bubble wrap/clamp) over the [`view::TextMeasurer`] seam —
//!   unit-tested with a fake monospace measurer.
//! - [`hittest`]: the pure pixel hit test (plan 08) — is a point over
//!   grabbable ink?
//! - [`clickchain`]: the pure double-click detector (plan 11) — two
//!   presses within 500 ms over ink, no drag between.
//! - [`schedule`]: the pure repaint-scheduling math
//!   ([`schedule::next_repaint_ms`]).
//! - [`placement`]: pure window-placement math (anchor → window rect →
//!   monitor clamp).
//! - `text` / `ui` / `gpu` / `platform` / `status_item` / `window`
//!   (private): cosmic-text measuring + rasterization (logical metrics
//!   — the plan-02 spike defect fixed), CPU UI-layer rasterization, the
//!   wgpu pipeline (spike-proven alpha conventions), the macOS
//!   click-through glue (plan 08), the status-bar show/hide menu (plan
//!   09), and the winit event loop + timer thread.
//!
//! `std::time` IS allowed in this crate (only `fastpets-state` is
//! time-free); the frame loop reads the wall clock itself.
//!
//! Public entry: [`run_window`]. The bin pre-binds the pet's TCP wake
//! callback to the event loop via [`WakeSlot`] (the wake callback is
//! constructor-time on `PetHandle`, so the slot is filled by
//! [`run_window`] once the event loop exists).

pub mod clickchain;
pub mod hittest;
pub mod logs_model;
pub mod placement;
pub mod schedule;
pub mod view;

mod caffeinate;
mod gpu;
mod logs_window;
mod platform;
mod status_item;
mod text;
mod ui;
mod window;

use std::sync::Arc;
use std::sync::Mutex;

use winit::event_loop::EventLoopProxy;

use fastpets_pet::AtlasLayout;
use fastpets_state::PetHandle;

pub use fastpets_protocol::UnreadKind;
pub use logs_model::{LogSource, LogViewModel, PaneRow, SidebarRefresh, pane_rows};
pub use placement::MonitorRect;
pub use schedule::SAFETY_CAP_MS;
pub use view::{
    BUBBLE_BAND, BUBBLE_BORDER, BUBBLE_FILL, BUBBLE_FONT_PX, BUBBLE_PADDING, BUBBLE_RADIUS,
    BUBBLE_TEXT, Color32, Measurers, PILL_DOT_DIAMETER, PILL_DOT_GAP, PILL_DOT_RING, PILL_FONT_PX,
    PILL_PADDING_X, PILL_PADDING_Y, PILL_RADIUS, PetLayout, PillClass, Rect, SpriteDraw,
    TextLayout, TextMeasurer, UNREAD_PILL_LABEL, UvRect, ViewOpts, dot_color, window_size,
};

/// Events the render loop receives through the `EventLoopProxy` (timer
/// thread, wake callback) — exposed so the bin can reuse them if it ever
/// drives its own proxy.
#[derive(Debug, Clone, Copy)]
pub enum RenderEvent {
    /// The next repaint boundary is due (timer thread; the only
    /// animation-driven redraw source).
    Wake,
    /// A debounced anchor persist is due (drag settled).
    Persist(f32, f32),
    /// 1 Hz stats tick — logs only, never redraws.
    Stats(u64),
    /// Cursor moved, window-local logical coordinates (plan 08). Source:
    /// the global `NSEvent` monitor while the window is click-through —
    /// pre-filtered to IN-WINDOW positions only (a cursor outside the
    /// frame can never be ink, so those moves never wake the loop).
    /// Never triggers a redraw — hit testing reads the cached layout.
    CursorMoved(f32, f32),
    /// 750 ms cursor-probe tick (plan 08): the watchdog that supplies
    /// the cursor when both event streams go quiet (Space switches,
    /// display sleep). Never triggers a redraw.
    ProbeCursor,
    /// Status-bar menu: set visibility (plan 09) — window order, state
    /// sync, click-through reset, and the menu label all happen in the
    /// user-event handler (single writer). Idempotent; `true` requests
    /// exactly one paint, `false` parks the repaint schedule (zero
    /// paints/wakes while hidden).
    SetVisible(bool),
    /// Status-bar menu: the caffeinate toggle (plan 10) — the
    /// supervisor's `set_enabled`, the menu check mark, and the persist
    /// callback all happen in the user-event handler (single writer).
    /// Never redraws.
    SetCaffeinate(bool),
    /// Status-bar menu: quit (plan 09) — behaves exactly like
    /// [`winit::event::WindowEvent::CloseRequested`]: persist the
    /// anchor, exit the loop.
    Quit,
    /// Status-bar menu: **Open logs** (plan 12) — create the logs window
    /// at the first call, then show it. AppKit-owned; never repaints the
    /// pet.
    OpenLogs,
    /// The logs window's sidebar selection changed (plan 12) — show the
    /// service the user clicked and mark it read. Never repaints the
    /// pet by itself (the store wake does that when a dot changes).
    LogsSelection,
    /// The logs window's **Clear** button (plan 12) — delete the logs of
    /// the selected service. Never repaints the pet by itself.
    LogsClear,
}

/// A slot for the event-loop proxy, filled by [`run_window`].
///
/// `PetHandle::with_wake` binds its wake callback at construction —
/// BEFORE the event loop (and therefore the proxy) exists. The bin
/// creates the slot, binds [`WakeSlot::wake_fn`] into the handle, and
/// passes both along; `run_window` installs the proxy when it has one.
/// From then on every TCP `apply` wakes the render loop immediately
/// (`pet.say` latency = one frame budget).
#[derive(Clone)]
pub struct WakeSlot(Arc<Mutex<Option<EventLoopProxy<RenderEvent>>>>);

impl WakeSlot {
    /// An empty (not-yet-installed) slot.
    pub fn new() -> Self {
        Self(Arc::new(Mutex::new(None)))
    }

    /// The wake callback to hand to `PetHandle::with_wake`: sends
    /// [`RenderEvent::Wake`] once the proxy is installed (a no-op
    /// before that — e.g. server requests racing window startup).
    pub fn wake_fn(slot: &WakeSlot) -> Box<dyn Fn() + Send + Sync> {
        let slot = Arc::clone(&slot.0);
        Box::new(move || {
            if let Ok(guard) = slot.lock()
                && let Some(proxy) = guard.as_ref()
            {
                let _ = proxy.send_event(RenderEvent::Wake);
            }
        })
    }

    /// Fill the slot with the real proxy (called by [`run_window`]).
    fn install(&self, proxy: EventLoopProxy<RenderEvent>) {
        let mut guard = self.0.lock().expect("wake slot mutex");
        *guard = Some(proxy);
    }
}

impl Default for WakeSlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Everything [`run_window`] needs.
pub struct WindowOpts {
    /// Sprite scale multiplier (config `pet.scale`).
    pub scale: f32,
    /// Mirror the sprite horizontally (config `pet.flip_x`).
    pub flip_x: bool,
    /// Saved sprite bottom-center in logical points (`config.window.x/y`;
    /// `None` → default placement, clamped to a monitor).
    pub anchor: Option<(f32, f32)>,
    /// Freeze each state on its first frame (config `pet.reduced_motion`).
    pub reduced_motion: bool,
    /// Called with the anchor to persist: after a drag settles (debounced
    /// ~500 ms) and at window close. The bin saves config atomically.
    pub on_anchor: Box<dyn Fn(f32, f32) + Send + Sync>,
    /// The caffeinate toggle's initial state (config
    /// `[caffeinate] enabled`, plan 10). The supervisor evaluates the
    /// condition once at startup; the menu checkbox starts in this
    /// state.
    pub caffeinate_enabled: bool,
    /// Called with the toggle's new state on every menu flip (plan 10).
    /// The bin saves config atomically.
    pub on_caffeinate: Box<dyn Fn(bool) + Send + Sync>,
    /// Called when a double click on the pet completes (plan 11): two
    /// left presses within 500 ms over grabbable ink (the same gate as
    /// dragging), no drag between. The bin records one
    /// `pet.double_click` event in the server's event log. Never
    /// triggers a repaint — input events must not repaint.
    pub on_double_click: Box<dyn Fn() + Send + Sync>,
    /// The decoded RGBA spritesheet (uploaded to the GPU exactly once).
    pub atlas: image::RgbaImage,
    /// The atlas grid (V1 8×9 / V2 8×11) for cell→UV math.
    pub layout: AtlasLayout,
    /// Per-state ink metrics (computed ONCE from the atlas at startup,
    /// e.g. `InkMetrics::compute(&atlas, layout)`) — pill/bubble
    /// placement centers on the ink and hugs its top edge.
    pub ink_metrics: fastpets_pet::InkMetrics,
    /// Click-through dragging (plan 08, config `window.click_through`):
    /// when true, only opaque sprite pixels (+ the pill/bubble rects)
    /// grab the mouse; transparent regions pass clicks to the windows
    /// below. When false the whole window rect drags (pre-plan-08
    /// behavior, and the monitor is never installed).
    pub click_through: bool,
    /// The status-bar menu header's pet name (plan 09) — the resolved
    /// pet id. macOS only; ignored by the no-op shim elsewhere.
    pub pet_label: String,
    /// The wake slot paired with the pet handle's wake callback.
    pub wake_slot: WakeSlot,
    /// The service log store as the logs window sees it (plan 12). The
    /// bin implements [`LogSource`] over `ServiceLogStore`.
    pub logs: Arc<dyn LogSource>,
    /// The worst unseen log kind that needs attention (plan 12) — read
    /// on every paint for the pill dot, so it must be cheap and must not
    /// lock for long (the store answers from one atomic byte).
    pub unread_logs: Box<dyn Fn() -> Option<UnreadKind> + Send + Sync>,
    /// A second wake slot (plan 12): the store's change callback sends
    /// through it, so a new log repaints the pet pill within one frame
    /// and refreshes a visible logs window. Same `Wake` path as TCP
    /// applies: no paint while the pet is hidden.
    pub logs_wake: WakeSlot,
}

/// What the window loop leaves behind.
pub struct WindowOutcome {
    /// The final sprite bottom-center (the bin persists it).
    pub anchor: (f32, f32),
}

/// Run the pet window until the user closes it. Blocks the calling
/// (main) thread — winit requires it. The first paint happens
/// immediately at startup; afterwards repaints happen only at
/// sprite-cadence/state-deadline boundaries (see [`schedule`]) and on
/// window events. Returns the final anchor for persistence.
///
/// # Panics
///
/// Panics if the event loop or wgpu cannot be constructed (no display /
/// no GPU adapter) — a desktop-pet process has no useful fallback.
pub fn run_window(opts: WindowOpts, handle: Arc<PetHandle>) -> WindowOutcome {
    window::run(opts, handle)
}
