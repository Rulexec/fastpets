# Plan 05 — State Model (persistent, no expiry)

> The core product fix lives here: pet state **persists until a client
> changes it** — no 4 s transient expiry, no 120 s badge expiry, therefore
> no heartbeat/retrigger. Bubbles are the only thing that auto-hides.
> Pure crate `fastpets-state`. Target milestone: **M2**.

## Behavior decisions

- **No expiry**: a looping reaction persists until a client changes it;
  the pill persists with the state.
- One-shot reactions (success/error/waving/celebrating) are a temporary
  *overlay* on top of the persistent reaction (see below).
- Say bubble: 4 s base / 5 s success·error, +70 ms/char, cap 12 s.
- A finished finite overlay falls back to the **persistent reaction**,
  not to idle.
- Bubbles carry client text only — no random speech message pools, i18n,
  voice slots, or arbiter queues.

## Model

```rust
pub struct PetCore {
    persistent: Reaction,          // default Idle; changed ONLY by apply_react
    persistent_since_ms: u64,      // animation phase anchor for the looping anim
    overlay: Option<Overlay>,      // one-shot reaction on top of persistent
    bubble: Option<Bubble>,        // the say popup
    visible: bool,                 // set by renderer presence (headless → false)
}

struct Overlay {
    reaction: Reaction,            // one-shot only (waving/success/error/celebrating)
    started_at_ms: u64,
    anim_until_ms: u64,            // duration × iterations from the sprite table
    pill_until_ms: u64,            // started_at + 4000  (normal-badge TTL)
}

struct Bubble {
    message: String,
    started_at_ms: u64,
    duration_ms: u32,              // policy below
}
```

`Reaction` and looping/one-shot classification come from `fastpets-pet`
(`sprite_state_for_reaction` + iterations). All time is an injected
`now_ms: u64`; `PetCore` contains **no timers and no `std::time`** — it is
advanced explicitly by its owner (renderer loop, or the 250 ms headless
ticker). This makes every behavior below deterministic and testable.

## Command application

```rust
pub enum PetCommand { React { reaction: Reaction }, Say { message: String, reaction: Option<Reaction> } }

impl PetCore {
    pub fn apply(&mut self, now_ms: u64, cmd: PetCommand) -> ApplyOutcome;
    pub fn advance(&mut self, now_ms: u64) -> Vec<Transition>;  // expiry events, for logging
    pub fn snapshot(&self, now_ms: u64) -> PetSnapshot;         // for status API + rendering
    pub fn next_deadline_ms(&self, now_ms: u64) -> Option<u64>; // earliest future state change
}
```

### `apply` — React(reaction)

- **Looping reaction** (idle, thinking, working, editing, running, testing,
  waiting):
  - If `reaction == persistent` and there is no overlay → **no-op**
    (returns unchanged; critical: `persistent_since_ms` must NOT move, so
    the animation phase does not reset — this is what makes repeated
    re-sends harmless and lets the agterm heartbeat be deleted).
  - Else: `persistent = reaction`, `persistent_since_ms = now_ms`,
    clear any overlay (a new state supersedes a stale one-shot).
- **One-shot reaction** (waving, success, error, celebrating):
  `overlay = Overlay { reaction, started_at_ms: now_ms,
  anim_until_ms: now_ms + animation_ms(def), pill_until_ms: now_ms + 4000 }`.
  `persistent` is untouched. Re-applying the same one-shot **restarts** it
  (explicit re-trigger means the client wants the flourish again).

### `apply` — Say(message, reaction?)

- `bubble = Bubble { message, started_at_ms: now_ms, duration_ms: bubble_duration_ms(&message, reaction) }`
  — a new bubble **replaces** the previous one (last-wins, so a client
  that bubbles twice quickly never stacks).
- If `reaction` is present, run the React rules above *first*, then set the
  bubble. A looping reaction in a say persists after the bubble dies
  (e.g. `say("deploy finished!", working)` → bubble 4–12 s, pet stays
  Working indefinitely — agterm's exact pattern).

### Bubble duration policy (ported from `pet-transient-policy.ts`)

```
base = 5000 if reaction ∈ {success, error} else 4000
duration_ms = min(12000, max(base, chars_count(message) * 70))
```

### `advance(now_ms)` — the only "timers" in the system

- Drop `overlay` when `now_ms >= pill_until_ms` (the anim fallback at
  `anim_until_ms` is a *derivation* concern, below — no state needed).
- Drop `bubble` when `now_ms >= started_at_ms + duration_ms`.
- Return `Transition::OverlayExpired / BubbleExpired / None` for logging.
- **There is no code path that touches `persistent`.** That is the
  invariant this whole project exists for; the test below pins it.

### `snapshot(now_ms)` — derivation for render + status

- `sprite`: overlay active and `now_ms < anim_until_ms` →
  `sprite_state_for_reaction(overlay.reaction)`, phase anchored at
  `overlay.started_at_ms`; else →
  `sprite_state_for_reaction(persistent)`, phase anchored at
  `persistent_since_ms`.
- `pill`: overlay → `label(overlay.reaction)`; else `label(persistent)`
  where `label(idle) == None`.
- `bubble`: message text if not expired.
- `state.reaction` for the status API: overlay's reaction while overlay
  active (that's what the user sees), else persistent.

Label table (ported from `getStatusBadge`, English only):

| Reaction | Label |
|---|---|
| thinking | Thinking |
| working, running | Working |
| editing | Editing |
| testing | Testing |
| waiting | Waiting |
| success, celebrating | Done |
| error | Oops |
| waving | Hi |
| idle | — |

### `next_deadline_ms(now_ms)`

Earliest of: overlay `anim_until_ms` (sprite visibly changes), overlay
`pill_until_ms`, bubble end. `None` when nothing is pending (steady looping
state, no bubble) — the renderer then schedules only sprite frames.

## Sharing: `PetHandle`

```rust
pub struct PetHandle {
    core: Mutex<PetCore>,
    snapshot: arc_swap::ArcSwap<PetSnapshot>,   // cheap lock-free reads for status
    wake: Box<dyn Fn() + Send + Sync>,          // renderer wake-up, injected
}
```

- `apply` (server threads): lock, `core.apply`, `core.advance` (fold in
  immediate expiries), publish snapshot, call `wake()` outside the lock.
- `advance_and_snapshot` (renderer each repaint, headless ticker): lock,
  `core.advance`, publish if changed, return snapshot.
- `Wake` implementations live in `fastpets-render` (eframe:
  `ctx.request_repaint()` — thread-safe; winit: `EventLoopProxy::send_event`)
  and a no-op in headless. `fastpets-state` itself stays GUI-free.

## Tasks

1. `PetCore` + `PetCommand` + policies with unit tests:
   - **persistence**: `react(working)` then `advance(now + 24 h)` → still
     working, pill Working, sprite Running (the regression this project
     exists for);
   - **idempotent react**: `react(working)` at t0, again at t0+1000 →
     `persistent_since_ms` unchanged (phase continuity);
   - **one-shot overlay**: `react(success)` over persistent working →
     sprite Jumping until `anim_until` (1680 ms), pill Done until +4000 ms,
     then sprite/pill return to Running/Working with phase anchored at
     t0 (not restarted);
   - one-shot restart on repeat; overlay superseded by new looping react;
   - bubble durations: `"hi"` → 4000; 100 chars → 7000; 300 chars →
     12000 cap; success-reaction 1-char → 5000;
   - bubble replace resets the clock; bubble expiry at exact boundary;
   - `next_deadline` ordering (min of pending, None in steady state);
   - snapshot `state.reaction` reflects overlay while active.
2. `PetHandle` with a fake wake (AtomicUsize counter) — apply publishes a
   fresh snapshot and wakes exactly once per command; concurrent
   apply+advance under `loom`-style stress is overkill — a 8-thread
   hammer test with assertions on snapshot consistency suffices.
3. Headless ticker (in the bin crate): thread calling
   `advance_and_snapshot(now)` every 250 ms while `--headless`.

## Verification

- `cargo test -p fastpets-state` green; clippy clean; no `std::time`
  imports inside the crate (grep-enforced in review).

## Out of scope

- Queued/stacked bubbles — one bubble, last wins.
- Speech message pools, reaction-triggered random phrases, locale pools.

## Outcome (2026-11-02)

**Complete — M2 green.** 21 tests in `fastpets-state`
(+15 bin), clippy/fmt clean, zero `std::time`/`Instant`/`SystemTime` matches
in the crate (rg-verified).

- All plan semantics pinned by tests: 24 h persistence; idempotent react
  never moves `persistent_since_ms` (and is NOT a no-op while an overlay is
  up); one-shot overlay lifecycle incl. phase-anchor assertion (sprite falls
  back to the persistent loop anchored at its original t0); restart +
  supersede; bubble durations incl. Unicode-scalar counting; boundary
  expiry; deadline ordering; wake-exactly-once; 8-thread hammer; advance
  can never touch `persistent` (test-named).
- Bridge to the two Reaction enums as free fns (`pet_reaction` /
  `protocol_reaction`) — orphan rule forbids `From` between two foreign
  types in a third crate; all-11 roundtrip tested.
- `PetHandle::next_deadline_ms` added (renderer needs it through the
  handle); `set_visible` neither wakes nor advances (snapshot derivation is
  pure in `now`).
- Headless runs the REAL state machine now (stub deleted): 250 ms ticker,
  status shows `label:"Working"` surviving ≥ 24 ticker advances with no
  expiry, `pet.say` with reaction works (smoke transcript in the repo
  history / plan-05 verification).
- One-shot pill window = 4000 ms (`ONE_SHOT_PILL_MS`), the
  normal-badge TTL; busy-badge 120 s TTL deliberately absent (the fix).
