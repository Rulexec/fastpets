# Plan 02 — Rendering Stack Spike (1-day, decision gate)

> Decide between **eframe/egui** and **winit + wgpu** for the pet window,
> based on measurements — not vibes. This plan blocks 06. Outcome is
> recorded in `00-grand-plan.md` (decision log) and in a spike report
> appended to this file.

## Why a spike

The entire fastpets premise is "native window, near-zero cost". Both
candidate stacks *claim* transparent borderless always-on-top windows and
on-demand repaints, but the failure modes are subtle:

- A hidden continuous repaint loop (egui apps default to reactive mode, but
  a misuse of `request_repaint` or an animation widget silently restores
  60 fps+ rendering).
- Transparency that renders black instead of transparent on macOS
  (alpha-mode mismatch: surface `PreMultiplied` vs `PostMultiplied` vs
  opaque swapchain).
- An always-on-top window that still activates the app / shows in the Dock /
  steals focus on show.
- Text: free in egui; a real integration cost on the wgpu path
  (cosmic-text + fontdb + shaping). The spike must expose that cost, not
  hand-wave it.

## Hard requirements (both candidates MUST pass — else the candidate fails)

1. Transparent window: sprite alpha composites over the desktop, no black
   box, no window shadow.
2. Always-on-top honored on macOS, surviving focus changes to other apps.
3. Non-activating: launching/showing the window does not activate the app,
   no Dock icon, no menu bar. Achieved via NSApplication activation policy
   `Accessory` (`objc2-app-kit` call at startup) — implement in both spikes.
4. On-demand repaint verified: while the sprite is *paused* (spike flag),
   zero GPU presents and ~0 wakeups attributable to the app over 60 s.
5. Frame-paced animation works: sprite advances only at its own cadence
   (820 ms / 6 frames ≈ 137 ms/frame for `running`), verified by a frame
   counter log, not by CPU shape.

## Spike A — eframe/egui

Scratch branch `spike/eframe` in `fastpets-render` (do not merge the dep
into main until the decision).

Build the smallest possible eframe app:

- `ViewportBuilder`: `transparent(true)`, `decorations(false)`,
  `with_window_level(WindowLevel::AlwaysOnTop)`, `active(false)`,
  `resizable(false)`, inner size ~400×420 logical.
- Bundled atlas: copy `default-pet-spritesheet.webp` from the upstream
  project (`apps/desktop/assets/`, MIT) into the spike via `include_bytes!`;
  decode with the `image` crate at startup into an `egui::ColorImage` →
  `TextureHandle`.
- Each frame: pick frame index for the `running` sprite state (row 7,
  6 frames, 820 ms) from elapsed time; draw it with
  `Painter::image(tex_id, rect, uv, WHITE)` using a UV sub-rect — prove the
  sub-rect path works (this is the one egui API risk).
- A one-line status pill above the sprite: `egui::Frame::group` + `Label`
  reading "Working".
- Scheduling: `ctx.request_repaint_after(remaining_frame_time)`; verify no
  other repaint source (no `Speed` in animations, no continuous widgets).
- Pause flag (env var `SPIKE_PAUSE=1`): draw frame 0 only and request no
  repaint — measures the true idle floor.

## Spike B — winit + wgpu

Scratch branch `spike/winit-wgpu`.

- winit 0.30 `EventLoop`, window attributes mirroring spike A
  (`with_transparent`, `with_decorations(false)`,
  `with_window_level(AlwaysOnTop)`, `with_active(false)`, `with_resizable(false)`).
- wgpu surface with `CompositeAlphaMode::PreMultiplied` (fall back to
  `PostMultiplied` if the device refuses; record which worked); clear color
  alpha 0; single textured quad with a UV sub-rect for the current frame;
  nearest-neighbor sampler? No — linear is fine at 0.75 scale; record
  visual quality of both at scale 0.75.
- Repaint scheduling: a `Timer` thread sends a wake-up through
  `EventLoopProxy` at the next frame boundary; redraw only on that event
  (and on state change / resize). Verify with a present-count log.
- Text: minimal cosmic-text integration — one line "Working" in the system
  font, rasterized into the same atlas-uploader path. It does not need to be
  pretty; it needs to prove the plumbing (fontdb + edit layout + rasterize +
  upload) so plan 06 can budget it honestly.
- Same pause flag for the idle floor measurement.

## Measurements (both candidates, same methodology)

Hardware: your Apple Silicon Mac, power adapter, 120 Hz display, no other
heavy processes. Baseline first: measure *nothing running* for 60 s, then
the reference Electron pet app with an idle-animating pet (reference
numbers: ~9.1% total CPU).

For each candidate, three 60 s captures:

1. **idle floor** (`SPIKE_PAUSE=1`): no animation, window visible.
2. **animating**: `running` row at ~7.3 fps.
3. **animating + pill** (the realistic steady state).

Capture:

```
powermetrics --samplers cpu_power,gpu_power -i 1000 -n 60      # CPU/GPU %
powermetrics --samplers tasks -i 1000 -n 60 | grep -i fastpets # per-process
top -l 60 -stats pid,cpu,wakeups,mem -pid <pid>                # wakeups + RSS
```

Record: total CPU %, fastpets process CPU %, GPU %, wakeups/s, RSS MB,
binary size, `cargo build --release` time, and total spike LOC.

## Decision criteria

- If a candidate fails any hard requirement and cannot be fixed within the
  spike day → it's out.
- If both pass: pick the one with **lower idle-floor + animating cost**;
  tie-break toward **eframe** (bubbles with word-wrap, rounded panels, and
  layout come free — that is most of plan 06's remaining work) as long as
  it meets the grand-plan targets (< 1% total CPU animating, < 0.3% idle,
  < 120 MB RSS).
- If neither passes → stop, record findings, revisit stack options (winit +
  `softbuffer` CPU composition, or a wgpu layered approach) with the user.

## Deliverables

- Both spike branches pushed (or stashed) with a `SPIKES.md` at repo root
  containing the measurement table.
- Decision entry appended to `00-grand-plan.md` decision log.
- The winner's dependency set added to `fastpets-render/Cargo.toml` on main.
- This file gains an **Outcome** section: chosen stack, measured numbers,
  API gotchas found (alpha mode, drag API, repaint semantics) that plan 06
  must respect.

## Out of scope

- Bubbles with wrapping, state machine, TCP integration — spike is a
  hardcoded sprite + pill only.
- Cross-platform checks beyond "the code doesn't use Windows-only APIs".

## Outcome (2026-11-02)

**Decision: winit 0.30 + wgpu (spike B).** Decision recorded in the grand
plan's log before plan 06 started, as required. Full measurement table and
gotchas: `SPIKES.md` (repo root). Summary:

- Both candidates passed every hard requirement: transparency / always-on-top
  / non-activation (accessory policy, `lsappinfo` → `UIElement`) user-verified
  visually side by side; on-demand repaint verified by paint logs (paused: A
  ~0 paints after startup, B exactly 0; animating: 7.4 / 7.3 paints per second
  at the exact 136.7 ms `running` cadence — no repaint storms).
- wgpu cheaper on every scenario (idle floor 0.00% vs 0.11%; animating
  0.50–0.61% vs 0.59–0.75% CPU; binary 12.7 MB vs 15.8 MB); user directive
  confirmed wgpu. RSS: ps-rss plateau 83–110 MB, no leak (3-min probe);
  top-footprint ~260 MB is a bounded GPU IOSurface pool.
- **Methodology deviations** (machine/session constraints, documented): no
  powermetrics (root unavailable) → per-process `top` CPU + csw deltas +
  `ps` rss probes; no screencapture permission → user eyeball for visual
  requirements; ambient load (the live reference pet app measured as baseline instead:
  ~7.4% combined Helper+Renderer+main vs the plan's ~9.1% reference that
  included GPU share).
- **User-found defect carried into 06**: the wgpu spike's cosmic-text pill
  renders oversized text (rounded rect visible only as two circles at the
  text ends) — a text-scale/UV mismatch. Plan 06 budgets the real cosmic-text
  integration (px font size × device scale, measured layout before panel
  sizing, glyph atlas, bubble word-wrap) as a first-class task; egui's pill
  rendered correctly, so this cost is real, not hypothetical.
- Spike implementation notes for 06: alpha `PostMultiplied` (only
  [Opaque, PostMultiplied] offered on this Mac), straight-alpha blending,
  `EventLoopBuilderExtMacOS::with_activation_policy(Accessory)` (winit
  otherwise forces Regular for non-bundled binaries), wgpu-30 API notes,
  uniform buffer 256-byte alignment — all in `SPIKES.md`.
- Spikes kept as standalone cargo projects under `spikes/` (deviation from
  "scratch branches": lanes B/C ran in parallel on main, branches were not
  usable; `spikes/` are historical artifacts, excluded from the workspace).
- Winner's dep set added to `crates/fastpets-render/Cargo.toml` on main
  (winit, wgpu, cosmic-text, objc2-app-kit), unused-but-pinned until 06 lands.
