# fastpets — Grand Plan

> A native Rust desktop pet driven over a TCP API, rendering
> OpenPets-format spritesheet graphics, showing the current state name, and
> popping up finished/blocked task bubbles — **without** the state-expiry
> problem that forces clients to heartbeat-retrigger reactions.

## Why

- **Performance.** An Electron-based pet window costs real CPU/GPU
  (viewport/strip transforms, JS sprite stepper, infinite CSS animations):
  a reference Electron pet measured **~9.1% total @ 120 Hz** for an
  idle-animating pet (~51% before its own perf pass). A native app
  presenting a 192×208 quad at sprite cadence (~1–8 fps) should sit at
  **< 1%**.
- **State persistence.** Expiring reactions force workarounds on every
  client: when the transient display expires after 4 s and the busy status
  badge after **120 s**, a watcher such as `openpets-agterm` must re-apply
  the mood every 100 s ("heartbeat") — and the pet silently falls back to
  idle if the heartbeat dies. In fastpets,
  **state persists until a client changes it**. No heartbeat, no retrigger.
- **Scope.** We use: TCP API (`pet.react` / `pet.say` / `status`), frame
  animation of the current state, state-name display, finished/blocked
  popups. We do not use: plugins, wardrobe, chat, roaming, gaze, catalog,
  multi-pet leases, Control Center.

## Product requirements

1. **TCP API** — line-delimited JSON over TCP, simplified for our use case
   (fastpets-remote v1, see `04-tcp-api-plan.md`). The openpets-agterm
   watcher will be adapted after the implementation lands (plan 07).
2. **Frame animation of current state** — OpenPets spritesheet atlas format
   (WebP or static SVG), 192×208 frames, 8 columns, V1 9-row / V2 11-row
   layouts, per-state row/frames/duration/iterations table ported verbatim.
3. **Current state name display** — persistent status pill above the pet
   while state ≠ idle (Working / Waiting / Thinking / …).
4. **Popups** — speech bubbles for finished/blocked tasks (`pet.say`),
   auto-dismissing, exactly-once semantics owned by the client (as today).
5. **No state expiry** — the core fix. `pet.react(working)` keeps the pet in
   working until another `react` arrives. Bubbles still auto-hide (that is
   their job); state never does.
6. **macOS first.** Keep everything above `winit`-compatible so a Linux/X11
   port stays possible.

## Non-goals (explicitly out)

- No plugin platform, no wardrobe/outfits, no activities strips, no roaming /
  throw physics / gaze tracking, no chat or voice, no Control Center UI, no
  multi-window pets, no i18n (English labels only), no catalog
  fetching, no IPC Unix-socket protocol — TCP only.
- No wire compatibility with the legacy protocol the agterm adapter spoke
  (decided 2026-11-01: simplify to our use case; adapt the adapter afterwards).

## Architecture

One binary, one process. TCP server thread(s) + main-thread window/event
loop, connected by a command channel; state published through a shared
snapshot for `status` reads.

```
┌───────────────────────────── fastpets (single binary) ─────────────────────────────┐
│                                                                                     │
│  TCP listener thread          command channel            main thread: event loop    │
│  ┌───────────────────┐   PetCommand::React / Say   ┌──────────────────────────────┐ │
│  │ fastpets-server   │ ──────────────────────────► │ state machine  (fastpets-    │ │
│  │ NDJSON, 1 req/conn│                             │  state, owns pet state)      │ │
│  │ token auth, limits│ ◄────────────────────────── │  - persistent reaction       │ │
│  └───────────────────┘  Arc<RwLock<PetSnapshot>>   │  - one-shot overlay + timers │ │
│         reads for status │  (status reads only)    │  - bubble lifetime           │ │
│         ▲                │                         │        │ frames to draw      │ │
│  ┌──────┴───────┐        │                         │        ▼                     │ │
│  │ fastpets-    │        │                         │  renderer (eframe or winit+  │ │
│  │ protocol     │        │                         │  wgpu — spike decides)      │ │
│  │ pure parse/  │        │                         │  sprite stepper, pill,      │ │
│  │ validate     │        │                         │  bubbles, atlas texture     │ │
│  └──────────────┘        │                         └──────────────────────────────┘ │
│                                                                                     │
│  fastpets-pet (pure): pet.json + atlas decode + state table — used by renderer      │
│  fastpets (bin): config, wiring, CLI subcommands, logging                            │
└─────────────────────────────────────────────────────────────────────────────────────┘
```

### Crate layout

| Crate | Depends on | Responsibility |
|---|---|---|
| `fastpets-protocol` | — (serde only) | fastpets-remote v1 request/response types, validation, error codes, reaction enum. Pure, no I/O. |
| `fastpets-pet` | `image`, `resvg` | `pet.json` parsing, atlas layout model (V1/V2), spritesheet decode to RGBA, reaction→sprite-state mapping, state table, frame timing math. Pure. |
| `fastpets-server` | protocol | TCP server: accept loop, framing, auth, rate limit, dispatch to state via channel + snapshot. |
| `fastpets-state` | protocol, pet | Pure state machine: persistent reaction, one-shot overlay, bubble model + clock-injected timers. |
| `fastpets-render` | pet, state | Window + rendering stack (spike-dependent), sprite stepper, pill/bubble drawing, position persistence. |
| `fastpets` (bin) | all | CLI (`run`, `token`), config load/save, logging, thread wiring. |

Pure crates (`-protocol`, `-pet`, `-state`) must stay dependency-light and
deterministic (inject clock/rand where needed).

## Plans and how they fit together

| # | Plan | Depends on | Milestone |
|---|---|---|---|
| 01 | `01-scaffold-plan.md` — workspace, crates, deps, config, CLI surface, dev workflow | — | M0 |
| 02 | `02-render-stack-spike-plan.md` — eframe vs winit+wgpu spike, measured decision | 01 (minimal) | M1 gate |
| 03 | `03-pet-format-plan.md` — pet packages, atlas decode, state table port, pet sources | 01 | M1 |
| 04 | `04-tcp-api-plan.md` — fastpets-remote v1 protocol + TCP server | 01, (05 types) | M2 |
| 05 | `05-state-model-plan.md` — persistent state machine, one-shots, bubbles, no expiry | 01, 03 types | M2 |
| 06 | `06-pet-window-rendering-plan.md` — real window, stepper, pill, bubbles, position | 02 outcome, 03, 05 | M3 |
| 07 | `07-integration-and-rollout-plan.md` — wiring, logging, QA, perf validation, agterm migration | all | M4 |

### Ordering and parallelism

```mermaid
flowchart LR
    scaffold[01 scaffold] --> spike[02 render spike]
    scaffold --> pet[03 pet format]
    scaffold --> api[04 tcp api]
    pet --> state[05 state model]
    api --> state
    spike --> render[06 window rendering]
    pet --> render
    state --> render
    render --> rollout[07 integration rollout]
    api --> rollout
```

- **Lane A (rendering):** 01 → 02 → 06. 02 is the 1-day gate; 06 starts only
  after the spike decision is recorded.
- **Lane B (assets):** 01 → 03. Fully parallel with Lane A once the workspace
  exists.
- **Lane C (protocol/state/server):** 01 → 03+04 → 05. 04 and 03 can proceed
  in parallel; 05 needs the reaction types (from 04) and the sprite-state
  table (from 03).
- **Join:** 07 after 06 + 04 + 05.

Two people (or two agent sessions) can run Lane A and Lane C concurrently
after 01 + 03 land; 03 is short and unblocks both 05 and 06.

## Milestones

- **M0 — Skeleton builds.** Workspace compiles, `cargo xtask check`
  (fmt + clippy + test) green, empty crates with doc comments, config file
  format defined. (01)
- **M1 — Assets + decision.** Any pet folder in the supported format decodes to RGBA frames
  and the state table drives a frame-index sequence (pure tests); render
  stack decided from spike measurements, recorded below. (02, 03)
- **M2 — Headless pet.** `fastpets --headless` serves the TCP API; protocol
  tests green; state machine tests green (persistence > any duration, no
  expiry timers). (04, 05)
- **M3 — Visible pet.** Window shows the bundled Hoodie Cat animating current
  state, pill label, say-bubbles; state changes visible over TCP in real
  time; drag + position memory. (06)
- **M4 — Daily driver.** QA checklist passes, perf targets met, agterm
  adapter migrated, login autostart documented. (07)

## Decision log

| Date | Decision | Rationale |
|---|---|---|
| 2026-11-01 | Rust, single binary, std-thread TCP server (no tokio for v1) | 1 req/connection at ~1–3 req/min; async runtime is unearned complexity. Revisit only if we add streaming/push. |
| 2026-11-01 | Simplified `fastpets-remote` v1 protocol, not a clone of the legacy protocol | User decision: adapt `openpets-agterm` later instead of carrying the legacy content-regex validation, scopes, and pairing store we do not need. Envelope stays NDJSON + one-request-per-connection so the adapter port is trivial. |
| 2026-11-01 | Reactions keep the format's 11-value enum and reaction→animation mapping | Zero-cost animation parity with existing pet atlases and with agterm's mood model (`blocked → waiting`, `active → working`, else `idle`). |
| 2026-11-01 | State never expires; bubbles do | Root fix for the heartbeat problem. Legacy badge-expiry (`120_000` ms) semantics deliberately dropped. |
| 2026-11-01 | macOS first | User + agterm are macOS. winit keeps the Linux door open. |
| 2026-11-01 | Pet sources: own dir → openpets installed dir → bundled built-in | Reuse the MIT-licensed default Hoodie Cat atlas (1536×2288 V2) as always-works fallback; also read `~/Library/Application Support/openpets/pets/<id>/`. |
| 2026-11-02 | Render stack: **winit 0.30 + wgpu** (spike B) | Both candidates passed all hard requirements (transparency / always-on-top / no Dock icon verified by user eyeball 2026-11-02; `lsappinfo` ApplicationType=UIElement both). wgpu was cheaper on every measured scenario: animating 0.50–0.61% vs 0.59–0.75% CPU, idle floor 0.00% (0 paints) vs 0.11%, event-agnostic (egui repaints on any cursor input over the window). User directive: "stick with wgpu". egui's free text was compelling (its pill rendered correctly; the wgpu spike's cosmic-text pill had a scale bug the user spotted) — plan 06 therefore budgets cosmic-text integration (correct px scale, pill sizing, bubble word-wrap) as a first-class task. Full numbers: `SPIKES.md`, `plans/02-render-stack-spike-plan.md` Outcome. |
| 2026-11-02 | Pill/bubble placement on **ink metrics**, not the geometric cell | User-directed after a perception investigation (waiting pose reads left-leaning): pill centers on the alpha-weighted ink centroid (averaged over the state's animated frames) and hugs the top ink edge (min over frames → collision-free). `fastpets_pet::InkMetrics`; builtin cat effect ≈4 px. |
| 2026-11-02 | agterm keeps **both integrations** — openpets legacy + fastpets behind a flag (e.g. `--fastpets` / config field) | User directive (amends plan 07's migration section): do not delete the openpets client; add the fastpets backend alongside. Heartbeat/sanitizer/generic-fallback remain in the openpets path; the fastpets path drops them (state persists, no content regexes). Switching is reversible while both run in parallel (plan 07's sequencing: fastpets on a separate port until openpets is retired). |
| 2026-11-02 | Default port **18420 → 18421** | The 18420 match (plan 01) assumed fastpets would be the only pet; another pet's listener already holds that port and fastpets refused to boot (bind conflict). New default = 18421 so the pets coexist; existing configs pin the port explicitly and need a one-time hand-edit (the user's was migrated). agterm's example fastpets block already used 18421. |

## Performance targets (validated in 07)

| Metric | fastpets target | Measured (2026-11-02, release) |
|---|---|---|
| Total CPU, idle-animating pet @ 120 Hz | **< 1%** | 0.84% working (7.3 fps) / 0.04–0.28% idle-anim |
| Total CPU, fully idle (no bubble, no anim changes) | **< 0.3%** | 0.18% (reduced-motion floor) |
| Wakeups/s while idle-animating | sprite-cadence only (~1–8/s) | csw proxy: 41/s idle-anim, 20/s floor; powermetrics/root unavailable |
| RSS | **< 120 MB** (hard cap: 200 MB) | 112 MB plateau |
| `pet.say` end-to-end latency (loopback) | — | **< 50 ms** | median 5.7 ms, max 7.2 ms |

## Risks

- **Transparent always-on-top non-activating window on macOS** — the riskiest
  platform bit; both spike candidates must prove it before commitment
  (winit `with_transparent` + `WindowLevel::AlwaysOnTop` + accessory
  activation policy via `objc2-app-kit`).
- **egui repaint discipline** — must be on-demand (`request_repaint_after`);
  a hidden continuous repaint loop would sink the whole point. Spike must
  verify with wakeups measurement, not just CPU.
- **Text rendering effort on wgpu path** — if the spike picks winit+wgpu,
  budget cosmic-text integration explicitly in 06.
- **Atlas decode quirks** — WebP-with-alpha and static-SVG profiles are
  pinned strictly (exact dimensions, single image); 03 ports the
  checks as tests.

## Companion client to adapt

- Client to migrate: repo `openpets-agterm` (`src/openpets.js`
  transport, heartbeat in `src/index.js`).
