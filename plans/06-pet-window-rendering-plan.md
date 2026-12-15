# Plan 06 — Pet Window and Rendering

> The visible half: one transparent always-on-top window containing the
> animated sprite (bottom), the state pill, and the say-bubble (top), driven
> by the 05 snapshot at sprite cadence. Crate `fastpets-render`. Target
> milestone: **M3**. **Blocked on 02's stack decision.**

## Window

- **Size** (logical points): width `max(192 × scale, 320)`; height
  `bubble_band + 208 × scale` where `bubble_band = 140` (fits the worst
  case: 160-char message wrapped at ~300 px ≈ 4 lines + pill row). The
  window is **fixed-size** whether or not a bubble is showing — transparent
  empty space is invisible, and a fixed size avoids resize churn and anchor
  drift.
- **Anchor**: the sprite's bottom-center sits at the saved position
  (config `window.x/y`, logical). The window rect is derived from the
  anchor: `x - width/2`, `y - height`.
- **Flags**: no decorations, always on top, transparent, not resizable,
  does not activate on show (`with_active(false)`); the process sets the
  macOS **accessory activation policy** at startup (no Dock icon, no menu
  bar) via `objc2-app-kit` (`NSApplication::setActivationPolicy(Accessory)`)
  — proven in the 02 spike.
- **Scale**: config `pet.scale` ∈ {0.35, 0.5, 0.75, 1.0, 1.25}, default
  0.75. Changing it is a restart (documented; no live
  resize in v1).
- **Position persistence**: on drag end and on graceful quit, write the
  anchor back to config atomically. On startup, clamp the anchor into a
  connected monitor (pick the monitor containing the point, else the
  nearest; clamp with a 25 px margin into its bounds; winit exposes monitor
  geometry but not macOS menu-bar/dock insets — the margin approximates
  them; overlap edge cases accepted and documented).

## Frame loop (stack-agnostic core — the part that makes fastpets cheap)

Each repaint:

1. `snapshot = pet_handle.advance_and_snapshot(now_ms)` (applies expiries).
2. Draw, back to front:
   - **Bubble** (if present): rounded rect (r=12) white ~96% opaque, 1 px
     neutral border, dark text, word-wrapped at `width - 2×12 padding`,
     capped at the bubble band; horizontally centered; clamped to the band.
   - **Pill** (if present): small rounded rect (r=9) directly above the
     sprite (or below the bubble when both), padding 8×4, label from 05.
     Color by reaction class:
     busy (thinking/working/editing/running/testing) = blue, waiting =
     amber, success/celebrating = green, error = red, waving/hi = neutral.
   - **Sprite**: atlas cell `(row, col)` from 03's frame math using the
     snapshot's sprite state + phase; drawn at `192×208 × scale` at the
     bottom-center; `flip_x` config mirrors the cell's U coordinates.
3. Schedule the next repaint:

```
next = min(
    now + ms_to_next_frame(sprite_def, phase),     // sprite cadence: ~137 ms (Running) … ~917 ms (Idle)
    next_deadline_ms(snapshot state changes),       // overlay anim/pill end, bubble end
    now + 2000 ms,                                  // safety net
)
```

   - eframe: `ctx.request_repaint_after(next - now)`.
   - winit: timer thread sleeping until `next`, waking via
     `EventLoopProxy` (pattern proven in the 02 spike).
   - No other repaint source may exist. The 02 spike's pause-mode
     measurement is repeated on the integrated window (see 07 perf gates).
4. Wake path: the 05 `Wake` callback (fired by TCP threads on `apply`)
   requests an immediate repaint → `pet.say` latency is one frame budget,
   well under the 50 ms target.

Worst-case steady behavior with a Working pet: ~7.3 repaints/s of a
400×300-ish window. Idle: ~1.1/s. Nothing else runs.

## Interaction (v1: minimal)

- **Drag**: primary-button press inside the sprite rect (or anywhere in the
  window — v1 accepts the whole rect; alpha hit-testing is out of scope,
  documented trade-off) starts a native window drag (winit
  `drag_window()`; eframe `ViewportCommand::StartDrag` — verify exact API
  during implementation). On drag end → persist position.
- No click-through forwarding, no context menu, no resizing, no keyboard.
  The window never takes focus.

## Text measurement abstraction (for testability)

```rust
pub trait TextMeasurer { fn measure(&self, text: &str, max_width: f32) -> TextLayout { height, line_count, wrapped_lines } }
```

- eframe: implement with `egui::Layouter`/`FontId` measurement.
- winit+wgpu: implement with cosmic-text layout.
- Tests inject a monospace fake (fixed char width) so wrap math, band
  clamping, and pill placement are pure unit tests.

## Stack-specific implementation notes

### A — if eframe (expected)

- `ViewportBuilder::transparent(true).decorations(false)`
  `.with_window_level(WindowLevel::AlwaysOnTop).active(false).resizable(false).with_inner_size(...)`.
- Sprite = `TextureHandle` from the decoded RGBA (uploaded once, or on pet
  change); per-frame draw via `Painter::image(tex, rect, uv, WHITE)` with
  `uv = Rect::from_min_size(pos(col,row)/atlas_size, cell/atlas_size)` —
  the sub-rect path validated by the spike.
- Bubble/pill = `egui::Frame` with fill/rounding/stroke; text via `Label`
  with `Layouter` from the TextMeasurer adapter (wrap once per snapshot
  change, cache the layout until the bubble text changes).
- Keep the UI fully reactive: no `egui` animations, no
  `ctx.request_repaint()` without a duration anywhere in our code.

### B — if winit + wgpu

- Surface `CompositeAlphaMode` per spike finding; clear alpha 0;
  premultiplied sprite blending (`SrcAlpha, OneMinusSrcAlpha` is fine for
  straight-alpha RGBA after premultiplying at decode time — do the
  conversion in 03's decode step to keep the shader trivial).
- One pipeline: textured quad with UV rect uniform; pill/bubble as
  SDF-rounded-rect primitives or a small rounded-rect texture — implement
  whichever the spike prototyped.
- Text: cosmic-text layout cached per bubble text; rasterized glyphs into
  the same texture atlas uploader.

## Tasks

1. `PetView` pure module: given `PetSnapshot`, `scale`, window size, and a
   `TextMeasurer` → layout structs (bubble rect + wrapped lines, pill rect
   + label, sprite rect + cell). Unit tests with the fake measurer
   (no-bubble, short, wrap-to-4-lines, pill-only, both, flip_x mirror UV).
2. Window + flags + accessory policy (from spike code) and the frame loop
   with repaint scheduling; verify with a frame-counter log: Idle ≈ 1/s,
   Running ≈ 7/s, no continuous stream.
3. Sprite rendering (atlas texture, UV cell, flip), pill, bubble drawing.
4. `Wake` impl + integration with `PetHandle` (state change → next frame
   reflects it; measure `pet.say` → first paint latency manually).
5. Drag + position persistence + startup clamping; manual matrix: primary
   display, secondary display, unplug secondary with saved position on it.
6. Reduced-motion config flag: freeze each state on its first frame
   (one-line branch in the frame
   math — `frame_column` pinned to 0).

## Verification

- `cargo test -p fastpets-render` green (layout + scheduling math); clippy.
- Manual: drive states over TCP (`pet.react waiting` → pill Waiting +
  Waiting row animation; `pet.say "x blocked!" waiting` → bubble + pill;
  wait > 5 min → **nothing resets**); quit/restart → same position.
- Frame-counter log reviewed: no repaint storms (see 07 for the formal
  powermetrics gate).

## Out of scope

- Alpha hit-testing / click-through beyond the window rect, roaming,
  throw, gaze, multi-window pets, live scale changes, context menus,
  animated bubble enter/exit transitions (static swap only — infinite CSS
  animations are a known perf trap for an always-on-screen window; resist re-adding them).

## Outcome (2026-11-02)

**Complete — M3 green.** 39 tests in `fastpets-render`, clippy/fmt clean, `cargo xtask
check` exit 0.

- Stack: winit 0.30 + wgpu 30 per the plan-02 decision (alpha mode
  `PostMultiplied`, straight-alpha blending, accessory activation policy
  via `EventLoopBuilderExtMacOS` — SPIKES.md findings all applied).
- Modules: `view` (pure PetView layout + fake-measurer tests), `schedule`
  (min-of-three repaint math incl. 2000 ms safety cap), `placement`
  (anchor↔rect↔monitor clamp, 25 px margin), `text` (cosmic-text logical
  metrics — the spike's double-scale defect fixed and regression-pinned),
  `ui` (CPU UI-layer raster: SDF rounded panels, re-raster only on layout
  key change), `gpu` (quad pipeline, 256-byte uniform slots), `window`
  (event loop + timer-thread/proxy repaint discipline + drag + debounced
  anchor persist).
- Real bugs found & fixed during verification: WGSL struct separators
  (startup abort); epoch-clock phase saturation → wrapping-mod-2³² phase
  math (repaint storm on fresh core — pinned by tests); E0382 in the bin's
  anchor callback (Arc-clone fix).
- Smoke evidence: idle ≈1.1–1.2 paints/s, working 7.0/s (137 ms), waiting
  6.0/s, one-shots return to prior cadence with 4 s pill; `pet.say` paints
  within one frame via the Wake path; bubble auto-hides while state
  persists; NO repaint storms (30+ s windows).
- Persistence gate: `pet.react waiting` held through a 313 s windowed run
  (status still `waiting`+Waiting pill — the headline fix, now proven end
  to end). User drag → anchor persisted to config (1233, 884); relaunch
  restored the exact derived window rect (1073, 588, 320×296).
- Human QA (user, on screen): transparency/on-top/no-Dock ✓, drag ✓,
  pill/bubble appearance ✓. A reported "pill right of cat body" was
  investigated with an env-gated `FASTPETS_DEBUG_SPRITE_RECT=1` magenta
  rect overlay + offline ink-bbox/centroid analysis of every atlas cell:
  geometry is exact (all cells bbox-centered ±2 px; pill text L17/R18 in
  panel) — verdict: visual perception from the waiting pose's asymmetric
  body mass. The debug border ships as a QA aid; the real-path centering
  check became a regression test.
- Known residue (for 07): a never-re-anchored looping state glitches one
  frame per 49.7 days (u32 phase wrap) — a startup re-anchor in
  `fastpets-state` would remove it; default anchor uses the first monitor
  winit reports (macOS lists primary first).

## Addendum (2026-11-02): ink-metrics pill placement

**User-requested after the perception investigation above**: the pill no longer centers on the geometric cell — it centers
on the ink.

- `fastpets_pet::InkMetrics::compute(atlas, layout)` — per sprite state
  (animated columns only; V2's neutral pose col cannot skew idle):
  `center_x` = alpha-weighted centroid, summed alpha-map across frames
  (mass-weighted average); `top_y` = MINIMUM first-ink row across frames
  (collision-free by construction: no animated frame's ink can reach the
  pill). Fallbacks: 96.0 / 0.0 for empty rows. `InkMetrics::geometric()`
  reproduces the old behavior exactly.
- `pet_layout` takes `&InkMetrics`: pill x += (center−96)×scale (window
  clamp unchanged), pill bottom = sprite.y + top_y×scale − STACK_GAP;
  bubble follows both offsets (also in the pill-less case); debug border
  and sprite rect untouched.
- Builtin Hoodie Cat measured: waiting center 91.99 (leans left ~4 px),
  idle 92.53, running 96.02; top_y 6–7 px — subtle there, but leaning
  folder pets now center correctly by construction.
- 11 new pet tests (synthetic atlases: weighting, mixed-frame tops,
  frames-count respected, empty fallbacks, real-atlas sanity) + 6 new
  render tests (offset math, clamp at margin, no-overlap invariant,
  bubble follows, debug border unaffected); 45+45 tests green, xtask
  exit 0. User verified on screen: "Looks right, better."
