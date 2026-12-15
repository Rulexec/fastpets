# Plan 10 — Caffeinate While Working (Session-Aware Sleep Prevention)

> Add a menu checkbox **Caffeinate While Working** under **Hide Pet**. When
> the checkbox is on, fastpets keeps one `caffeinate -ids` process alive
> while work is in progress, so the Mac does not sleep. The pet reaction
> alone cannot tell "one session blocked, another session runs" from "all
> sessions blocked" — so the wire API gains a `sessions.report` method:
> clients send raw session statuses under a provider name, and fastpets
> itself does the aggregation. A report replaces only the sessions of its
> own provider, so several sources can stay in sync side by side. The old
> methods (`pet.react`, `pet.say`, `status`) keep their behavior. The
> companion client `openpets-agterm` changes its fastpets mode to send
> session reports instead of mood reacts.

## Problem

The user wants sleep prevention that follows real work:

- Caffeinate runs when at least one session has status running. A blocked
  session does not stop it when another session still runs.
- Caffeinate stops when no session runs — also when all sessions are
  blocked, or when one session is blocked and the others are complete.
- One process maximum, owned by fastpets. Not one process per session.
- A 60 s grace period runs before the process stops after the condition
  ends. A short pause between two tasks must not restart the process.
- The checkbox turned off stops the process immediately. Turned on again,
  the process starts at once when the condition holds.

Today fastpets sees only the final pet reaction. agterm maps any blocked
session to `waiting`, before it looks at running sessions. So the pet
shows `waiting` in both cases above, and fastpets cannot separate them.
The session data must reach fastpets.

## Decisions (user, 2026-11-20)

1. **Extend the protocol.** New method `sessions.report`: the client
   sends the full session set of one provider; fastpets stores it and
   derives the mood. The old methods stay unchanged, for other users
   and for compatibility.
2. **Display aggregation stays as today.** Any blocked session →
   `waiting`; else any running session → `working`; else `idle`. The pet
   looks exactly as before. Only the caffeinate rule uses the extra
   precision: on when at least one session runs.
3. **Legacy fallback.** When no session report ever arrived, the
   persistent reaction drives caffeinate. Work-like reactions:
   `working`, `running`, `editing`, `testing`, `thinking`.
4. **Menu label** `Caffeinate While Working`, a checkbox directly under
   `Hide Pet`.
5. **Persistence.** Config key `[caffeinate] enabled`, default `false`,
   saved on every toggle (the atomic-save pattern of the window anchor).
6. **Process rules.** One `caffeinate -ids` child process maximum. 60 s
   grace after the condition ends. Immediate stop when the toggle turns
   off, and at quit.
7. **Companion client.** `openpets-agterm` fastpets mode sends session
   reports and keeps its say bubbles. It stops sending mood reacts on
   that backend. The openpets legacy path is not touched.
8. **Providers** (user, 2026-11-20, follow-up). Every report names a
   provider — `agterm` for the companion client. The report replaces
   only that provider's sessions; the sessions of other providers stay.
   The client sends its full set at start, so a restart syncs at once.
   The periodic resync re-sends the report, so a fastpets restart heals
   within one resync interval. Other sources can report later under
   their own provider names, without any new method.
9. **Old-mode react gets a visible notice** (user, 2026-11-20). In
   sessions mode a looping `pet.react` does not change the mood, and
   fastpets shows a bubble: `pet.react <reaction> ignored: sessions
   mode is active` (the reaction name in its wire form). The user sees
   that a provider still works in the old mode, and updates it. A
   `pet.say` keeps its own message — only its looping reaction part is
   ignored, without a notice. One-shot reactions play their overlay as
   usual.
10. **Frozen state after a provider crash is accepted** (user,
    2026-11-20). A hard-crashed provider leaves its last report in
    place. The user restarts that provider by hand; its startup sync
    then repairs the set. No TTL, no heartbeat.

## Design

### 1. Wire — `sessions.report` (crate `fastpets-protocol`)

Request (auth and envelope as usual):

```json
{"protocol":"fastpets-remote","version":1,"token":"…",
 "method":"sessions.report",
 "params":{"provider":"agterm",
            "sessions":[{"id":"s1","status":"running"},
                         {"id":"s2","status":"blocked"}]}}
```

Response:

```json
{"ok":true,"shown":true,"reaction":"waiting",
 "counts":{"providers":1,"running":1,"blocked":1,"completed":0,"idle":0}}
```

- **Per-provider replace.** One report carries the provider name and
  that provider's whole session set. The report replaces exactly this
  provider's set; other providers keep theirs. An empty array clears
  only the named provider. The request is idempotent: an unchanged set
  changes nothing (see the state rules below).
- **Session status**: `running` | `blocked` | `completed` | `idle`.
  agterm translates its `active` to `running`; the other three keep
  their names.
- **Limits** (validation in the protocol crate, `invalid_params` on
  failure): provider 1..=32 chars, no control characters; 0..=64
  sessions per report; each id 1..=64 chars, no control characters, no
  duplicates within the report; no name field at all — names stay
  client-side, so nothing sensitive can reach the wire or the logs.
- **`status` extension** (additive, old clients ignore it): the result
  gains `sessions` with the provider count and the same `counts` object
  — the counts span ALL providers. The field appears only after the
  first report arrived. Before that it is absent — that is legacy
  mode.
- New types: `SessionsParams { provider, sessions }`,
  `SessionReportWire { id, status }`, `SessionCounts { providers,
  running, blocked, completed, idle }`, `SessionsOutcome { shown,
  reaction, counts }`, `Call::Sessions`. `Call` parse, response serde,
  and error tests mirror `react`/`say`.

### 2. State model (crate `fastpets-state`)

- New pure types: `SessionStatus` (four variants), `SessionReport {
  provider, id, status }`. `PetCommand::SetSessions { provider,
  sessions }`.
- `PetCore` gains `sessions: Option<Vec<SessionReport>>`. `None` is
  legacy mode (no report ever arrived, from any provider). `Some` is
  sessions mode, even when every provider's set is empty. A restart is
  the only way back to legacy mode.
- Reports are stored in a canonical order: sorted by `(provider, id)`.
  Applying a report rewrites only its provider's slice; the other
  providers' entries keep their stored order and values.
- `session_mood(&[SessionReport]) -> Reaction`, over ALL providers:
  any `blocked` → `Waiting`; else any `running` → `Working`; else
  `Idle`.
- `apply(SetSessions)` rules (mirrors the react rules, with one
  deliberate difference):
  - Store the canonical set always: replace the provider's slice, keep
    the rest.
  - Mood unchanged → **no-op for persistent**: the anchor does not move,
    and an active overlay survives. A routine re-report must not reset
    the animation phase, and must not kill a one-shot flourish. (This
    differs from `apply_react`, where the same reaction under an overlay
    explicitly clears it — a report is a periodic fact, not an explicit
    user intent.)
  - Mood changed → set `persistent` + anchor, clear the overlay (same
    as a looping react).
- **Old methods inside sessions mode.** A looping `pet.react` does not
  change `persistent` — instead it places the notice bubble
  `pet.react <reaction> ignored: sessions mode is active` (decision 9;
  the reaction name in its wire form, so the bubble always fits the
  say-length rules). A looping say-reaction is ignored the same way,
  but the say's own message becomes the bubble — no notice there.
  One-shot reactions still play their overlay. Say bubbles work
  unchanged. The react response reports the current (session-derived)
  reaction, so the wire stays truthful.
- `PetSnapshot` gains two fields: `sessions_mode: bool` and
  `running_sessions: u32` (the count spans all providers). Both take
  part in equality, so a change publishes a fresh snapshot.
- `PetHandle::persistent_reaction() -> Reaction` — a passthrough to
  `PetCore::persistent` for the caffeinate condition.
- The bridge module maps the protocol status enum to the state enum
  both ways, with roundtrip tests (the Reaction pattern).
- Purity holds: no clocks, no I/O, no threads.

### 3. Server (crate `fastpets-server`)

- `PetBackend` gains `fn sessions(&self, params: SessionsParams) ->
  SessionsOutcome`.
- `dispatch` parses `Call::Sessions` after the shared pipeline (parse →
  envelope → rate limit → auth → params). One info log line per request
  as today, method `sessions.report`; provider and counts only, never
  session ids.
- `StubBackend` and the pipeline tests extend.

### 4. Caffeinate supervisor (new `fastpets-render/src/caffeinate.rs`)

Pure parts (unit-tested):

```rust
pub(crate) const GRACE_MS: u64 = 60_000;

/// Work-like reactions for legacy mode.
pub(crate) fn work_like(reaction: Reaction) -> bool;
// Working | Running | Editing | Testing | Thinking

/// The condition: exact in sessions mode, reaction-based in legacy mode.
pub(crate) fn condition(sessions_mode: bool, running: u32,
                        persistent: Reaction) -> bool;
// sessions_mode ? running > 0 : work_like(persistent)

/// The transition table, tested standalone.
pub(crate) enum Decision { None, Start, StopNow, ArmGrace, CancelGrace }
pub(crate) fn decide(enabled: bool, condition: bool,
                     child_alive: bool, grace_armed: bool) -> Decision;
```

The decision table:

| enabled | condition | child alive | grace armed | decision |
|---|---|---|---|---|
| true | true | no | any | Start, clear grace |
| true | true | yes | yes | CancelGrace |
| true | true | yes | no | None |
| true | no | yes | no | ArmGrace (now + 60 s) |
| true | no | yes | yes | None (wait) |
| true | no | no | any | None |
| false | any | yes | any | StopNow, clear grace |
| false | any | no | any | None |

The `Caffeinate` struct owns the state: `enabled`, `Option<Child>`,
`Option<Instant>` grace deadline, and the last condition (starts
`false`, so a launch into a true condition is a rising edge). Methods:

- `set_enabled(on)` — the toggle handler. Off → StopNow. On → evaluate
  at once with the last known condition.
- `on_condition(cond)` — edges only act: rising → Start when enabled;
  falling → ArmGrace when a child runs.
- `on_tick()` — the 1 Hz stats tick: the deadline check (stop the child
  when the grace passed and the condition is still false), plus
  `try_wait`: a child that died on its own clears the slot and logs a
  warning; the next evaluation restarts it when the condition holds.
- `shutdown()` — stop and reap; called once after the event loop exits.

Process handling: `Command::new("caffeinate").arg("-ids").spawn()`;
stop is `Child::kill` (SIGKILL — caffeinate holds no state) plus
`wait()` so no zombie remains. A spawn failure logs one warning and
retries only on the next edge, so a missing binary cannot spam the log.
Exactly one child can exist: the struct holds the only handle.

Logs (info): process started with pid; process stopped with the reason
(grace elapsed / toggle off / quit); grace armed; grace canceled
(debug).

### 5. Loop and menu wiring (crates `fastpets-render`)

- `RenderEvent::SetCaffeinate(bool)` — the menu action pushes through
  the proxy, exactly like `SetVisible`.
- `App` gains a `caffeinate: Caffeinate` field, built from
  `WindowOpts::caffeinate_enabled`. One evaluation runs at startup,
  right after `App` construction.
- Evaluation points in `user_event`:
  - `Wake` — every TCP apply fires it, also while hidden, also for
    no-op applies. This is the prompt path for condition changes.
  - `Stats` — the 1 Hz tick calls `on_tick` and re-evaluates the
    condition. The grace stop lands in (60, 61] s — good enough for a
    grace period.
  - `SetCaffeinate(on)` — `set_enabled`, then the menu sync, then the
    `on_caffeinate` persist callback.
- The condition reads `handle.load_snapshot()` (lock-free) for
  `sessions_mode` / `running_sessions` and
  `handle.persistent_reaction()` for legacy mode. Two reads can straddle
  an apply; the next Wake or tick heals it. No redraw ever happens —
  the "input events never repaint" rule holds.
- After `event_loop.run_app` returns, `run()` calls `shutdown()` — one
  code path covers menu quit and window close.
- Hidden mode is unaffected: `Wake` and `Stats` still arrive (the plan-09
  hidden floor is exactly these), so caffeinate works while the pet is
  hidden.
- `status_item.rs`: new static `CAFFEINATE` (an `AtomicBool`, the
  `VISIBLE` pattern), a new action method `fastpetsCaffeinate:` that
  sends `SetCaffeinate(!current)`, and a menu item under the toggle:
  title `Caffeinate While Working`, `setState:` on/off for the check
  mark. `StatusMenu::new` takes the initial checkbox state;
  `update_caffeinate(on)` is the single writer, called only from the
  `SetCaffeinate` handler. The non-macOS shim stays a no-op.
- `WindowOpts` gains `caffeinate_enabled: bool` and
  `on_caffeinate: Box<dyn Fn(bool) + Send + Sync>` (the `on_anchor`
  pattern).

```mermaid
flowchart TD
    M[menu checkbox action] -->|SetCaffeinate bool| P[EventLoopProxy]
    T[TCP apply] -->|Wake| P
    S[1 Hz stats tick] -->|Stats| P
    P --> U[user_event handler in App]
    U --> C[compute condition]
    C --> D[decide enabled, condition, child, grace]
    D -- Start --> SP[spawn caffeinate -ids]
    D -- ArmGrace --> G[deadline now plus 60 s]
    D -- StopNow --> K[kill and reap child]
    D -- CancelGrace --> CG[clear deadline]
    D -- None --> N[no action]
    S --> GK[deadline passed and condition false]
    GK --> K
```

### 6. Config and bin (crate `fastpets`)

- `CaffeinateConfig { enabled: bool }`, serde default `false`,
  `skip_serializing_if` omits `false`. `KNOWN_TOP_LEVEL` gains
  `caffeinate`; known keys under it: `enabled`. Tests mirror the
  `click_through` tests: an old config loads with `false`; `true`
  round-trips; the default is not written.
- `windowed.rs`: `WindowedBackend::sessions` applies
  `PetCommand::SetSessions` (bridge) and answers from the fresh
  snapshot; `on_caffeinate` updates the shared config and saves
  atomically; `WindowOpts` carries both new fields; the startup log line
  gains the caffeinate mode.
- `headless.rs`: the same adapter, so the API stays uniform. No toggle,
  no process — the menu does not exist there. The state machine still
  tracks sessions and `status` reports the counts.

### 7. Companion client (repo `openpets-agterm`)

- `state.js`: the machine gains a `version()` getter — an integer that
  starts at 0 and grows on every map mutation and on every snapshot
  re-baseline. Nothing else changes in the machine.
- `fastpets.js` (the fastpets host):
  - **Startup sync + probe in one.** Send one `sessions.report` with
    provider `agterm` and the full current map. This puts the sets in
    sync right after either side restarted, and it probes the server:
    an error answer (old server) selects legacy mode — the host keeps
    sending mood reacts, exactly as today. A good answer selects
    sessions mode.
  - **Sessions mode.** Suppress the `{react}` command execution (the
    server aggregates). Keep the `{say}` execution — bubbles stay.
    Send one report with provider `agterm` whenever `version()` moved
    after an `applyEvent` / `applySnapshot`, and on every periodic
    resync — the resync re-baselines, so it re-sends the full set each
    cycle; a fastpets restart heals within one interval even without
    any session event.
  - **Status translation.** `active` → `running`; `blocked`,
    `completed`, `idle` keep their names.
  - **Graceful shutdown.** On SIGTERM/SIGINT, send one report with
    provider `agterm` and an empty array, then exit — that provider's
    sessions clear, the pet falls to idle (or the other providers'
    mood), and caffeinate enters its grace.
- The openpets legacy path (`openpets.js`, the default mode) is not
  touched.

## Invariants preserved (do not break)

- `persistent` changes only inside `PetCore::apply` — `SetSessions` is
  a new apply variant, not a side channel.
- A repeated, equal report never moves the anchor and never clears an
  overlay. Periodic resyncs stay free; the no-heartbeat property holds
  for session reports too.
- `fastpets-state` stays time-free with no I/O; `fastpets-protocol`
  stays pure; `fastpets-server` stays std-threads; AppKit stays inside
  `fastpets-render`.
- Hidden mode keeps zero paints and zero repaint wakes; caffeinate adds
  no redraw source and no extra wake — it only reads events that exist.
- The rate limit (60/min/IP, shared by all methods) also covers
  `sessions.report`. agterm's cadence (event bursts plus a periodic
  resync) stays far below it.
- Logging rules hold: no token, no bubble text, no session ids —
  counts only.
- Old clients see no change: the same envelope, the same methods, one
  additive `status` field.

## Tasks

- [ ] T1 `fastpets-protocol`: `SessionsParams { provider, sessions }`,
      `SessionReportWire`, `SessionCounts { providers, running,
      blocked, completed, idle }`, `SessionsOutcome`, `Call::Sessions`
      parse + validation (provider limits, session limits, duplicates,
      control chars) + serde + tests; `StatusInfo` additive `sessions`
      field.
- [ ] T2 `fastpets-state`: `SessionStatus`, `SessionReport`,
      `SetSessions { provider, sessions }` apply rules (per-provider
      canonical store, mood no-op, anchor preservation, overlay
      survival), `session_mood` over all providers, looping-react
      suppression + notice bubble in sessions mode, snapshot fields,
      `persistent_reaction` getter, bridge + roundtrip tests.
- [ ] T3 `fastpets-server`: `PetBackend::sessions`, dispatch, log line,
      `StubBackend` + pipeline tests.
- [ ] T4 `fastpets` bin: windowed + headless adapters, bridge use,
      startup log field.
- [ ] T5 `fastpets-render/src/caffeinate.rs`: `work_like`, `condition`,
      `Decision` + `decide` table, `Caffeinate` lifecycle (spawn, kill
      + reap, grace, try_wait respawn, shutdown), logging, unit tests
      (pure parts; one lifecycle test with `/bin/sleep` as the child).
- [ ] T6 wiring: `RenderEvent::SetCaffeinate`, `App.caffeinate`,
      evaluation on Wake/Stats/SetCaffeinate, startup evaluation,
      shutdown after `run_app`; `status_item.rs` checkbox item +
      static + `update_caffeinate` + shim; `WindowOpts` fields.
- [ ] T7 config: `[caffeinate] enabled` (default false, omitted when
      false), known-key lists, `on_caffeinate` persist callback,
      config tests.
- [ ] T8 docs: README — menu item, config key, `sessions.report`
      reference, `status` extension, the caveats below.
- [ ] T9 agterm: `state.js` `version()`; `fastpets.js` startup sync +
      probe with fallback, sessions mode (react suppression, provider
      `agterm` reports on version change and on every resync,
      active→running), shutdown clear; update its tests.
- [ ] T10 gates: `cargo xtask check` green; manual QA per the list
      below; record the outcome section.

## Verification (definition of done)

1. `cargo xtask check` green (fmt, clippy `-D warnings`, all tests).
2. Manual QA, windowed run on a test port:
   - Fresh config: the checkbox sits under `Hide Pet`, unchecked; no
     caffeinate process exists.
   - Checkbox on, pet idle: nothing starts.
   - `pet.react working` → one process starts within ~1 s; `pmset -g
     assertions` shows the sleep assertions; `pet.react idle` → the
     process dies within ~61 s; a re-react during the grace keeps it.
   - Checkbox off → the process dies at once; the config saves; a
     restart restores the checkbox state from the config.
   - `sessions.report` with one running + one blocked → pet shows
     `waiting`, caffeinate runs (the exact rule).
   - All blocked, or blocked + completed, or empty set → caffeinate
     stops after the grace; the pet shows `waiting` / `idle`.
   - Repeated identical reports → no anchor move (paint log phase
     unchanged), one process only.
   - **Provider isolation**: a second client reports under provider
     `manual` with one running session; a clear from `agterm` (empty
     array) leaves the `manual` session in place — the pet stays
     `working` and caffeinate keeps running; the `status` counts span
     both providers.
   - `pet.react working` in sessions mode → the notice bubble appears
     (`pet.react working ignored: sessions mode is active`), the mood
     stays session-derived.
   - `pet.say` with a looping reaction in sessions mode → the say's own
     bubble shows, mood stays session-derived; a one-shot `success` →
     the flourish plays and survives a same-mood report.
   - Pet hidden: the same scenarios work (Wake/Stats continue).
   - `Quit fastpets` → the process dies; exit 0; anchor persisted.
   - `status` shows the `sessions` counts after the first report and
     omits the field before it.
3. agterm end-to-end (`--fastpets`): a running session turns caffeinate
   on; completion with no other runner ends it after the grace; blocked
   + running keeps it; agterm shutdown clears the set; against an old
   fastpets build the host falls back to mood reacts.

## Out of scope

- Any TTL or heartbeat for session reports (the core design rejects
  heartbeats).
- Orphan hardening — originally deferred here, **pulled in by user
  decision 2026-11-20** ("we should not leave caffeinate after fastpets
  exit"): the child runs as `caffeinate -ids -w <fastpets pid>`, so it
  exits by itself on any fastpets death (crash, SIGKILL, or a signal-
  triggered `process::exit` that bypasses the supervisor's shutdown);
  the clean paths (toggle off, quit) still stop it promptly via kill +
  reap instead of waiting for caffeinate's ~1 s pid poll.
- Session names on the wire; per-session menus or bubbles from fastpets.
- Protocol version bump (the change is additive).
- Linux/Windows equivalents (the shim pattern keeps the crate
  portable).

## Terms Glossary

| Term | Meaning |
|------|---------|
| caffeinate | The macOS tool that stops system sleep while it runs. fastpets starts it with the arguments `-ids`. |
| grace period | The 60 s wait between the end of the condition and the stop of the caffeinate process. |
| condition | The state that says work is in progress: at least one running session, or a work-like persistent reaction in legacy mode. |
| session | One work unit that a client watches. It has an id and a status. |
| provider | The named source of a set of sessions, for example `agterm`. A report replaces only its own provider's set. |
| session status | One of `running`, `blocked`, `completed`, `idle`. |
| sessions mode | The state after the first `sessions.report` arrived. The mood derives from the session set. |
| legacy mode | The state before any report arrived. The mood comes from `pet.react`, as today. |
| report | One `sessions.report` request. It carries the full session set of one provider and replaces that provider's stored set. |
| mood | The persistent reaction that the pet shows. |
| notice bubble | The bubble that fastpets shows when a looping pet.react arrives in sessions mode. It says that the command did not change the mood. |
| aggregate | To derive one mood from all session statuses. |
| work-like reaction | One of `working`, `running`, `editing`, `testing`, `thinking`. |
| toggle | The menu checkbox `Caffeinate While Working`. |
| rising edge | The moment a false condition becomes true. The opposite is a falling edge. |
| reap | To collect a stopped child process, so no zombie stays. |

## Outcome (2026-11-20)

Implemented 2026-11-20 (code role, single session). What landed:

- **T1 `fastpets-protocol`**: `SessionStatus` (wire enum + `FromStr`),
  `SessionReportWire`, `SessionsParams`, `SessionCounts`,
  `SessionsOutcome`, `Call::Sessions` with full params validation
  (provider 1..=32 / ids 1..=64 / no control chars, 0..=64 sessions,
  duplicate + `name`-field rejection — all `invalid_params`),
  `StatusInfo.sessions: Option<SessionCounts>` (additive, absent in
  legacy mode).
- **T2 `fastpets-state`**: `SessionStatus`/`SessionReport`/
  `SessionTally` + `PetCommand::SetSessions`; `PetCore.sessions:
  Option<Vec<SessionReport>>` (canonical `(provider, id)` order,
  per-provider replace, other providers untouched); `apply` rules as
  specified (unchanged mood = anchor holds + overlay survives; changed
  mood = looping-react effect); `session_mood` over all providers;
  looping-react notice bubble `pet.react <reaction> ignored: sessions
  mode is active`; looping say-reactions skipped silently; snapshot
  fields `sessions_mode`/`running_sessions` (in equality);
  `PetHandle::persistent_reaction` + `session_tally`; bridge gains the
  session-status pair with roundtrip tests.
- **T3 `fastpets-server`**: `PetBackend::sessions`, `Call::Sessions`
  dispatch, one info line per report (provider + counts + reaction,
  never ids), stub/dummy/blocking backends + 3 socket tests (happy path
  + status extension, provider isolation, rejections).
- **T5 `fastpets-render/src/caffeinate.rs`** (new): `GRACE_MS`,
  `work_like`, `condition`, `Decision` + `decide` (the plan's table,
  row-by-row + idempotency tests) and the `Caffeinate` supervisor
  (spawn, kill+reap, 60 s grace, `try_wait` respawn, spawn-failure
  retry only on the next rising edge, toggle, shutdown). Lifecycle
  tests use `/bin/sleep` as the child, per the plan.
- **T6 wiring**: `RenderEvent::SetCaffeinate(bool)`; `App.caffeinate`
  evaluated on `Wake`/`Stats`/`SetCaffeinate` + once at startup;
  `shutdown()` after `run_app`; `status_item.rs` checkbox
  (`CAFFEINATE` static, `fastpetsCaffeinate:`, `setState:` mark,
  `update_caffeinate` single writer, no-op shim); `WindowOpts.
  caffeinate_enabled` + `on_caffeinate`.
- **T4/T7 bin+config**: windowed + headless `sessions()` adapters
  (bridge, fresh-snapshot answers, truthful outcome reactions — legacy
  echoes the request, sessions mode reports the session-derived mood);
  `[caffeinate] enabled` config (default false, whole section omitted
  while off, known-key lists, atomic persist on toggle, click_through-
  mirroring tests); startup line gains `caffeinate=`.
- **T8 README**: menu item, config key, `sessions.report` reference,
  status extension, sessions-mode semantics, caffeinate rules +
  caveats.
- **T9 agterm** (repo `openpets-agterm`): `state.js` gains
  `version()` (+ the read-only `sessions()` accessor — see
  deviations) and bumps it on every map mutation and snapshot
  re-baseline; `fastpets.js` gains `SESSION_PROVIDER` +
  `toWireSessions` (active→running) and allows `sessions.report`;
  `index.js` fastpets mode: the boot probe IS the startup sync (one
  report with the current — boot-empty — map; `unknown_method` →
  legacy mood reacts), `{react}` dispatch suppressed in sessions mode,
  says keep bubbles but drop the looping reaction, reports on version
  change + every resync re-baseline, SIGTERM/SIGINT sends the empty
  clear report before exit. The openpets path is byte-untouched. 6 new
  tests (127 total green).
- **T10**: gates green + the manual QA below.

Deviations from the plan text (design intact):

- **Orphan hardening pulled in (user, 2026-11-20)**: "we should not
  leave caffeinate after fastpets exit" — the child now runs as
  `caffeinate -ids -w <fastpets pid>`, so it exits by itself on ANY
  death path (crash, SIGKILL, signal-triggered `process::exit`);
  verified live for SIGKILL and SIGINT. Originally deferred in "Out of
  scope"; the section records the decision.
- `state.js` also gained a read-only `sessions()` copy accessor —
  `version()` alone cannot carry the set, and mirroring the machine's
  mutation rules host-side would duplicate logic. Purity untouched.
- The agterm boot probe is sequenced before the boot snapshot
  (probe-then-resync) so the probe's clear and the snapshot's full set
  — two connections — can never land out of order.
- `SessionsOutcome.counts` is non-optional (a report result is always
  in sessions mode); only `status.sessions` is optional. Uniform
  outcome-reaction rule for one-shots in sessions mode: the response
  reports the session-derived mood (the plan pinned the looping case
  only; one-shot overlays still play visually).

Evidence: `cargo xtask check` green (fmt + clippy `-D warnings` +
**294 tests**, up from ~234). agterm `npm test` **127 pass**. Manual QA
on :18500/:18501 (test config, windowed + headless, 2026-11-20):
legacy `pet.react working` → caffeinate in ≤1.5 s with both
`PreventUserIdle*Sleep` assertions (`pmset -g`); `pet.react idle` →
grace armed, stopped at exactly 60.05 s; re-react during grace →
survived past the original deadline; `sessions.report` running+blocked
→ pet `waiting`, caffeinate ON; all blocked → stopped after grace;
empty set → idle, no process; provider `manual` isolation held across
an `agterm` clear (counts span both); repeated identical reports →
paint-log column cycled without an anchor reset, exactly one process;
`pet.react working` in sessions mode → response `waiting`, mood
unchanged; say + one-shot behave as specified; `status` omits
`sessions` before the first report and shows counts after; headless
uniform (`shown:false`, no caffeinate); SIGKILL/SIGINT leave no
caffeinate behind (`-w` watch). agterm E2E against a live test
instance: boot probe accepted → sessions mode, 24 real sessions
synced, caffeinate followed the one running session, **zero** react
sends in the watcher log, SIGTERM → "shutdown: cleared agterm
sessions on fastpets" + pet idle; against a fake old server
(`unknown_method`) → "falling back to legacy mood reacts" + the boot
snapshot's `react working` sent exactly as before.

Still open (needs the user's hands/eyes): menu-checkbox round-trip
(on → process dies at once, config saves, restart restores the check),
the notice bubble's visual appearance, the say/one-shot visuals, the
hidden-pet scenarios, and quit-from-menu (the `shutdown()` path).
Live smoke of the daily-driver pair (agterm `--fastpets` against the
new binary on 18421) once the user restarts both.
