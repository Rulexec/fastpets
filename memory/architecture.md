# Architecture — crates, contracts, seams, frame loop

Purpose: the structural map and the invariants any change must respect. Read
before touching any crate or crossing a seam. Decision history is in the plans'
Outcome sections; this file records the *current* shape and the *why* that code
comments don't repeat.

## Workspace invariants

- Edition 2024, resolver 3, toolchain pinned `1.93.0` (`rust-toolchain.toml`).
- All external dep versions live in root `[workspace.dependencies]`; crates
  reference `workspace = true`. Adding a dep = edit root table + crate manifest.
- The gate is `cargo xtask check` (fmt --check → clippy `--all-targets
  -D warnings` → `cargo test --workspace`). `cargo check-all` is an alias.
  Keep it green at every commit.
- Purity rules: `fastpets-protocol` has **no I/O,
  no threads, no clock**; `fastpets-pet` no windowing/network; `fastpets-state`
  is **time-free** (`rg "std::time|Instant|SystemTime" crates/fastpets-state/src/`
  must stay empty — clock injected as `now_ms: u64`); `fastpets-server` is
  std-threads only (**no async runtime ever** — decision log 2026-11-01);
  `fastpets-render` is the only crate allowed windowing/GPU deps;
  `fastpets-logs` (plan 12) has **no windowing and no network** and takes
  the clock only as a parameter (`now_ms`), so its tests are deterministic.

## The two Reaction enums (historical accident, deliberate bridge)

`fastpets_protocol::Reaction` is canonical (server/wire side). `fastpets_pet`
has its **own** 11-variant copy (plan-03 scaffold stopgap — pet must not depend
on protocol). `fastpets-state` bridges with free fns
(`pet_reaction` / `protocol_reaction` — orphan rule forbids `From` between two
foreign types in a third crate; all-11 roundtrip is tested). Don't "fix" this
by adding a dependency; it's per the crate contract.

The same rule shaped plan 12: `impl LogSource for ServiceLogStore` is
illegal in the bin (trait from `fastpets-render`, type from
`fastpets-logs`), so the bin bridges with a newtype (`LogView` in
`crates/fastpets/src/service_logs.rs`). Rule of thumb: when a trait and a
type meet in a third crate, use a local newtype or free fns.

## Key seams (who owns what, exact types)

- **Server ↔ state**: `fastpets_server::PetBackend` trait
  (`react/say/status` over protocol result types `ReactOutcome`/`SayOutcome`/
  `StatusInfo`). The BIN adapts `Arc<PetHandle>` to it (see
  `crates/fastpets/src/headless.rs` and `windowed.rs`); fastpets-server never
  depends on fastpets-state.
- **State sharing**: `fastpets_state::PetHandle` = `Mutex<PetCore>` +
  `arc_swap::ArcSwap<PetSnapshot>` + wake callback. `apply` (server threads)
  locks, applies, folds immediate expiries, publishes, wakes **outside** the
  lock, exactly once per call. `advance_and_snapshot(now)` returns
  `(Arc<PetSnapshot>, Vec<Transition>)` — callers log the transitions; renderer
  discards them. `next_deadline_ms` drives repaint scheduling.
- **Wake (TCP → repaint)**: `PetHandle::with_wake` binds at construction,
  BEFORE the winit event loop exists. `fastpets_render::WakeSlot` is the
  late-binding bridge: bin creates slot, binds `WakeSlot::wake_fn` into the
  handle, `run_window` installs the `EventLoopProxy<RenderEvent>` once the loop
  exists. `pet.say` → paint ≈ one frame budget (measured median 5.7 ms).
  `RenderEvent` also carries the plan-08 cursor channels (`CursorMoved` from
  the global monitor, `ProbeCursor`) and the plan-09 menu commands
  (`SetVisible(bool)`, `Quit`) — none of these redraw directly.
- **Wake, second slot (plan 12)**: `WindowOpts.logs_wake` is a second
  `WakeSlot`; its `wake_fn` is the log store's `on_change` callback, so
  one store change sends one `RenderEvent::Wake` — the SAME path as TCP
  applies (one repaint when visible, none while hidden).
- **Server ↔ log store (plan 12)**: `PetBackend::logs_append(params) ->
  Result<LogAppendOutcome, io::Error>`; both bin backends call
  `crate::service_logs::append(&store, params, now_ms)`. The request
  line `service logs appended service=… entries=… warns=… errors=…` is
  logged by the server, never the message text.
- **Log store ↔ render (plan 12)**: `fastpets_render::LogSource`
  (`services`, `lines`, `mark_read`, `clear`, `take_changed`) is the
  window's whole view of the store; the bin implements it on `LogView`.
  `WindowOpts` carries `logs: Arc<dyn LogSource>`, `unread_logs` (one
  lock-free `worst_attention` read per paint) and `logs_wake`.
- **Logs window (plan 12)**: `fastpets-render/src/logs_window.rs` is
  AppKit through `objc2` (cfg-gated, no-op elsewhere, the
  `status_item.rs` pattern); the pure rules are `logs_model.rs`
  (`LogViewModel`, `pane_rows`). One ObjC class (`Controller`) is the
  table's data source, delegate, and the Clear button's target.
  **Discipline: AppKit callbacks never touch the store on the callback
  stack** — a row click and Clear push `RenderEvent::LogsSelection` /
  `LogsClear` through the proxy and the loop handler calls back in.
  The window is created at the first **Open logs** (`RenderEvent::
  OpenLogs`) and reused: `releasedWhenClosed = NO` + a frame-autosave
  name.
- **Store model (plan 12)**: one append-only `<service>.log` per
  service; the sidecar `_read_offsets.json` keeps a byte offset per
  service (what makes unread state survive a restart). `worst_attention`
  is one atomic byte (red > yellow; plain unseen logs never reach the
  pet). `mark_read` of an already-read service is a **no-op — no changed
  flag, no callback**; without that the window's refresh and the loop's
  wake would chase each other.
- **Visibility (plan 09)**: the macOS status-bar menu
  (`fastpets-render/src/status_item.rs`, cfg-gated no-op like `platform.rs`;
  menu actions push through the proxy from a `define_class!` target) sends
  `SetVisible(bool)`/`Quit`; `window.rs::App::set_visible` is the single
  writer for every side effect — window order, click-through reset on hide,
  `PetHandle::set_visible` sync (making `status.visible` + react/say `shown`
  truthful), and the menu label. No persistence: every launch starts visible;
  hidden-stays-hidden — no auto-show on agent activity
  (decision 2026-11-05).
- **Pill rule (plan 12)**: `ViewOpts.unread_logs: Option<UnreadKind>`
  (only `Warn`/`Error` arrive here) decides the dot. Pet has a pill +
  unread → same pill plus a dot (`dot_color`: yellow `[250,204,21]`, red
  `[239,68,68]`); pet idle + unread → a synthetic white pill
  `PillClass::Unread` labelled **You have unread logs**; no unread →
  nothing changes. The dot widens the pill by `PILL_DOT_DIAMETER +
  PILL_DOT_GAP` and sits at the pill's right edge; the bubble stacks
  above the synthetic pill like any other.
- **Pill placement**: `fastpets_pet::InkMetrics::compute(atlas, layout)` →
  per `SpriteState`: `center_x` (alpha-weighted ink centroid, summed over the
  state's animated frames) + `top_y` (MIN first-ink row across frames →
  collision-free by construction). `InkMetrics::geometric()` = legacy behavior.
  `view::pet_layout` applies both; bubble follows the pill.
- **Config → constructors**: pure crates never read config; the bin translates
  (`crates/fastpets/src/config.rs` is the only reader). `[window]` keys: `x`/`y`
  (anchor), `click_through` (plan 08, default true);
  `[service_logs] dir` (plan 12, optional — default
  `dirs::data_local_dir()/fastpets/service-logs`, the section is omitted
  from a saved config while unset); NO visibility key —
  plan 09 decided every launch starts visible. Config path on macOS:
  `~/Library/Application Support/fastpets/config.toml` (dirs::config_dir — the
  plans' `~/.config` wording was Unix shorthand; README documents both).
  Default port **18421** (18420 stays free for another pet; coexistence decision 2026-11-02).

## Frame loop (the part that makes fastpets cheap)

Per repaint (`crates/fastpets-render/src/window.rs`):
1. `advance_and_snapshot(now)` → layout via `view::pet_layout` (measure text
   BEFORE sizing panels — cosmic-text logical metrics; device scale applied
   exactly once in `LayoutGlyph::physical`).
2. Draw bubble → pill → sprite (back to front). Atlas texture uploaded ONCE;
   UI layer (panels + glyphs, CPU-rasterized) re-rasterized only on a layout
   key change (pill label/class, bubble text, scale factor, size).
3. Next repaint = min(sprite `ms_to_next_frame`, `next_deadline_ms`,
   now + 2000 ms safety cap) via timer thread + `EventLoopProxy`. Reduced
   motion pins the column and drops sprite-cadence repaints (floor = 0.5
   paints/s = the safety cap itself). No other repaint source may exist.
4. Plan 08's cursor channels — the global `NSEvent` monitor
   (`RenderEvent::CursorMoved`), winit `CursorMoved`, the 750 ms
   `ProbeCursor` — NEVER redraw; they only feed the hit test that
   flips `setIgnoresMouseEvents` on state transitions.
5. Plan 09's hidden state (menu Hide Pet): `render()` returns BEFORE
   `set_next_wake` → the timer stays unarmed, so hidden costs ZERO
   paints/wakes (floor = the 1 Hz stats tick; the probe is skipped
   too). `SetVisible(true)`'s single deliberate paint re-arms the
   schedule. Hidden ≠ paused: the state machine keeps advancing over
   TCP; `status`/`shown` report the truth.
6. Plan 12's log wake: the `Wake` handler calls `logs_source.take_changed()`
   once and refreshes the logs window only if it is VISIBLE (at most once
   per burst; a hidden window reads the full state at the next **Open
   logs**). The pet's own repaint needs no extra rule — the wake asks for
   a redraw, and `UiKey.pill = (label, class, Option<Color32>)`
   re-rasterizes the UI layer only when the dot kind CHANGES. Verified
   live: 70 `info` + 5 same-kind `warn` requests after a dot → 0 rasters.

## State semantics that must never regress (all test-pinned)

`PetCore`: looping react equal-to-current with no overlay = **no-op that does
NOT move `persistent_since_ms`** (phase continuity — what lets agterm delete
its heartbeat); different looping react supersedes overlay; one-shots restart
on repeat; `advance` only ever drops overlay/bubble — **no path touches
`persistent`**. Bubble duration `min(12000, max(base, scalars × 70))`, base
5000 for success/error else 4000. Labels: thinking→Thinking, working|running→
Working, editing→Editing, testing→Testing, waiting→Waiting, success|
celebrating→Done, error→Oops, waving→Hi, idle→None.

## Protocol processing order (strict, tested)

parse (invalid_request, id null) → envelope (protocol field → invalid_request;
version → invalid_version) → rate limit (60/min/IP rolling, 1024-peer cap;
unauthentic traffic still burns budget; **`logs.append` has its own bucket —
600 req / 60 s / IP** so a chatty service cannot starve the pet methods) →
auth (SHA-256 both tokens, subtle ct_eq) → method/params (unknown param keys
= invalid_params) → dispatch.
Response ≤ 4096 B; after responding, the server half-closes and drains
(close-with-unread-data sends RST that can eat the response on macOS).

## Logging (bin)

`crates/fastpets/src/logging.rs`: tracing dual layer — blocking daily file at
`~/Library/Logs/fastpets/` (pruned to today+7 at startup) + stderr mirror at
`[log] level`. **Never logged**: token, bubble text (length only), payloads.
Lines: startup (version/pet/bind/scale), pet-resolution warns, one per request
(method/outcome/peer/duration), state transitions, position saved, shutdown,
`service logs stored in <dir>` at startup (plan 12) and one `service logs
appended service=… entries=… warns=… errors=…` per stored batch (counts
only — log message text is a payload and is never logged).

Related: [platform-gotchas.md](platform-gotchas.md) for the macOS/winit/wgpu
behaviors this architecture is built around.
