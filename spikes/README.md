# Plan 02 rendering-stack spikes

Two standalone cargo projects (each with an empty `[workspace]` table so they
stay OUT of the fastpets root workspace and get their own `target/`):

- `eframe/`      — spike A: eframe/egui (default renderer; since eframe 0.35
  that is **wgpu** — `glow` is opt-in now).
- `winit-wgpu/`  — spike B: winit 0.30 + wgpu 30 + cosmic-text 0.19.

Both draw the openpets default Hoodie Cat atlas (1536×2288, 8×11 cells of
192×208) — `running` state, row 7, 6 frames, 820 ms loop — bottom-center of a
400×420 transparent borderless always-on-top non-activating window, with a
"Working" pill above the sprite.

## Running (from each spike dir)

```sh
cargo build --release

SPIKE_SECONDS=8 ./target/release/spike-<name>            # animating, quits after 8 s
SPIKE_PAUSE=1  SPIKE_SECONDS=8 ./target/release/...      # frame 0 only, no repaints
SPIKE_NOPILL=1 SPIKE_SECONDS=8 ./target/release/...      # no pill
```

Everything is logged to stderr, one line per event: `SPIKE start`, `POLICY`,
`RENDERER`/`ALPHA`, `TEX uploaded`, `TEXT` (B), `READY`, `PAINT <seq> t=<ms>
col=<c> pill=<0|1>` per presented frame, `STATS t=<s> paints=<n>` each second,
`SUMMARY paints=<n> uptime_ms=<ms> fps_eff=<f>` at exit.

Keep the mouse off the parked window (bottom-left) during measurements:
egui repaints on hover input by design; spike B ignores mouse events.

## Quick evidence (Apple M4 Pro, 1512×982@2x, 120 Hz, 2026-11-02)

| scenario (8 s) | A eframe paints | B winit-wgpu paints |
|---|---|---|
| animating | 66 (fps_eff 8.18, steady 7–8/s) | 59 (fps_eff 7.37) |
| paused    | 5–8, all < 70 ms, then 0 | 1, then 0 |
| no pill   | 63 (7.81) | 59 (7.37) |

- cold `cargo build --release`: A 34.0 s → 15.8 MB; B 31.5 s → 12.7 MB
- `lsappinfo info -only ApplicationType <pid>` → `UIElement` for both
- A: renderer = eframe-wgpu (default); B: alpha mode `PostMultiplied`
  (macOS Metal granted `[Opaque, PostMultiplied]` — NO PreMultiplied)

Full findings: see the build report for plan 02 and the outcome section the
orchestrator appends to `plans/02-render-stack-spike-plan.md`.
