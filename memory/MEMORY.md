# fastpets — Project Memory

Entrypoint to the knowledge base. Read this first; then jump to the file your task needs.

## Project in one paragraph

A native macOS desktop pet (Rust, single binary): one transparent always-on-top
winit+wgpu window rendering OpenPets-format spritesheet atlases, driven over a
simplified **`fastpets-remote` v1** TCP API (`pet.react` / `pet.say` / `status`
/ `sessions.report` / `events.subscribe` / `logs.append`, NDJSON, one request
per connection, token auth). The core product property: **reactions
persist until a client changes them** — no 4 s transient expiry, no 120 s badge
TTL, therefore no heartbeat. Built 2026-11-01..12-06 in a sequence of
orchestrated sessions from `plans/00-grand-plan.md` + sub-plans 01–12; every
plan file carries an **Outcome** section (decision history lives there and in
the grand plan's decision log — do not duplicate it here).

## State of things (2026-12-06)

- **v0.1.1 tagged**. M0–M4 complete; plans 05–12 landed on `main`.
- **Plan 08** opaque-pixel dragging + click-through (`hittest.rs`,
  `platform.rs`, config `window.click_through`, default true).
- **Plan 09** macOS status-bar menu (paw icon): **Hide Pet/Show Pet** +
  **Quit fastpets**; hiding parks the whole frame loop while the TCP API
  keeps serving. Gate green + smoke-tested; user QA open (plan 09 T5).
- **Plan 10 (2026-11-20)** Caffeinate While Working: `sessions.report`
  aggregation over all providers, one `caffeinate -ids -w <pid>` child,
  60 s grace, menu checkbox → `[caffeinate] enabled` (off by default).
- **Plan 11 (2026-11-20)** double-click events: `clickchain.rs` (500 ms
  press-to-press, 4 px slop), `EventLog` (cap 64) in the server, and the
  only streaming method `events.subscribe`. fastpets takes no action on
  the click itself.
- **Plan 12 (2026-12-06)** service logs: `logs.append` → one file per
  service in `~/Library/Application Support/fastpets/service-logs`
  (config `[service_logs] dir`), a native **Open logs** window (sidebar
  with unread dots + pane + Clear), and a yellow/red dot in the pet's
  pill. Gate green; live-run evidence recorded in the plan's Outcome
  (wire, files, pill dots, restart). **Open: the hands-on window rounds**
  (row click, Clear, close/reopen, hidden pet) and the `top` idle-cost
  measurement — plan 12 T9.
- All gates green: `cargo xtask check` = fmt --check + clippy `-D warnings` +
  **382 tests**. One known random failure, pre-existing:
  `twenty_concurrent_connections_sixteen_served_four_dropped` (see
  platform-gotchas, socket tests) — rerun once.
- Perf numbers below are from the plan-07..09 era and were **not
  re-measured** for plans 10–12 (working 0.84% CPU, floor 0.18%, RSS
  112 MB, say→paint median 5.7 ms, paint cadence == sprite cadence).
- Deferred honestly (see plan 07 Outcome): 24 h soak / RSS run, sleep/wake
  observation, and the daily-driver transition (fastpets defaults to **18421**;
  18420 stays free for another pet).
- Magenta sprite-rect debug overlay: env `FASTPETS_DEBUG_SPRITE_RECT=1`, default
  OFF. Paint log: env `FASTPETS_PAINT_LOG=1` (DEBUG; also prints every
  `UI layer rasterized` line — the cheap way to see what the pill shows).

## Repo layout

```
crates/fastpets-protocol   # pure: wire types, validation, error codes, Reaction (canonical), LogLevel/UnreadKind
crates/fastpets-pet        # pure: pet.json, atlas decode, verbatim sprite table, InkMetrics
crates/fastpets-state      # pure, TIME-FREE: persistent state machine, PetHandle
crates/fastpets-logs       # pure, clock as parameter: per-service log files, read-offset sidecar (plan 12)
crates/fastpets-server     # std-threads TCP server: blocking accept, rate limit (2 buckets), auth, event log
crates/fastpets-render     # winit 0.30 + wgpu 30 window, cosmic-text UI, frame loop; hittest+platform (08), status_item (09), logs_window (12)
crates/fastpets            # bin: CLI, config, logging, wiring (windowed + headless), service_logs adapter
crates/xtask               # `cargo xtask check` gate (+ `cargo check-all` alias)
plans/00..12-*.md          # grand plan + sub-plans, each with Outcome sections
spikes/{eframe,winit-wgpu} # plan-02 spike apps (historical, standalone projects)
SPIKES.md                  # spike measurements + methodology deviations
memory/                    # this knowledge base
```

## Knowledge index — when to read what

| File | Read it when |
|---|---|
| [architecture.md](architecture.md) | Touching any crate, changing a seam (`PetBackend` / `PetHandle` / `WakeSlot` / `LogSource` / `InkMetrics`), the frame loop or the UI-layer cache key, the pill rule, the `logs.append` pipeline, the config keys, or the dependency/purity and orphan-rule contracts |
| [platform-gotchas.md](platform-gotchas.md) | Any macOS/winit/wgpu/cosmic-text/window behavior, any `objc2` AppKit code (ivars, protocols, `method_id`), verifying a window without screen capture, perf measurement, or socket-test flakiness |

## Key artifacts beyond memory

- `plans/00-grand-plan.md` — architecture, milestones, **decision log** (9
  entries incl. render-stack choice, ink-metrics placement, dual-backend agterm,
  port 18421), measured perf table.
- `plans/0X-*.md` — per-plan specs + Outcomes (what landed, deviations, evidence).
  Plan 12's Outcome lists the deviations from its own design and the open
  manual checks.
- `README.md` — user docs: quickstart (wire examples), CLI/config/protocol
  reference (incl. `logs.append`), perf table, LaunchAgent autostart.
- `SPIKES.md` — eframe vs wgpu measurements, methodology (powermetrics/screencapture
  were permission-blocked; per-process `top` csw + `ps` rss proxies).
- Ported-material provenance is listed in `THIRD_PARTY_NOTICES.md`.
