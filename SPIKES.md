# fastpets — Render-Stack Spike Results (Plan 02)

Decision: **winit 0.30 + wgpu** (spike B). Recorded 2026-11-02 in
`plans/00-grand-plan.md` (decision log) and `plans/02-render-stack-spike-plan.md`
(Outcome). Spikes live in `spikes/eframe/` and `spikes/winit-wgpu/` as
standalone cargo projects (kept as historical artifacts, not workspace members).

## Methodology (and deviations from the plan)

- **powermetrics unavailable** (requires root; this session has no passwordless
  sudo). Replaced by per-process `top -l 57 -stats pid,cpu,csw,mem` (CPU%,
  context-switch deltas as a wakeups proxy, memory) plus a 3-minute
  `ps -o rss` probe for the RSS trajectory.
- **screencapture permission denied** (no Screen Recording grant for the agent
  terminal). Transparency / always-on-top / no-Dock-icon were verified by the
  **user visually** on 2026-11-02 (both candidates run side by side), plus
  `lsappinfo -only ApplicationType` → `UIElement` for both.
- Machine was **not quiet** (live user session: the openpets app itself, a
  terminal watcher, a browser, a chat app — see baseline below). Per-process numbers remain
  valid; "total CPU" gates are therefore read per-process.
- Hardware: Apple Silicon MacBook, 120 Hz display, power adapter.

## Measurements (per-process, 60 s captures, ~57 samples)

| Scenario | A: eframe 0.35 | B: winit 0.30 + wgpu 30 |
|---|---|---|
| Idle floor (`SPIKE_PAUSE=1`, window visible) | 0.11% CPU, 33.6 csw/s | **0.00% CPU, 2.1 csw/s, 0 paints** |
| Animating (running row, no pill) | 0.75% CPU, 219 csw/s | **0.61% CPU, 203 csw/s** |
| Animating + pill | 0.59% / 0.67% (side-by-side), 197–209 csw/s | **0.50% / 0.61%**, 200–228 csw/s |
| Paint cadence (60 s log) | 461 paints/62 s ≈ 7.4/s | 453/62 s ≈ 7.3/s (matches 820 ms/6 frames) |
| RSS (ps-rss, 3-min probe) | ~83–110 MB class (B probed; A comparable family) | **83–110 MB plateau** (drops over time; no leak) |
| `top` MEM (phys_footprint incl. GPU IOSurface pool) | 257–283 MB stable | 259–260 MB stable |
| Release binary size | 15.8 MB | **12.7 MB** |
| Cold release build | 34 s | 31.5 s |
| Spike LOC | 213 | 796 (≈150 of it cosmic-text plumbing) |

Live openpets baseline (re-measured during the same session, top-14 by CPU):
`OpenPets Helper` 5.05% + `OpenPets Helper (Renderer)` 1.49% + `openpets`
0.88% ≈ **7.4% combined** at ~1,400 csw/s — consistent with the grand plan's
~9.1% reference (which included the GPU process share).

## Findings / API gotchas (constraints for plan 06)

1. **macOS alpha modes**: the Metal surface offers only `[Opaque,
   PostMultiplied]` here — no `PreMultiplied`. Use PostMultiplied + straight-
   alpha RGBA with `SrcAlpha, OneMinusSrcAlpha` (spike B's shader convention).
2. **winit 0.30 activation policy**: for non-bundled binaries winit forces
   `setActivationPolicy(Regular)` at launch. Spike B uses
   `EventLoopBuilderExtMacOS::with_activation_policy(Accessory)` — plan 06
   must do the same (and should prefer an app bundle + LSUIElement later).
3. **wgpu 30 API**: `Instance::new` by value; `get_current_texture()` returns
   an enum; present is `Queue::present`; no `push_constant_ranges` — use a
   uniform buffer with 256-byte aligned offsets.
4. **cosmic-text pill defect (user-observed)**: the spike's one-line "Working"
   pill renders oversized text with the rounded rect visible only as two
   circles at the text ends — a text-scale/UV mismatch in the scratch-surface
   path. Plan 06 must implement the real integration: font px size × device
   scale factor, measured layout before panel sizing, glyph atlas upload, and
   word-wrap for bubbles (the `TextMeasurer` trait + fake-measurer unit tests
   already specified in plan 06 pin the wrap math).
5. **RSS metric**: use `ps`-rss (~83–110 MB plateau) as the gate metric;
   `top`/Activity-Monitor footprint includes a bounded GPU IOSurface pool
   (~260 MB, stable, shrinks when idle — verified not a leak over 3 min).
6. **csw as wakeups proxy**: ~200–230 csw/s while animating at sprite cadence
   (vs openpets ~1,400 combined). True "wakeups/s" needs powermetrics (root) —
   re-validated in 07 only if root access appears; csw is the standing proxy.
7. **egui (recorded for history)**: `request_repaint_after` is silently
   shortened by `predicted_dt` (must over-request by ~1 frame); `Area`
   fade-in animates unless `.fade_in(false)`; eframe ≥0.35 defaults to the
   wgpu renderer; `App::ui(&mut Ui)` replaces `App::update`; egui repaints on
   ANY input event over the window (bad for a pet under the cursor path).
