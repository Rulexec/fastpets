# Plan 08 — Opaque-Pixel Dragging and Click-Through

> Make the pet draggable only by its opaque sprite pixels (plus the pill
> and bubble rects) and let clicks on transparent regions of the window
> fall through to the windows below. Closes plan 06's documented trade-off
> ("alpha hit-testing is out of scope"). Crate `fastpets-render` + a
> config key in the bin.

## Problem

The window is a fixed `max(192×scale, 320) × 140+208×scale` transparent
rect; plan 06 made any primary press inside it start a native drag. The
sprite occupies only part of that rect, so transparent corners and the
bubble band swallow clicks and block UI in windows below the pet (user
report, 2026-11-03).

## Design rules

The window is click-through by default and flips interactive when a
**pixel hit test** says the cursor is over artwork: alpha sampled in a
3×3 neighborhood, threshold **64**, fails **open** (broken hit test →
interactive, "a broken hit test must never make the pet ungrabbable").
Bubbles and panels count as interactive. Because the cursor source can
go quiet (Space switches, display sleep), a 750 ms cursor-probe
watchdog re-arms the hit test.

- **Rules**: click-through by default → flip on ink, threshold 64 + 3×3
  sampling, fail-open principle, bubble/pill = interactive, ~750 ms
  watchdog cadence.
- **Native, not Electron**: Chromium's `setIgnoreMouseEvents(true,
  { forward: true })` has no equivalent here — native
  `NSWindow.ignoresMouseEvents` delivers NO events to an ignoring
  window. Our cursor knowledge while ignoring comes from a **global
  `NSEvent` mouse-moved monitor** (mouse-event monitors need no TCC
  permission) plus the watchdog probe. macOS does NOT per-pixel
  hit-test non-opaque windows (winit already sets `setOpaque(false)` +
  clear background, and clicks on transparent pixels still land), so
  there is no lazier native shortcut.
- **Out of scope**: Windows rearm ladders, renderer IPC, Linux
  no-forwarding trade-off, manual `setBounds` drag (we keep native
  `drag_window()`; no throw physics).

## Design

### 1. Pure hit test — new `fastpets-render/src/hittest.rs`

```rust
pub const HIT_ALPHA_THRESHOLD: u8 = 64; // alpha threshold
pub const HIT_SAMPLE_RADIUS: i32 = 1;   // 3×3 neighborhood

/// The ink-relevant projection of a PetLayout (Copy, zero-alloc).
pub struct HitLayout {
    sprite: Rect, cell_row: u32, cell_col: u32, flip_x: bool, scale: f32,
    pill: Option<Rect>, bubble: Option<Rect>,
}
impl HitLayout { pub fn of(layout: &PetLayout) -> Self }

/// Is the window-local logical point (x, y) over grabbable ink?
pub fn point_is_ink(atlas: &image::RgbaImage, layout: AtlasLayout,
                    hit: &HitLayout, x: f32, y: f32) -> bool
```

Rules, in order: pill rect contains → true; bubble rect contains →
true; sprite rect contains → map to the atlas cell
(`(x - rect.x) / rect.w * 192`, mirrored when `flip_x`; floor to
pixels), sample the 3×3 neighborhood, `max alpha ≥ 64` → true; outside
everything → false. Out-of-atlas sample (index math bug, not a
transparent pixel): log once, return **true** (fail open). No `Rect`
shrinking to ink bboxes — pixel truth only.

### 2. macOS platform glue — new `fastpets-render/src/platform.rs`

`#[cfg(target_os = "macos")]`, thin, main-thread-only, no state machine:

- `install_cursor_monitor(proxy, frame_cache)` —
  `NSEvent::addGlobalMonitorForEvents(matching: .mouseMoved)` via
  objc2-app-kit (block construction per its docs; raw `msg_send!` is
  the fallback — syntax risk only, not design risk). The handler (main
  thread) converts the event location (global, bottom-left origin)
  against the cached `NSWindow.frame()` (same space) to window-local
  **top-left logical** coords and sends
  `RenderEvent::CursorMoved(x, y)` through the proxy — the existing
  timer-thread pattern. ~~Outside the frame → send the coords anyway
  (hit test answers false)~~ **Amended 2026-11-03 (perf)**: outside
  the frame → dropped inside the monitor block (one cached-frame read
  + two float compares; no loop wakeup, no hit test) — a cursor
  outside the window can never be ink. Companion: winit
  `WindowEvent::CursorLeft` (interactive phase) drops the stale
  cursor sample and falls back to click-through, so the empty rect
  keeps passing clicks through while the cursor is elsewhere. The
  750 ms probe remains the unfiltered watchdog. Monitor token kept
  alive for the process lifetime.
- `frame_cache: Arc<Mutex<Option<(f32, f32, f32, f32)>>>` (AppKit frame
  in points) — filled from `ns_window().frame()` at window creation
  (via `WindowExtMacOS::ns_window()`, transient unsafe cast) and
  refreshed on every `WindowEvent::Moved` (drag-only path).
- `set_ignores_mouse_events(window: &Window, ignore: bool)` —
  `NSWindow.setIgnoresMouseEvents`. Called only on state **transitions**
  (never per-move), never during a press.
- `probe_cursor(window: &Window) -> Option<(f32, f32)>` —
  `NSEvent::mouseLocation` + live frame math (watchdog path; also
  refreshes the frame cache).

Non-macOS: all fns compile to no-ops / `None` — behavior identical to
today (fastpets is macOS-first anyway).

### 3. State machine — `App` in `window.rs`

New App fields: `last_hit: Option<HitLayout>` (rebuilt from the
`PetLayout` at the end of every `render()`), `last_cursor:
Option<(f32, f32)>` (window-local logical), `interactive: bool`
(starts `true`; mirrors `ignoresMouseEvents == false`), `pressed: bool`.

Single decision function, evaluated from five triggers:

```mermaid
flowchart TD
    A[trigger: monitor CursorMoved<br/>winit CursorMoved<br/>post-render re-eval<br/>press gate<br/>750 ms probe] --> B{click_through cfg?}
    B -- off --> C[stay interactive<br/>today s behavior]
    B -- on --> D{button pressed?}
    D -- yes --> C
    D -- no --> E[point_is_ink at last_cursor<br/>with last_hit layout]
    E -- ink --> F[interactive: setIgnoresMouseEvents false]
    E -- transparent or outside --> G[click-through: setIgnoresMouseEvents true]
    F --> H[winit receives CursorMoved<br/>monitor goes quiet]
    G --> I[clicks reach windows below<br/>monitor tracks the cursor]
```

Triggers:

1. `RenderEvent::CursorMoved(x, y)` (new proxy event; the monitor's
   view while ignoring) — store cursor, evaluate. Must NOT request a
   redraw.
2. `WindowEvent::CursorMoved` (winit's view while interactive; today
   ignored) — store cursor, evaluate. Must NOT request a redraw (the
   plan-06 invariant "input events never repaint" holds — hit testing
   reads `last_hit` only).
3. End of `render()` — rebuild `last_hit`, re-evaluate with the stored
   cursor. Handles animation and `pet.say` moving ink under a
   stationary cursor (re-tested after every repaint, not only on
   mousemove/probe).
4. `WindowEvent::MouseInput` press — gate the drag: only
   `drag_window()` when `point_is_ink(...)` at the stored cursor
   (defense in depth; a press can only arrive while interactive, but
   the layout may be one animation frame stale). Track
   `pressed` on Press/Release; while pressed, stay interactive (a
   drag must survive crossing transparent pixels).
5. Timer thread `RenderEvent::ProbeCursor` every **750 ms** (new
   deadline in `TimerShared`, same pattern as the 1 Hz stats tick) —
   on the main thread: `probe_cursor()` → store + evaluate. Watchdog
   for both event streams dying at once; also the unstick path if a
   Released is ever lost. Idle cost: timer wakes go 1/s → ~2.3/s.

Fail-open ladder: hit-test error → ink → interactive; no layout yet
(pre-first-render) → stay interactive until the first paint.

Drag itself is unchanged: native `drag_window()`, `Moved` → anchor +
debounced persist + frame-cache refresh.

### 4. Config kill-switch

`[window] click_through` (bool, **default true**, `#[serde(default)]`,
`skip_serializing_if` when true — the `reduced_motion` pattern):
`KNOWN_WINDOW` gains `"click_through"`; old configs load as on; compat
test "no click_through key → true". Plumb
`config.window.click_through` → `WindowOpts.click_through` →
`App.opts`. When false: never call `setIgnoresMouseEvents(true)` and
never install the monitor — exactly today's behavior AND today's idle
floor (the kill switch also restores perf).

## Invariants preserved (do not break)

- No repaint from input events; `RenderEvent::CursorMoved` /
  `WindowEvent::CursorMoved` / probe never call `request_redraw`.
- The ONLY animation-driven redraw source stays the timer `Wake`.
- One `setIgnoresMouseEvents` AppKit call per state transition, never
  per mouse move.
- Window flags, anchor semantics, persist debounce, activation policy
  untouched.

## Perf expectations (re-measure, don't assume)

- **Stationary cursor** (idle floor gate): unchanged within noise
  (~20 csw/s; the probe adds ~1.3 timer wakes/s, no GPU/CPU work).
- **Moving cursor anywhere on screen**: the global monitor fires per
  mouse-event, but with the outside-frame pre-filter (amended above)
  the per-move cost while the cursor is NOT over the pet window is
  one cached-frame read + two float compares inside the monitor block
  — no process wakeup. Only moves over the window rect (~mouse rate
  while hovering the pet) wake the loop, each doing the O(1) hit test
  + rare property flip. Expect ≈0 CPU% in both regimes; the
  while-hovering csw/s is the number to record as documented
  behavior (the lower the better; stay in the tens, not the thousands).
- Working-state CPU, RSS, say→paint latency: untouched paths.

## Tasks

- [x] T1 `hittest.rs`: `HitLayout` + `point_is_ink` + thresholds;
      unit tests on a synthetic atlas (opaque body / transparent
      corner / alpha 40 vs 70 boundary / `flip_x` mirroring / pill +
      bubble rects / outside window / out-of-atlas fail-open) +
      `HitLayout::of(&PetLayout)` projection tests. `pub mod` in
      `lib.rs` alongside `view`/`schedule`/`placement`.
- [x] T2 `platform.rs` (macOS, cfg-gated): frame cache,
      `install_cursor_monitor`, `set_ignores_mouse_events`,
      `probe_cursor`; no-op shims for other targets; install from
      `run()` after proxy creation (only when `click_through`).
- [x] T3 `window.rs` wiring: new `RenderEvent::CursorMoved(f32, f32)`
      + `ProbeCursor`; App fields `last_hit`/`last_cursor`/
      `interactive`/`pressed`; the five triggers; press-gated
      `drag_window()`; `Moved` refreshes the frame cache; timer
      thread gains the 750 ms probe deadline.
- [x] T4 Config: `WindowConfig.click_through` (default true) +
      `KNOWN_WINDOW` + compat/round-trip tests; plumb through
      `windowed.rs` → `WindowOpts`.
- [ ] T5 Gates: `cargo xtask check` green (2026-11-03, 256 tests);
      perf re-measure per above (stationary floor + while-wiggling
      csw + working CPU via the SPIKES.md methodology); manual QA
      checklist below — **remaining: perf numbers + eyeball rounds**.
- [x] T6 Docs: README interaction section (drag by opaque pixels,
      `click_through` key, the moving-cursor wakeup note);
      `THIRD_PARTY_NOTICES.md` credits `pet-alpha-hit-test.ts`
      (threshold + neighborhood behavior ported from OpenPets);
      memory/platform-gotchas entry (librarian, after verification).

## Verification (definition of done)

1. All unit tests + fmt + clippy `-D warnings` green via
   `cargo xtask check`.
2. Manual eyeball rounds (screencapture is permission-blocked):
   - Dragging the pet by its body works everywhere it visually has
     body; the drag survives crossing transparent pixels mid-drag.
   - Clicks on transparent corners **activate the window below** (the
     original complaint; test over a terminal/browsers' toolbar).
   - Faint shadow pixels pass through; solid artwork grabs.
   - Bubble + pill grabbable; a `pet.say` arriving under a stationary
     cursor makes the bubble grabbable without mouse motion.
   - Space switch away/back + display sleep/wake: pet still grabbable
     (probe watchdog).
   - `click_through = false` config: whole-rect drag, whole-rect
     blocking — bit-for-bit today's behavior.
   - Anchor persist after drag + Ctrl-C unaffected.
3. Perf numbers recorded in the Outcome section (stationary floor
   delta ≈ 0; while-wiggling csw documented).

## Out of scope

- Per-pixel shape for the pill/bubble (rect-level hit only; rounded
  corners pass through — invisible in practice).
- Linux/Windows click-through stories; window shrinking to ink bboxes
  (`InkMetrics`-driven); threshold as a config key; throw physics.
