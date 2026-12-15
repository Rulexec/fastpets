# Plan 11 — Pet Double-Click Events (Provider Subscriptions)

> A double click on the pet becomes a wire event. fastpets detects the
> click and records it with the current mood. Providers subscribe with
> a new `events.subscribe` method: one request, one ack, then fastpets
> pushes each event as its own line on the same connection. No polling
> exists anywhere. The provider decides what the event means; fastpets
> takes no action of its own. The companion client `agterm` subscribes
> and focuses the terminal work that the pet shows: the newest blocked
> session when the pet waits (the next blocked one once it unblocks),
> else the running session, else the window.

## Problem

The user wants this behavior:

- A double click on the pet focuses the agterm work that the pet
  currently represents.
- When the pet shows `waiting` (a blocked session), the double click
  also makes that blocked session the active one.
- When that session unblocks, the next double click picks the next
  blocked session.
- The logic must NOT live in fastpets. fastpets only supplies an API.
  Providers subscribe to double-click events and decide what to do.

Constraints that shape the solution:

- The protocol is request/response: one request per connection, one
  response line, then the server closes. The server has no way to
  push data to a client that sent no request. A subscription must
  extend this shape — deliberately and in one place only.
- The double click is a direct user action. The event must reach the
  provider in a fraction of a second, and the delivery must not burn
  request budget on a cadence. The user direction (2026-11-20) is
  explicit: events travel by push over the transport, not by polling.
- The pet window is transparent and click-through over non-ink pixels
  (plan 08). Presses reach the window only over grabbable ink. winit
  reports no click count and no event timestamps, so fastpets must
  time the presses itself.
- agterm talks to the terminal app only through `agtermctl`. That CLI
  has the needed commands: `session select --target <id>` makes a
  session the active one, and `window select` raises a window.

## Decisions (user, 2026-11-20)

1. **Delivery is a push stream: `events.subscribe`.** One request per
   connection as today. The server answers the ack at once, then
   keeps the connection open and writes one NDJSON line per event as
   it happens. The client never polls and never re-requests. This is
   the only method with a stream answer.
2. **Detection lives in fastpets-render, in a pure module.** Two left
   presses within 500 ms count as one double click (user confirmed
   the fixed threshold). A press that drags the window resets the
   chain. The ink gate is the same gate that drag uses today.
3. **The event carries context, not commands.** Each event has: the
   kind `pet.double_click`, the reaction at click time, the session
   counts at click time (absent in legacy mode), and a sequence
   number. No session ids. The plan-10 log and wire discipline holds.
4. **The event log is a new public type in fastpets-server.** A
   bounded ring with sequence numbers, a mutex, and a condition
   variable. std threads only, the `semaphore.rs` pattern.
5. **`PetBackend` gains one method: `events(cursor)`.** It returns
   the ack cursor plus a reader handle whose `wait_next` blocks until
   events exist or a timeout passes. The server's stream loop drives
   the reader.
6. **The render loop hands the click to the bin through a callback.**
   `WindowOpts.on_double_click`, the `on_anchor` pattern. The bin
   reads the state, builds the event, and pushes it into the log.
7. **Every authenticated subscriber receives every event.** The
   server does not filter. Each provider uses its own data and the
   event context to decide.
8. **The blocked-session pick rule (user, 2026-11-20).** The machine
   keeps the blocked session ids in order, newest first. A double
   click picks the first entry. When a session unblocks, it leaves
   the order, so the next double click picks the next blocked one.
   When no blocked session stays, the pick falls through to the
   active session, then to a plain window raise.
9. **Reconnect with replay.** A dropped connection reconnects with
   the last seen seq; the server replays the missed events from the
   ring (at most 64). The first subscribe sends no cursor and starts
   from now. After a fastpets restart the seq restarts; the client
   sees the cursor move back and resyncs. Events that happened while
   no server ran are lost by design — a click at a dead server is a
   non-event.
10. **Liveness is silent.** The stream loop wakes every 30 s and
    peeks the read side of the socket: a closed peer ends the
    stream, a live peer costs nothing. Nothing crosses the wire. The
    no-heartbeat rule of this codebase concerns pet state and stays
    untouched.
11. **agterm acts with `agtermctl`.** Blocked → `session select
    --target <id>` plus `window select`; active → the same; nothing
    to select → `window select` only. An old server answers
    `unknown_method`; the subscription stops and logs one line. This
    is the sessions-report probe pattern.
12. **The state machine does not change.** fastpets-state stays
    untouched. The event is runtime telemetry, not pet state.

## Design

### 1. Wire — `events.subscribe` (crate `fastpets-protocol`)

Request (auth and envelope as usual):

```json
{"protocol":"fastpets-remote","version":1,"token":"…",
 "method":"events.subscribe",
 "params":{"cursor":41}}
```

`params` may be `{}` or absent — a subscriber without a cursor starts
from now.

Ack response, written at once:

```json
{"id":"req-1","ok":true,"result":{"cursor":41}}
```

Then, one line per event, as the events happen:

```json
{"seq":42,"kind":"pet.double_click","reaction":"waiting",
 "sessions":{"providers":1,"running":1,"blocked":1,
             "completed":0,"idle":0}}
```

- **The stream line is the bare event object** — no envelope. The
  client knows which connection is the event stream and parses
  accordingly: the first line is the ack envelope, every later line
  is an event.
- **Params.** One optional key: `cursor`, an integer ≥ 0 (a JSON
  number without fraction). Unknown keys, floats, negative numbers,
  or strings → `invalid_params`. The request burns rate budget like
  any other method; a stream costs one request for its whole life.
- **Event object.** `seq` grows by one per event within one fastpets
  run. `kind` is a closed set; this plan adds exactly one value,
  `pet.double_click`. `reaction` is the mood at click time. `sessions`
  is the counts object over all providers, present only in sessions
  mode. A client that does not know a kind skips that event.
- **Caps.** One line per event keeps every line near 150 bytes, far
  under the 4096-byte line cap. The log keeps the newest 64 events
  for replay; older events are dropped and their sequence numbers
  stay unused (the cursor heals the gap).
- **Replay rule.** A subscribe with `cursor: n` first streams every
  stored event with seq > n, then continues live. A cursor ahead of
  the server (restart) replays nothing; the ack carries the current
  cursor, which moved back, and the client resyncs.
- New types: `EventKind`, `PetEventWire { seq, kind, reaction,
  sessions }`, `EventsAck { cursor }`, `SubscribeParams { cursor:
  Option<u64> }`, `Call::EventsSubscribe`. Parse, serde, and error
  tests mirror the plan-10 additions.

### 2. Event log and reader (crate `fastpets-server`)

New public module `events.rs`:

```rust
pub const EVENT_LOG_CAP: usize = 64;

pub struct EventLog { /* Mutex<VecDeque<PetEventWire>> + next_seq + Condvar */ }

impl EventLog {
    pub fn new() -> Self;
    /// Record one event; assigns the next seq; drops the oldest entry
    /// over the cap; wakes all readers. Never blocks on a reader.
    pub fn push(&self, kind: EventKind, reaction: Reaction,
                counts: Option<SessionCounts>);
    /// The reader for one subscription: starts after `cursor` (None =
    /// from now) and hands out events in order.
    pub fn reader(&self, cursor: Option<u64>) -> EventReader;
}

pub struct EventReader { /* log handle + last delivered seq */ }

impl EventReader {
    /// Block until at least one event is due, then return all due
    /// events (the replay drains at once). An empty return means the
    /// timeout passed with nothing due. Spurious wakes re-park.
    pub fn wait_next(&self, timeout: Duration) -> Vec<PetEventWire>;
    /// The seq to pass on a reconnect (the last delivered, or the
    /// current latest when nothing was delivered yet).
    pub fn cursor(&self) -> u64;
}
```

Rules:

- `seq` starts at 1 on the first push after launch.
- `reader(None)` starts at the current latest — from now.
- `reader(Some(n))` with `n` ahead of the server (restart) behaves
  like `None` for replay purposes: nothing is due, the stream
  continues live, and the ack reported the real current cursor.
- The push side locks, mutates, and notifies — microseconds. With no
  reader the notify is a no-op, so the idle cost is zero.
- A parked reader thread holds one handler thread and one of the 16
  connection permits. A holder of the token could open 16 streams
  and starve other requests. This is accepted: the single shared
  token already grants full control of the pet. Providers hold at
  most one stream each (README guidance).

### 3. Server: dispatch and the stream loop (crate `fastpets-server`)

- `PetBackend` gains:

  ```rust
  /// Open the event stream for `events.subscribe`: the ack cursor
  /// now, plus the reader the stream loop drives.
  fn events(&self, cursor: Option<u64>) -> (EventsAck, EventReader);
  ```

- The pipeline order does not change: parse → envelope → rate limit →
  auth → params → dispatch. `events.subscribe` passes through it like
  any other method.
- `handle_connection` grows one branch: when the call is
  `Call::EventsSubscribe`, the handler writes the ack line (the
  normal response path), then enters the stream loop instead of
  closing:
  1. `reader.wait_next(30 s)`.
  2. Events due → write one line per event, flush each; continue.
  3. Timeout → liveness peek on the read side: `Ok(0)` or a hard
     error ends the stream (the peer is gone); a would-block means
     alive — loop. Nothing is written and nothing is read from the
     wire.
  4. Any write error ends the stream (broken pipe, reset).
  The loop ends also when the process exits — the stream thread is a
  normal handler thread and dies with the process.
- The existing read timeout and absolute deadline govern the request
  phase only, as today; the stream loop owns its 30 s cadence.
- Logging: the standard request line covers the subscribe (method,
  outcome, peer). One info line when a stream opens and one when it
  ends, with the peer and the reason (peer closed / write failed) —
  no event payloads, per the log discipline.

### 4. Detection (crate `fastpets-render`)

New pure module `clickchain.rs` (no windowing, no clock reads — time
is a parameter, the `schedule.rs` pattern):

```rust
pub const DOUBLE_CLICK_MS: u64 = 500;
pub const DRAG_SLOP_PX: f32 = 4.0;

pub struct ClickChain { /* last clean click, press anchor, drag flag */ }

impl ClickChain {
    /// A left press. Returns true when this press completes a double
    /// click (then the chain resets). The caller gates on ink first.
    pub fn press(&mut self, now_ms: u64) -> bool;
    /// Window movement while pressed. Beyond the slop the press
    /// becomes a drag and the chain resets.
    pub fn moved(&mut self, anchor: (f32, f32));
    /// A release. Commits the press as a clean click unless it
    /// dragged.
    pub fn release(&mut self, now_ms: u64);
}
```

Wiring in `window.rs` (`App`):

- New field `clicks: ClickChain`. New field for the press anchor.
- On `MouseInput` Pressed (left): the ink gate runs first — the same
  condition that gates `drag_window` today (`!
  self.click_through_active() || self.cursor_is_ink()`). A press
  outside the gate resets the chain. A press inside the gate calls
  `clicks.press(now_ms())`; on `true` the App calls
  `(self.opts.on_double_click)()`. The existing `drag_window` call
  stays — a double click still starts a drag when the mouse then
  moves (macOS behaves the same way).
- On `Moved` while `pressed`: feed `clicks.moved(self.last_anchor)`.
- On `MouseInput` Released: `clicks.release(now_ms())`.
- The double-click path never calls `request_redraw`. The input
  events never repaint rule holds.
- `WindowOpts` gains `on_double_click: Box<dyn Fn() + Send + Sync>`.
- Hidden mode: the window is invisible, so no press arrives and no
  event fires. Nothing to gate.
- The pill and the bubble count as ink (plan 08), so a double click
  on them counts as a double click on the pet.

### 5. Bin wiring (crate `fastpets`)

- `windowed.rs`: create `Arc<EventLog>`. The `WindowedBackend` gains
  an `events` field; its `PetBackend::events` impl calls
  `self.events.reader(cursor)` and answers with the ack cursor. The
  `on_double_click` closure captures the log and the
  `Arc<PetHandle>`: it reads `persistent_reaction()` and
  `session_tally()`, pushes one event, and logs one info line
  (`pet double-click (reaction=…, counts=…)`; counts say `legacy` in
  legacy mode). No config key, no CLI flag.
- `headless.rs`: the same backend impl over its own log. There is no
  window and no callback, so the log stays empty and every stream
  stays silent. The API stays uniform.

### 6. Companion client (repo `openpets-agterm`)

- `fastpets.js`, new export `subscribeEvents({ config, onEvent,
  onOpen, onError })` → `{ stop() }`:
  - One persistent connection: send `events.subscribe` (with the
    last cursor when reconnecting), parse the first line as the ack
    envelope (`ok:false` → `onError` with the code, then close),
    then parse every later line as a bare event object and hand it
    to `onEvent`. The response timer covers the ack only; after the
    ack no timer applies.
  - `stop()` destroys the socket; socket errors and EOF call
    `onError` once; the caller decides about reconnecting.
  - `ALLOWED_METHODS` gains `events.subscribe` for the plain send
    path.
- `index.js`, the stream supervision (fastpets mode only; it does not
  go through petsay — it is not a pet command, the `reportSessions`
  pattern):
  - Started after the boot probe. `onEvent` handles
    `pet.double_click` and skips unknown kinds. `onError` logs and
    reconnects after 1 s with the last cursor (replay heals the
    gap); a fastpets restart heals within one cycle.
  - An `unknown_method` ack stops the loop and logs one line (an old
    server). Reports and says keep working.
  - On shutdown (`shuttingDown`): the loop stops before the next
    connect; `stop()` destroys an open stream. `process.exit` during
    a pending callback is safe — the socket dies with the process
    and no rejection escapes.
- `index.js`, the double-click handler (user rule, decision 8):
  - Pick the target from the machine: the first entry of
    `blockedOrder()`; when it is empty, an `active` session; when
    there is none either, no target.
  - With a target: run `agtermctl session select --target <id>` and
    then `agtermctl window select` (both through the existing
    `runJson`). Without a target: `agtermctl window select` only.
  - Selecting the blocked session makes it the active one. agterm
    resets a visited blocked session on its own, emits the status
    event, the machine updates the blocked order, the next
    `sessions.report` lands, and the pet mood follows — the loop
    closes by itself. The next double click already picks the next
    blocked session.
  - Failures log one line each. No retry — the user can click again.
- `state.js`: the machine keeps `blockedOrder` — the ids of the
  sessions that are blocked right now, newest blocked transition
  first. A transition into `blocked` (event path and snapshot-diff
  path, the same detection points as the blocked-say rule) moves the
  id to the front; a transition out of `blocked` and a removal drop
  the id. New getter `blockedOrder()` → the ids, newest first. The
  boot snapshot fills the order in map order (no transitions were
  observed yet — a deterministic fallback).
- The event context guides logging only. The provider's own map is
  authoritative for its choice, so two providers behind one pet stay
  independent: each receives the event and each acts on its own
  sessions.
- README and `memory/cli-facts.md` gain the `events.subscribe` wire
  facts.

```mermaid
sequenceDiagram
    participant User
    participant Window as Pet window - render loop
    participant Log as EventLog - fastpets-server
    participant Thread as Stream thread - events.subscribe
    participant Watcher as agterm watcher
    participant App as agterm app
    User->>Window: double click on the pet
    Window->>Log: push pet.double_click (reaction, counts)
    Log-->>Thread: condition variable wake
    Thread-->>Watcher: one stream line (the event)
    Watcher->>App: agtermctl session select --target s2
    Watcher->>App: agtermctl window select
    App-->>Watcher: status event (visit resets blocked)
    Watcher->>Thread: sessions.report (the new set)
```

## Invariants preserved (do not break)

- Input events never repaint: the click chain adds no redraw request.
  The plan-06 rule holds.
- No new wake source in the render loop; the hidden floor stays at
  the stats tick. A parked stream thread is not a render wake.
- `fastpets-state` stays untouched: no new commands, no snapshot
  fields, purity holds by absence.
- One request per connection still holds: a subscription sends one
  request and receives one ack plus unsolicited event lines until the
  connection ends. This method is the single deliberate exception to
  "one response line, then close"; every other method keeps the exact
  old shape.
- No heartbeat crosses the wire. The liveness peek reads nothing and
  writes nothing; the no-heartbeat property of pet state is not
  touched.
- `fastpets-server` stays std-threads only. The log uses a mutex and
  a condition variable, the `semaphore.rs` pattern.
- The rate limit covers `events.subscribe`. A stream costs one
  request for its whole life; the agterm cadence stays far below the
  budget.
- Log discipline: no token, no session ids, no bubble text — the
  event carries the reaction and the counts only.
- Hidden mode changes nothing: no clicks reach an invisible window,
  streams stay silent, caffeinate keeps working.
- fastpets takes no action on a double click. The mood, the bubble,
  and the state do not change because of the click.

## Tasks

- [x] T1 `fastpets-protocol`: `EventKind`, `PetEventWire`,
      `EventsAck`, `SubscribeParams`, `Call::EventsSubscribe` parse +
      validation (optional integer cursor, unknown keys) + serde +
      tests.
- [x] T2 `fastpets-server/src/events.rs`: `EventLog` (ring cap 64,
      seq, push, reader) + `EventReader` (`wait_next`, `cursor`) +
      unit tests: pure drain/replay/cap paths with timeout 0; one
      wake test with a pusher thread (both orders of push and read
      pass the same assertion).
- [x] T3 `fastpets-server`: `PetBackend::events`, dispatch, the
      stream loop in `handle_connection` (ack, per-event lines, 30 s
      liveness peek, write-error exit), stream open/end log lines,
      `StubBackend` + pipeline tests; socket tests: subscribe ack,
      event line after a push, replay with a cursor, params
      rejections, stream end on peer close.
- [x] T4 `fastpets-render/src/clickchain.rs`: the pure chain (press,
      moved with slop, release, the 500 ms window) + unit tests;
      `App` wiring (ink gate, press/release/moved feed, callback);
      `WindowOpts.on_double_click`.
- [x] T5 `fastpets` bin: `windowed.rs` log + backend field +
      `events` impl + context closure + info line; `headless.rs` the
      uniform adapter.
- [x] T6 fastpets README: `events.subscribe` reference, stream shape,
      cursor/replay rules, the one-stream-per-provider guidance, the
      provider guide (how to consume `pet.double_click`).
- [x] T7 agterm `fastpets.js`: `subscribeEvents` (persistent
      connection, ack then bare event lines, error/stop contract) +
      allowlist entry + tests.
- [x] T8 agterm `index.js`: stream supervision (reconnect with
      cursor, 1 s backoff, `unknown_method` stop, shutdown
      interplay) + the double-click handler (target choice via
      `blockedOrder`, `session select`, `window select`, logging) +
      tests with injected `runJson`.
- [x] T9 agterm `state.js`: `blockedOrder()` tracking on both
      blocked-transition paths (in and out) + the boot fallback +
      tests.
- [x] T10 agterm README + `memory/cli-facts.md` + `memory/MEMORY.md`
      state update.
- [x] T11 gates: `cargo xtask check` green; agterm `npm test` green;
      manual QA per the list below; record the outcome section.

## Verification (definition of done)

1. `cargo xtask check` green (fmt, clippy `-D warnings`, all tests);
   agterm `npm test` green.
2. Manual QA, fastpets windowed on a test port (wire checks with nc
   or a small script):
   - Subscribe with no cursor: the ack arrives at once with the
     current cursor; the connection stays open.
   - Report one blocked session (pet `waiting`), then double-click
     the pet: one event line arrives on the open stream, with
     `reaction: waiting` and the counts, clearly within 100 ms.
   - Two concurrent subscribers both receive the same event line
     (broadcast).
   - Disconnect, reconnect with the last seq: the missed events
     replay first, then the stream continues live.
   - A cursor far ahead (999999) answers with an ack only; no
     replay; the stream continues live.
   - Bad params (float cursor, negative cursor, unknown key) answer
     `invalid_params` and close.
   - Kill the subscriber process: the server logs the stream end
     within one 30 s peek; the permit frees.
   - Single click: no event line. Two presses 800 ms apart: no event
     line. A drag of the pet: no event, and the drag still works. A
     double click on a transparent area (click-through on): the
     clicks pass through, no event. A double click on the pill: an
     event.
   - Double-click and then drag at once: the event fires at the
     second press and the drag still moves the window.
   - Pet hidden: no events fire; the stream stays open and silent.
3. agterm end-to-end (`--fastpets`, live fastpets):
   - Two blocked sessions: pet `waiting`; double-click → agterm
     selects the newest blocked one and raises the window; the visit
     reset flows back (status event → report → pet mood updates).
   - Double-click again → the next blocked session is selected.
   - One active session, none blocked: double-click selects it and
     raises the window.
   - All idle: double-click raises the window only.
   - Restart fastpets under the watcher: the stream reconnects
     within ~1 s and continues; the watcher log shows the resync.
   - Against an old fastpets build: the watcher logs the
     `unknown_method` fallback once; reports and says continue.
   - SIGTERM during an open stream: clean exit 0, no unhandled
     rejection, the shutdown clear report still lands.
   - Feel: the window comes to the front in clearly under a second
     after the click.

## Out of scope

- Reading the system double-click threshold (`NSEvent
  doubleClickInterval`); the fixed 500 ms constant is the first step.
- Any other event kind (menu actions, drag events, click positions).
- Requests multiplexed onto the stream connection — the stream
  carries no requests after the subscribe.
- Per-provider event filtering or per-provider streams in fastpets.
- Any fastpets-side action on the click: no mood change, no focus
  logic, no config.
- A protocol version bump (the change is additive).
- Guarding the 16-connection cap against 16 parked streams by a
  token holder (accepted risk, see the design).

## Terms Glossary

| Term | Meaning |
|------|---------|
| double click | Two presses of the left button within 500 ms, each over grabbable ink, with no drag between them. |
| event | One record in the event log: kind, reaction, counts, and a seq number. |
| event log | The bounded ring inside fastpets that stores the newest 64 events. |
| seq | The order number of an event. It grows by one per event within one fastpets run. |
| cursor | The seq number of the last event that a client received. A reconnect passes it to replay the gap. |
| from now | The boot rule: a subscribe without a cursor receives only events that happen after the ack. |
| stream | The open `events.subscribe` connection that carries one line per event. |
| stream line | One bare event object, written as one NDJSON line, without envelope. |
| ack | The single envelope response of `events.subscribe`. It carries the current cursor. |
| replay | The stored events that a reconnecting subscriber receives first, before the live stream continues. |
| liveness peek | The silent read-side check every 30 s. It detects a dead peer and sends nothing. |
| subscriber | A client with an open event stream. |
| click chain | The render-side state that turns two presses into one double-click event. |
| drag slop | The window movement, 4 logical points, that marks a press as a drag and not a click. |
| provider | The named source of a session set (plan 10). A provider is also the subscriber of events. |
| blocked order | The machine's list of the currently blocked session ids, newest blocked transition first. A double click picks the first entry. |
| select | To make a session the active one (`agtermctl session select --target <id>`). |
| raise | To bring a window to the front (`agtermctl window select`). |
| visit reset | The agterm rule that clears the blocked or completed status of a session when the user opens it. |

## Outcome (2026-11-20)

Implemented 2026-11-20 (code role, single session). What landed:

- **T1 `fastpets-protocol`**: `EventKind` (closed set, one value
  `pet.double_click`, serde + `FromStr`), `PetEventWire { seq, kind,
  reaction, sessions }` (`sessions` omitted in legacy mode, line
  ~120 bytes — pinned by a serde test), `EventsAck { cursor }`,
  `SubscribeParams { cursor: Option<u64> }`, `Call::EventsSubscribe`
  with params validation: absent / `{}` / `null` cursor → from now;
  integer ≥ 0 accepted (floats, negatives, strings, booleans, unknown
  keys → `invalid_params`). `{"cursor":null}` counts as absent, the
  same normalization the envelope applies to `params` itself.
- **T2 `fastpets-server/src/events.rs`** (new, public module):
  `EVENT_LOG_CAP = 64`, `EventLog` (Mutex<VecDeque> + Condvar, the
  `semaphore.rs` pattern; seq starts at 1; push assigns seq, drops the
  oldest over cap, notifies after unlock) + `EventReader`
  (`wait_next(timeout)` — drains all due events at once, deadline-loop
  re-parks spurious wakes, `timeout 0` answers immediately; `cursor()`
  — last delivered, or the current latest until the first delivery).
  7 unit tests incl. the order-independent pusher-thread wake test.
- **T3 `fastpets-server`**: `PetBackend::events(cursor) -> (EventsAck,
  EventReader)`; dispatch hands the ack out as the normal response and
  carries the reader alongside (`Outcome.event_stream`);
  `handle_connection` writes the ack, logs the standard request line
  (the request is complete — its duration covers the request only),
  then enters `run_event_stream` instead of the half-close+drain path
  (a failed ack write never enters the loop). The loop: one
  serialized line per event with per-line flush; on timeout a silent
  `peek` on the read side (`Ok(0)`/hard error ends the stream,
  would-block = alive, stray client bytes ignored, nothing consumed);
  any write error ends it. Info lines for stream open (with the
  cursor) and end (with the peer + the reason). Pipeline order,
  rate limit, auth, and the ≤4096-byte discipline unchanged; every
  other method keeps the exact old connection shape. 5 socket tests:
  ack-at-once + stays open + from-now silence, broadcast of one bare
  line to two subscribers (+ legacy `sessions` omission), cursor
  replay then live continuation (+ the cursor-ahead restart case:
  ack only, next live event still arrives), params rejections, and
  stream end on peer close observed via the freed concurrency permit
  (16 parked streams → 17th dropped → kill one → a fresh stream is
  served).
- **T4 `fastpets-render/src/clickchain.rs`** (new, pure — time is a
  parameter): `DOUBLE_CLICK_MS = 500`, `DRAG_SLOP_PX = 4.0`,
  `ClickChain { press, moved, release, reset }`; `moved` captures the
  first Moved sample after a press as the anchor, strictly-beyond-slop
  marks a drag and resets the chain; a clean release commits the click
  stamped with the PRESS time (press-to-press window). 9 unit tests.
  `window.rs` wiring: the ink gate (`!click_through_active() ||
  cursor_is_ink()`) runs before everything — an in-gate press feeds
  `clicks.press(now_ms())` and on `true` fires
  `(opts.on_double_click)()`; the `drag_window` call stays for every
  in-gate press (a double click can still drag — macOS behaves the
  same way); an out-of-gate press calls `clicks.reset()`; `Moved`
  while pressed feeds `clicks.moved(last_anchor)`; `Released` feeds
  `clicks.release`. No redraw anywhere on the path.
  `WindowOpts.on_double_click: Box<dyn Fn() + Send + Sync>`.
- **T5 bin**: `windowed.rs` creates one `Arc<EventLog>`, shares it
  with the backend and the `on_double_click` closure (reads
  `persistent_reaction()` + `session_tally()` at click time, pushes
  one event, logs `pet double-click (reaction=…, counts=…|legacy)`);
  `headless.rs` the uniform adapter over its own (forever-empty) log.
  No config key, no CLI flag.
- **T6 README**: `events.subscribe` row in the method table, the
  one-request-per-connection sentence now names the single deliberate
  exception, and a "Pet events" section: stream shape, client
  obligations (no half-close, one stream per provider), event object,
  cursor/replay/restart rules, silent liveness, and the
  `pet.double_click` provider guide (fastpets takes no action; the
  agterm pick rule as the reference consumer).
- **T7 agterm `fastpets.js`**: `subscribeEvents({ config, cursor?,
  onEvent, onOpen, onError, timeouts })` → `{ stop() }` — one
  persistent connection, ack parsed as the envelope (`ok:false` →
  `onError` with the server's code; malformed/mismatched id →
  `invalid_response`), every later line parsed as a bare event object;
  the response timer covers the ack only; `onError` fires at most
  once and never after `stop()`; `stop()` destroys and silences.
  `ALLOWED_METHODS` gained `events.subscribe`. 8 new tests against
  the in-test fake server (request-shape pin, cursor param, ack
  error, close-once, malformed line, ack timeout, unreachable port,
  plain-send allowlist round-trip).
- **T8 agterm**: `index.js` starts the stream after the boot probe
  (fastpets mode, `sessionsMode !== false`): `onEvent` updates the
  cursor and handles `pet.double_click` (unknown kinds skipped);
  `onOpen` resyncs when the ack cursor moved back (fastpets restart,
  one log line); `onError` reconnects after 1 s with the last cursor
  unless `unknown_method` (one line, loop stops for good — reports
  and says continue) or shutdown. The double-click handler:
  `machine.doubleClickTarget()` → with a target `selectSession(id)`
  then `raiseWindow()` (each failure logs one line, no retry, the
  raise still runs after a failed select); without, `raiseWindow()`
  only; the event context names the log line. `shutdown()` stops the
  stream + its timer before the final sessions-report clear.
  `agtermctl.js` gained `selectSession(id, runJsonImpl)` /
  `raiseWindow(runJsonImpl)` (the plan's "existing runJson" — thin
  wrappers, 3 injected-runJson tests).
- **T9 agterm `state.js`**: `blockedOrder` maintained at the
  blocked-say rule's exact detection points — event path (into
  blocked → front, out → drop, `session.closed` → drop) and snapshot
  diff (newly-blocked known ids → front in map order, still-blocked
  keep their relative order, first-seen blocked ids fill the back in
  map order — the deterministic boot fallback). New getters
  `blockedOrder()` and `doubleClickTarget()` (first blocked, else
  first `active` in map order, else null). 9 new tests.
- **T10 agterm docs/memory**: README fastpets section bullet (the
  stream + the pick rule + reconnect/`unknown_method` behavior),
  `memory/cli-facts.md` events.subscribe wire facts (request/ack/event
  shapes, client rules, replay/restart, liveness), `memory/MEMORY.md`
  state update, `memory/architecture.md` seams (accessors, adapters,
  supervision, `FASTPETS_RECONNECT_MS`).
- **T11**: gates green + this outcome. The manual QA lists below are
  **left to the user** (explicit instruction 2026-11-20: the user runs
  all e2e/manual verification; no processes were spawned or killed by
  the implementer).

Deviations from the plan text (design intact):

- **Live-QA fix (user, 2026-11-20): the window raise needs app
  activation.** The user verified the event flow and the blocked-session
  switch end-to-end, but the agterm window did not come forward:
  agterm's `window select` raises via `makeKeyAndOrderFront` WITHOUT
  `NSApp.activate`, so while agterm is a background app the window does
  not lift above the active application's (confirmed from the agterm
  source — its own in-process reveal paths pair the raise with
  `NSApp.activate()` — and by hand: `agtermctl window select` with agterm
  hidden has no visible effect). The agterm raise is now
  `agtermctl window select` (keys the window inside agterm, handles
  closed/minimized windows) followed by **`open -a agterm`** (the
  LaunchServices activation primitive — the CLI equivalent of
  `NSApp.activate`, no permission prompt, no new process for a running
  app; activation LAST so it fronts the window select just keyed, and
  only after a successful window select so a dead agterm is never
  launched by a pet click). Landed as `activateApp()` in agtermctl.js +
  the handler chain; 3 new tests (150 total). A future agterm-side fix
  could make `window select` activate the app itself and drop the
  `open -a` step.
- `ServerConfig.stream_probe_ms` (default 30 000): the liveness
  cadence is configurable only so the socket tests run in
  milliseconds (policy lives in `ServerConfig` per the crate
  convention). Production behavior is the plan's 30 s.
- `EventLog::reader` CLAMPS a cursor ahead of the server down to the
  current latest (the plan: "behaves like `None` for replay
  purposes"). Clamping is what makes "the stream continues live" true
  for the server's fresh seq space — without it, every post-restart
  event would sit forever below the stale cursor. The ack still
  reports the true cursor; the client heals down (agterm does, on the
  moved-back ack).
- ClickChain: "then the chain resets" is total — the completing press
  does not seed a new chain (its release no-ops), so a triple click
  is one gesture and not two stacked double clicks. `moved()` takes
  the window's CURRENT anchor and captures the first sample after a
  press as the press anchor (the plan's `press(now_ms)` signature
  carries no anchor; the chain stores it internally, as the plan's
  struct comment says).
- `subscribeEvents` takes an explicit `cursor` option (the plan's
  signature listed only config/onEvent/onOpen/onError): the reconnect
  cursor must be passable, and the supervision in `index.js` owns it.
- agterm's pick rule lives ON the machine as `doubleClickTarget()`
  (the plan named only `blockedOrder()`): state.js owns all decision
  logic per the repo's purity split, which also makes the rule
  unit-testable without a host harness.
- `EventReader` is `!Sync` (interior `Cell` counters): one reader
  lives on exactly its handler thread — the only thread that ever
  touches it.

Evidence: `cargo xtask check` green (fmt --check + clippy
`--all-targets -D warnings` + **321 tests**, up from 294: protocol
+5, server +8, socket +5, render +9). agterm `npm test` **150 pass**
(127 pre-plan-11 + 23 new across the plan and the live-QA fix; the
openpets path and every pre-existing test byte-untouched). The wire
shapes are pinned by exact-string serde tests on both sides (fastpets
serializes, agterm's fake server speaks the same shapes). Live QA
(user, 2026-11-20): the core loop verified working — double click →
event arrives → the watcher picks the newest blocked session →
`session select` switches to it → the window comes to the front
(both logs show the click; fastpets `pet double-click
(reaction=waiting, counts=…)` ↔ watcher `selecting session
<session-id>…`); the raise re-verified working after the `open -a
agterm` activation fix above ("works awesome" — user, 2026-11-20).

Still open (the user's hands/eyes, per instruction 2026-11-20): the
full manual QA list above — windowed wire checks on a test port
(ack-at-once, click→event < 100 ms, broadcast, reconnect/replay,
cursor 999999, bad params, killed subscriber frees the permit within
one peek, the single-click/800 ms/drag/transparent-area/pill matrix,
double-click-then-drag, hidden pet), the agterm end-to-end scenarios
(two blocked → newest picked → visit reset loops back → next blocked
picked, active-only, all-idle, fastpets restart under the watcher
resync line, old-server `unknown_method` fallback, SIGTERM during an
open stream, the sub-second feel), and the daily-driver smoke (agterm
`--fastpets` against the new binary on 18421).
